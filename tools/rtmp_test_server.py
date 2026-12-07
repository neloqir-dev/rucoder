"""配信テスト用の、とても小さな RTMP サーバー。

配信を 1 本だけ受け取り、映像と音声が届いた数を表示して終わる。
受け取った映像は保存も再生もしない(届いたことを確かめるだけ)。

    python tools/rtmp_test_server.py            # 127.0.0.1:1935 で待つ
    配信先 URL:  rtmp://127.0.0.1/live    ストリームキー: 何でもよい
"""

import json
import os
import socket
import struct
import sys


def amf_number(value):
    return b"\x00" + struct.pack(">d", value)


def amf_string(text):
    data = text.encode()
    return b"\x02" + struct.pack(">H", len(data)) + data


def amf_object(fields):
    body = b""
    for key, value in fields.items():
        name = key.encode()
        body += struct.pack(">H", len(name)) + name
        body += amf_number(value) if isinstance(value, (int, float)) else amf_string(value)
    return b"\x03" + body + b"\x00\x00\x09"


AMF_NULL = b"\x05"


def read_command(payload):
    """AMF0 のコマンドから (名前, 番号, 残り) を取り出す。"""
    length = struct.unpack(">H", payload[1:3])[0]
    name = payload[3 : 3 + length].decode()
    rest = payload[3 + length :]
    number = struct.unpack(">d", rest[1:9])[0] if rest[:1] == b"\x00" else 0
    return name, number, rest[9:]


class Connection:
    def __init__(self, sock):
        self.sock = sock
        self.in_chunk_size = 128
        self.out_chunk_size = 128
        self.streams = {}  # チャンクストリーム番号 -> 組み立て途中のメッセージ
        self.received = 0
        self.acked = 0
        self.stats = {"commands": [], "video": 0, "audio": 0, "key": None,
                      "video_codec": None, "audio_codec": None}

    def read(self, count):
        data = b""
        while len(data) < count:
            part = self.sock.recv(count - len(data))
            if not part:
                raise EOFError
            data += part
        self.received += count
        return data

    def send(self, chunk_stream, message_type, stream_id, payload):
        header = bytes([chunk_stream]) + b"\x00\x00\x00"
        header += struct.pack(">I", len(payload))[1:] + bytes([message_type])
        header += struct.pack("<I", stream_id)
        out = header
        for start in range(0, len(payload), self.out_chunk_size):
            if start:
                out += bytes([0xC0 | chunk_stream])
            out += payload[start : start + self.out_chunk_size]
        self.sock.sendall(out)

    def handshake(self):
        self.read(1)  # C0: バージョン
        c1 = self.read(1536)
        self.sock.sendall(b"\x03" + bytes(8) + os.urandom(1528) + c1)  # S0 S1 S2
        self.read(1536)  # C2

    def read_message(self):
        """チャンクを読み、メッセージが 1 つ完成したら (種類, 中身) を返す。"""
        while True:
            first = self.read(1)[0]
            fmt, chunk_stream = first >> 6, first & 0x3F
            if chunk_stream == 0:
                chunk_stream = 64 + self.read(1)[0]
            elif chunk_stream == 1:
                low, high = self.read(2)
                chunk_stream = 64 + low + high * 256
            state = self.streams.setdefault(
                chunk_stream, {"length": 0, "type": 0, "data": b"", "extended": False}
            )
            if fmt <= 2:
                timestamp = int.from_bytes(self.read(3), "big")
                state["extended"] = timestamp == 0xFFFFFF
            if fmt <= 1:
                state["length"] = int.from_bytes(self.read(3), "big")
                state["type"] = self.read(1)[0]
            if fmt == 0:
                self.read(4)  # メッセージストリーム番号
            if state["extended"]:
                self.read(4)
            remaining = state["length"] - len(state["data"])
            state["data"] += self.read(min(self.in_chunk_size, remaining))

            # 受け取った量を定期的に知らせる(知らせないと送信側が止まることがある)
            if self.received - self.acked > 1_000_000:
                self.acked = self.received
                self.send(2, 3, 0, struct.pack(">I", self.received & 0xFFFFFFFF))

            if len(state["data"]) == state["length"]:
                data, state["data"] = state["data"], b""
                return state["type"], data

    def serve(self):
        self.handshake()
        while True:
            message_type, data = self.read_message()
            if message_type == 1:  # チャンクの大きさの変更
                self.in_chunk_size = struct.unpack(">I", data[:4])[0] & 0x7FFFFFFF
            elif message_type == 8:
                self.stats["audio"] += 1
                if self.stats["audio_codec"] is None and data:
                    self.stats["audio_codec"] = {10: "AAC"}.get(data[0] >> 4, data[0] >> 4)
            elif message_type == 9:
                self.stats["video"] += 1
                if self.stats["video_codec"] is None and data:
                    self.stats["video_codec"] = {7: "H.264"}.get(data[0] & 0x0F, data[0] & 0x0F)
            elif message_type == 20:  # コマンド
                name, number, rest = read_command(data)
                self.stats["commands"].append(name)
                if name == "connect":
                    self.send(2, 5, 0, struct.pack(">I", 2_500_000))
                    self.send(2, 6, 0, struct.pack(">IB", 2_500_000, 2))
                    self.send(3, 20, 0, amf_string("_result") + amf_number(number)
                              + amf_object({"fmsVer": "FMS/3,0,1,123", "capabilities": 31})
                              + amf_object({"level": "status",
                                            "code": "NetConnection.Connect.Success",
                                            "description": "Connection succeeded.",
                                            "objectEncoding": 0}))
                elif name == "createStream":
                    self.send(3, 20, 0, amf_string("_result") + amf_number(number)
                              + AMF_NULL + amf_number(1))
                elif name == "publish":
                    # 残りは null のあとにストリームキー(文字列)
                    if rest[:2] == b"\x05\x02":
                        length = struct.unpack(">H", rest[2:4])[0]
                        self.stats["key"] = rest[4 : 4 + length].decode()
                    self.send(3, 20, 1, amf_string("onStatus") + amf_number(0) + AMF_NULL
                              + amf_object({"level": "status",
                                            "code": "NetStream.Publish.Start",
                                            "description": "Start publishing."}))
                elif name in ("releaseStream", "FCPublish"):
                    self.send(3, 20, 0, amf_string("_result") + amf_number(number) + AMF_NULL)


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 1935
    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", port))
    server.listen(1)
    print(f"waiting on rtmp://127.0.0.1:{port}/live", flush=True)
    sock, _ = server.accept()
    connection = Connection(sock)
    try:
        connection.serve()
    except (EOFError, ConnectionError):
        pass
    print(json.dumps(connection.stats, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
