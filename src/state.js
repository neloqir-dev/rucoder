// どの画面からも使う共通部分: Rust の呼び出し口、保存する設定、タブ、メニューなど。

// Rust 側の関数(#[tauri::command])を呼ぶための入口
const { invoke, convertFileSrc } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// 要素を 1 つ探す短い書き方
const $ = (selector) => document.querySelector(selector);

// ---- 保存する設定

// 最初の状態。localStorage(アプリを閉じても消えない保存場所)に保存したものがあれば上書きする
const DEFAULTS = {
  // 機能のオン・オフ(設定画面)。オフの機能は録画や編集の画面から消える
  features: {
    preview: true,
    separateTracks: true,
    overlay: true,
    replay: true,
    autoReplay: false,
    camera: true,
    streaming: false,
    sizeLimit: true,
    discord: true,
  },
  // 録画する範囲: "screen" / "window" / "region"
  target: "screen",
  // 録画するモニターの名前(例: \\.\DISPLAY2)。null ならメインのモニター
  monitorName: null,
  // 保存する形式。audioOnly が true なら映像は録らず、audioFormat の形式で音声だけを保存する
  format: { container: "mp4", codec: "h264", audioOnly: false, audioFormat: "mp3" },
  // 映像の圧縮に使うもの: "auto"(自動)/ "gpu" / "os"(Windows 標準)/ "cpu"
  encoder: "auto",
  // 画面に出す通知: 位置("top-right" など)、出しておく秒数、出すモニター("primary" / "recorded")
  overlay: { corner: "top-right", seconds: 3, monitor: "primary" },
  // 範囲(画面のピクセル)。null ならまだ決めていない
  region: null,
  captureAudio: true,
  showCursor: true,
  clip: { seconds: 30, quality: "high", maxHeight: 1080, fps: 60 },
  // 撮る音。apps はアプリの実行ファイル名、device はマイクの機器 ID
  sources: [
    { label: "ゲーム音", kind: "system", apps: [], device: null, on: true },
    { label: "チャット音", kind: "app", apps: [], device: null, on: true },
    { label: "マイク", kind: "mic", apps: [], device: null, on: true },
  ],
  saveFile: true,
  replay: true,
  streaming: false,
  rtmpServer: "",
  camera: "off",
  // ワイプの位置と幅(録画する映像を 1 としたときの割合)
  pip: { x: 0.74, y: 0.66, width: 0.22 },
  keys: { start: "Control+Shift+F7", stop: "Control+Shift+F8", clip: "Control+Shift+F9" },
  webhook: "",
  // 書き出しの上限(MB)。0 は「元のまま」
  sizeLimit: 10,
};

function loadSettings() {
  let saved = {};
  try {
    saved = JSON.parse(localStorage.getItem("rucoder") ?? "{}");
  } catch {
    saved = {};
  }
  // 保存したものに無い項目は、最初の値で埋める(項目を増やしたときのため)
  const merged = { ...structuredClone(DEFAULTS), ...saved };
  merged.features = { ...DEFAULTS.features, ...saved.features };
  merged.clip = { ...DEFAULTS.clip, ...saved.clip };
  merged.pip = { ...DEFAULTS.pip, ...saved.pip };
  merged.keys = { ...DEFAULTS.keys, ...saved.keys };
  merged.format = { ...DEFAULTS.format, ...saved.format };
  merged.overlay = { ...DEFAULTS.overlay, ...saved.overlay };
  return merged;
}

const settings = loadSettings();

function saveSettings() {
  localStorage.setItem("rucoder", JSON.stringify(settings));
}

// この OS でできること。起動時に Rust 側へ問い合わせて上書きする
let capabilities = { systemAudio: true, appAudio: true, partialCapture: true, preview: true, h265: false };

// ---- 表示の小さな道具

// 12.3 GB、12.3 MB、456 KB のような表示にする
function formatBytes(bytes) {
  if (bytes >= 1_000_000_000) return `${(bytes / 1_000_000_000).toFixed(bytes >= 100_000_000_000 ? 0 : 1)} GB`;
  if (bytes >= 1_000_000) return `${(bytes / 1_000_000).toFixed(bytes >= 100_000_000 ? 0 : 1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1000))} KB`;
}

