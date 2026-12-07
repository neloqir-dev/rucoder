// 画面(src/)だけをブラウザで開いて、見た目を確かめるための小さなサーバー。
// Rust 側(録画や書き出し)は動かさず、にせの返事を返す。見た目の調整やスクリーンショット用。
//
//   node tools/ui_preview.mjs [ポート番号] [見本の動画が入ったフォルダ]
//
// 動画のフォルダを渡すと、その中の .mp4 をサムネイルと編集画面の見本に使う。
// 渡さなければ、サムネイルは「出せない形式」の表示になる。

import { createServer } from "node:http";
import { createReadStream, existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { extname, join, normalize, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(fileURLToPath(new URL("../src", import.meta.url)));
const port = Number(process.argv[2] ?? 4175);
const mediaDir = process.argv[3] ? resolve(process.argv[3]) : null;
const media = mediaDir && existsSync(mediaDir) ? readdirSync(mediaDir).filter((name) => name.endsWith(".mp4")).sort() : [];

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".mp4": "video/mp4",
};

// ブラウザの中で window.__TAURI__ の代わりをするスクリプト
const MOCK = String.raw`
(() => {
  const MEDIA_COUNT = __MEDIA_COUNT__;
  const listeners = {};
  const emit = (name, payload) => (listeners[name] ?? []).forEach((callback) => callback({ payload }));
  const now = Date.now();
  const hour = 3_600_000;
  const folder = "C:\\Users\\rucoder\\Videos\\Rucoder\\";
  const recordings = [
    { path: folder + "クリップ 12-08 02-04.mp4", kind: "clip", modified: now - 0.2 * hour, bytes: 38_400_000 },
    { path: folder + "録画 12-08 01-31.mp4", kind: "recording", modified: now - 0.8 * hour, bytes: 1_240_000_000 },
    { path: folder + "書き出し 12-08 01-12.mp4", kind: "export", modified: now - 1.1 * hour, bytes: 9_600_000 },
    { path: folder + "録音 12-07 23-40.mp3", kind: "audio", modified: now - 3 * hour, bytes: 5_300_000 },
    { path: folder + "クリップ 12-07 22-15.mp4", kind: "clip", modified: now - 28 * hour, bytes: 41_000_000 },
    { path: folder + "クリップ 12-07 21-58.mp4", kind: "clip", modified: now - 29 * hour, bytes: 36_900_000 },
    { path: folder + "録画 12-05 20-02.mkv", kind: "recording", modified: now - 78 * hour, bytes: 3_820_000_000 },
    { path: folder + "録画 12-02 19-44.mp4", kind: "recording", modified: now - 150 * hour, bytes: 812_000_000 },
  ];
  const mediaFor = (path) => {
    if (!MEDIA_COUNT) return "/__media/none.mp4";
    let sum = 0;
    for (const letter of path) sum += letter.charCodeAt(0);
    return "/__media/" + (sum % MEDIA_COUNT) + ".mp4";
  };

  // プレビュー用の、にせの画面の絵
  function fakeScreen() {
    const canvas = document.createElement("canvas");
    canvas.width = 1280;
    canvas.height = 720;
    const c = canvas.getContext("2d");
    const sky = c.createLinearGradient(0, 0, 0, 720);
    sky.addColorStop(0, "#27406b");
    sky.addColorStop(0.6, "#c9785a");
    sky.addColorStop(1, "#2a2433");
    c.fillStyle = sky;
    c.fillRect(0, 0, 1280, 720);
    c.fillStyle = "#1b1a26";
    c.beginPath();
    c.moveTo(0, 560);
    for (let x = 0; x <= 1280; x += 80) c.lineTo(x, 520 - Math.abs(Math.sin(x / 170)) * 150);
    c.lineTo(1280, 720);
    c.lineTo(0, 720);
    c.fill();
    c.fillStyle = "rgba(255,255,255,0.9)";
    c.font = "600 22px sans-serif";
    c.fillText("HP 86 / 100", 40, 668);
    c.fillStyle = "rgba(255,255,255,0.25)";
    c.fillRect(40, 680, 300, 10);
    c.fillStyle = "#7bd88f";
    c.fillRect(40, 680, 258, 10);
    c.strokeStyle = "rgba(255,255,255,0.8)";
    c.lineWidth = 2;
    c.strokeRect(1080, 40, 160, 160);
    return canvas.toDataURL("image/jpeg", 0.8).split(",")[1];
  }

  const wave = (seed) => Array.from({ length: 400 }, (_, i) =>
    Math.min(1, Math.abs(Math.sin(i * 0.11 * seed) * Math.sin(i * 0.013 * seed + seed)) * 0.9 + (i % (17 + seed) === 0 ? 0.3 : 0.04)));

  const commands = {
    capabilities: () => ({ systemAudio: true, appAudio: true, partialCapture: true, preview: true, h265: true }),
    list_monitors: () => [
      { name: "\\\\.\\DISPLAY1", primary: true, width: 2560, height: 1440, handle: 1 },
      { name: "\\\\.\\DISPLAY2", primary: false, width: 1920, height: 1080, handle: 2 },
    ],
    screen_size: () => [2560, 1440],
    list_microphones: () => [{ id: "mic-1", name: "マイク (USB Audio Device)" }, { id: "mic-2", name: "ヘッドセット (Bluetooth)" }],
    list_cameras: () => ["HD Webcam"],
    list_windows: () => [
      { name: "game.exe", title: "Sunset Ridge", hwnd: 101, width: 1920, height: 1080 },
      { name: "chrome.exe", title: "攻略メモ - Google Chrome", hwnd: 102, width: 1600, height: 900 },
    ],
    list_audio_apps: () => [
      { name: "Discord.exe", title: "Discord", pids: [11] },
      { name: "Spotify.exe", title: "Spotify Premium", pids: [12] },
      { name: "chrome.exe", title: "攻略メモ - Google Chrome", pids: [13] },
    ],
    list_recordings: () => recordings,
    disk_space: () => ({ free: 182_000_000_000, total: 500_000_000_000 }),
    start_preview: () => void setTimeout(() => emit("preview-frame", fakeScreen()), 150),
    stop_preview: () => null,
    set_shortcut: () => null,
    set_encoder: () => ({ gpu: true, os: true, cpu: true, h264: "nvh264enc", h265: "nvh265enc" }),
    get_autostart: () => false,
    set_autostart: () => null,
    start_recording: ({ settings }) => ({
      path: settings.saveFile ? folder + "録画 12-08 02-31.mp4" : null,
      width: 1920,
      height: 1080,
      tracks: ["全体", ...settings.audio.map((source) => source.label)],
      separateFiles: [],
    }),
    check_recording: () => null,
    stop_recording: () => folder + "録画 12-08 02-31.mp4",
    save_replay: () => folder + "クリップ 12-08 02-33.mp4",
    show_overlay: () => null,
    set_camera_layout: () => null,
    audio_info: () => ({ names: ["ゲーム音", "チャット音", "マイク"], peaks: [wave(1), wave(2), wave(3)] }),
    preview_tracks: () => [],
    preview_video: ({ path }) => path,
    video_thumbnail: () => { throw "no thumbnail"; },
    cancel_export: () => null,
    send_to_discord: () => new Promise((done) => setTimeout(done, 800)),
    export_video: () => new Promise((done) => {
      let value = 0;
      const tick = setInterval(() => {
        value += 0.05;
        emit("export-progress", Math.min(value, 1));
        if (value >= 1) {
          clearInterval(tick);
          done({ bytes: 9_600_000, width: 1280, height: 720, path: folder + "書き出し 12-08 02-40.mp4" });
        }
      }, 150);
    }),
  };

  window.__TAURI__ = {
    core: {
      invoke: async (name, args = {}) => {
        if (!commands[name]) throw "preview: unknown command " + name;
        return commands[name](args);
      },
      convertFileSrc: mediaFor,
    },
    event: {
      listen: async (name, callback) => void (listeners[name] ??= []).push(callback),
    },
  };
  window.__preview = { emit };
})();
`;

createServer((request, response) => {
  const url = new URL(request.url, "http://localhost");
  let path = decodeURIComponent(url.pathname);

  if (path === "/__mock.js") {
    response.writeHead(200, { "content-type": TYPES[".js"] });
    response.end(MOCK.replace("__MEDIA_COUNT__", String(media.length)));
    return;
  }

  // 見本の動画。再生位置を動かせるように、範囲の指定(Range)に応える
  const mediaMatch = path.match(/^\/__media\/(\d+)\.mp4$/);
  if (mediaMatch && media[Number(mediaMatch[1])]) {
    const file = join(mediaDir, media[Number(mediaMatch[1])]);
    const size = statSync(file).size;
    const range = /bytes=(\d*)-(\d*)/.exec(request.headers.range ?? "");
    const start = range?.[1] ? Number(range[1]) : 0;
    const end = range?.[2] ? Math.min(Number(range[2]), size - 1) : size - 1;
    response.writeHead(range ? 206 : 200, {
      "content-type": TYPES[".mp4"],
      "accept-ranges": "bytes",
      "content-length": end - start + 1,
      ...(range ? { "content-range": `bytes ${start}-${end}/${size}` } : {}),
    });
    createReadStream(file, { start, end }).pipe(response);
    return;
  }

  if (path === "/") path = "/index.html";
  const file = normalize(join(root, path));
  if (!file.startsWith(root) || !existsSync(file) || !statSync(file).isFile()) {
    response.writeHead(404).end("not found");
    return;
  }
  response.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream", "cache-control": "no-store" });
  if (path === "/index.html") {
    // 画面のスクリプトより先に、にせの __TAURI__ を読み込ませる
    response.end(readFileSync(file, "utf8").replace('<script src="state.js">', '<script src="/__mock.js"></script>\n    <script src="state.js">'));
  } else {
    createReadStream(file).pipe(response);
  }
}).listen(port, "127.0.0.1", () => console.log(`Rucoder UI preview: http://127.0.0.1:${port}`));
