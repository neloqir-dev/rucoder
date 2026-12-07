//! 共有: 書き出した動画を Discord に送る。
//!
//! Discord の「ウェブフック」は、チャンネルごとに発行できる投稿用の URL。
//! その URL にファイルを送ると、チャンネルに投稿される。
//! URL を知っている人は誰でも投稿できるので、URL は秘密として扱う(エラー文にも出さない)。

use std::path::Path;

/// Discord のウェブフックの URL かどうか。
/// 入力ミスなどで、関係のない場所へ動画を送ってしまわないための確認。
pub fn is_discord_webhook(url: &str) -> bool {
    ["https://discord.com/api/webhooks/", "https://discordapp.com/api/webhooks/"]
        .iter()
        .any(|prefix| url.starts_with(prefix))
}

/// `file` を `url` に送る。`message` は一緒に投稿する文章(空でもよい)。
pub fn upload(url: &str, file: &Path, message: &str) -> Result<(), String> {
    let bytes = std::fs::read(file).map_err(|e| format!("動画を読めません: {e}"))?;
    let name = file.file_name().unwrap_or_default().to_string_lossy().replace('"', "");

    // multipart という形式で、文章とファイルを 1 つの送信にまとめる。
    // boundary は、中身の区切りに使う「本文に出てこない文字列」
    let boundary = format!(
        "----rucoder{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let payload = serde_json::json!({ "content": message }).to_string();
    let mut body = Vec::with_capacity(bytes.len() + 1024);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\
             Content-Type: application/json\r\n\r\n{payload}\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{name}\"\r\n\
             Content-Type: video/mp4\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let result = ureq::post(url)
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .send_bytes(&body);
    match result {
        Ok(_) => Ok(()),
        // 413 は「大きすぎる」という返事
        Err(ureq::Error::Status(413, _)) => {
            Err("ファイルが大きすぎて送れませんでした。容量の上限を小さくしてください".into())
        }
        Err(ureq::Error::Status(401 | 403 | 404, _)) => {
            Err("送り先が見つかりません。設定のウェブフック URL を確かめてください".into())
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("送り先に受け付けられませんでした(番号 {code})")),
        Err(_) => Err("送り先につながりません。インターネットの接続を確かめてください".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// 1 回だけ送信を受け取り、`status` を返す小さなサーバー。受け取った本文を返す。
    fn serve_once(status: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            // 見出しの終わり(空行)まで読み、Content-Length の分だけ本文を読む
            let (header_end, length) = loop {
                let count = stream.read(&mut chunk).unwrap();
                data.extend_from_slice(&chunk[..count]);
                if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&data[..end]).to_lowercase();
                    let length = header
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map(|value| value.trim().parse::<usize>().unwrap())
                        .unwrap();
                    break (end + 4, length);
                }
            };
            while data.len() < header_end + length {
                let count = stream.read(&mut chunk).unwrap();
                data.extend_from_slice(&chunk[..count]);
            }
            stream
                .write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
                .unwrap();
            data[header_end..].to_vec()
        });
        (url, handle)
    }

    #[test]
    fn uploads_file_and_message() {
        let file = std::env::temp_dir().join("share-test.mp4");
        std::fs::write(&file, b"FAKE-VIDEO-BYTES").unwrap();

        let (url, server) = serve_once("204 No Content");
        upload(&url, &file, "今日のベストプレイ").unwrap();
        let body = String::from_utf8_lossy(&server.join().unwrap()).into_owned();
        assert!(body.contains("FAKE-VIDEO-BYTES"));
        assert!(body.contains("今日のベストプレイ"));
        assert!(body.contains("filename=\"share-test.mp4\""));

        // 大きすぎると言われたら、分かる言葉でエラーにする
        let (url, server) = serve_once("413 Payload Too Large");
        let error = upload(&url, &file, "").unwrap_err();
        server.join().unwrap();
        assert!(error.contains("大きすぎ"));
        // エラー文に送り先の URL を出さない
        assert!(!error.contains("127.0.0.1"));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn accepts_only_discord_webhooks() {
        assert!(is_discord_webhook("https://discord.com/api/webhooks/123/abc"));
        assert!(!is_discord_webhook("https://example.com/api/webhooks/123/abc"));
        assert!(!is_discord_webhook("http://discord.com/api/webhooks/123/abc"));
    }
}