// 秒を 1:23 のような表示にする
function formatClock(seconds) {
  const whole = Math.max(0, Math.floor(seconds));
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, "0")}`;
}

// "Control+Shift+F9" を "Ctrl + Shift + F9" のように読みやすくする
function formatKey(key) {
  return key
    .split("+")
    .map((part) => part.replace("Control", "Ctrl").replace(/^Key/, "").replace(/^Digit/, ""))
    .join(" + ");
}

// ---- 切り替えボタン(.segments)

// group の中のボタンに、選ばれた印を付ける。押されたら onChange(値) を呼ぶ
function bindSegments(group, onChange) {
  for (const button of group.querySelectorAll("button")) {
    button.addEventListener("click", () => onChange(button.dataset.value));
  }
}

function showSegment(group, value) {
  for (const button of group.querySelectorAll("button")) {
    button.setAttribute("aria-pressed", String(button.dataset.value === String(value)));
  }
}

// ---- タブ

const tabs = document.querySelectorAll(".tabs button");
const tabListeners = []; // タブが変わったときに呼ぶ関数
let currentTab = "record";

function showTab(name) {
  currentTab = name;
  for (const button of tabs) {
    const selected = button.dataset.tab === name;
    button.setAttribute("aria-pressed", String(selected));
    $(`#tab-${button.dataset.tab}`).hidden = !selected;
  }
  for (const listener of tabListeners) listener(name);
}
for (const button of tabs) {
  button.addEventListener("click", () => showTab(button.dataset.tab));
}

// ---- 機能のオン・オフを画面に反映する

// data-feature="名前" の付いた要素を、その機能がオフなら隠す
function applyFeatures() {
  for (const element of document.querySelectorAll("[data-feature]")) {
    element.hidden = !settings.features[element.dataset.feature];
  }
}

// ---- 右クリックのメニュー

const menu = $("#menu");

// items の形:
//   { title: "見出し" } / { separator: true }
//   { label, hint, checked, danger, action, keepOpen }  … 押すと action() を呼んで閉じる(keepOpen なら閉じない)
function openMenu(x, y, items) {
  menu.replaceChildren();
  for (const item of items) {
    if (item.title) {
      const title = document.createElement("span");
      title.className = "menu-title";
      title.textContent = item.title;
      menu.append(title);
    } else if (item.separator) {
      menu.append(document.createElement("hr"));
    } else {
      const button = document.createElement("button");
      button.type = "button";
      button.setAttribute("role", item.checked === undefined ? "menuitem" : "menuitemcheckbox");
      if (item.checked !== undefined) button.setAttribute("aria-checked", String(item.checked));
      if (item.danger) button.className = "danger";
      const label = document.createElement("span");
      label.textContent = item.label;
      button.append(label);
      if (item.hint) {
        const hint = document.createElement("span");
        hint.textContent = item.hint;
        button.append(hint);
      }
      button.addEventListener("click", () => {
        // keepOpen の項目は、押してもメニューを閉じない(いくつも続けて選べるように)
        if (!item.keepOpen) closeMenu();
        item.action();
      });
      menu.append(button);
    }
  }
  menu.hidden = false;
  menu.dataset.x = x;
  menu.dataset.y = y;
  // 画面からはみ出さない位置に置く
  const box = menu.getBoundingClientRect();
  menu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - box.width - 8))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - box.height - 8))}px`;
}

function closeMenu() {
  menu.hidden = true;
}

// ブラウザ標準の右クリックメニュー(「名前を付けて保存」など)は出さない。
// 文字を入力する欄だけは、コピーや貼り付けに使うので残す
document.addEventListener("contextmenu", (event) => {
  if (!event.target.closest("input, textarea")) event.preventDefault();
});

// メニューの外を押したら閉じる。Esc でも閉じる
document.addEventListener("pointerdown", (event) => {
  if (!menu.hidden && !menu.contains(event.target)) closeMenu();
});
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") closeMenu();
});
