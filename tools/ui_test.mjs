// 起動中のアプリの画面を自動で操作して、設定 → 録画(範囲・ワイプ・音源・クリップ)→ 編集 → 書き出しを
// 通しで確かめる(Windows 用)。
//
// 1. デバッグ用の口を開けてアプリを起動する:
//      $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=9223"
//      powershell -ExecutionPolicy Bypass -File .\dev.ps1
// 2. 別のターミナルで:  node tools/ui_test.mjs [スクリーンショットを保存するフォルダ]
//
// 画面を数秒録画し、「ビデオ」フォルダに録画・クリップ・書き出しのファイルを作る。
// 途中でショートカットキー(Ctrl + Shift + F9 と F8)を自動で押す。
// 画面の設定は、終わったらテスト前の状態に戻す。

import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";

const port = 9223;
const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
const page = targets.find((target) => target.type === "page");
const socket = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((resolve) => socket.addEventListener("open", resolve));

// デバッグ用の口に命令を送り、返事を待つ
let nextId = 1;
const waiting = new Map();
socket.addEventListener("message", (event) => {
  const message = JSON.parse(event.data);
  waiting.get(message.id)?.(message);
  waiting.delete(message.id);
});
function send(method, params = {}) {
  const id = nextId++;
  socket.send(JSON.stringify({ id, method, params }));
  return new Promise((resolve) => waiting.set(id, resolve));
}

// 画面の中で JavaScript を実行して、結果を受け取る
async function run(expression) {
  const reply = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (reply.result.exceptionDetails) throw new Error(JSON.stringify(reply.result.exceptionDetails));
  return reply.result.result.value;
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const element = (selector) => `document.querySelector(${JSON.stringify(selector)})`;
const text = (selector) => run(`${element(selector)}.textContent`);
const click = (selector) => run(`${element(selector)}.click()`);
// チェックボックスを、指定の状態と違うときだけクリックする
const setChecked = (selector, checked) =>
  run(`(() => { const e = ${element(selector)}; if (e.checked !== ${checked}) e.click(); })()`);
// 入力欄の値を変えて、人が操作したときと同じイベントを起こす
const choose = (selector, value, eventName = "change") =>
  run(`(() => {
    const e = ${element(selector)};
    e.value = ${JSON.stringify(value)};
    e.dispatchEvent(new Event(${JSON.stringify(eventName)}));
  })()`);
// 表示が prefix で始まり、かつ except と違うものになるまで待つ
async function waitFor(selector, prefix, seconds, except = null) {
  for (let i = 0; i < seconds * 5; i++) {
    const current = await text(selector);
    if (current.startsWith(prefix) && current !== except) return current;
    await sleep(200);
  }
  throw new Error(`${selector} is not "${prefix}". now: ${await text(selector)}`);
}
async function waitUntil(expression, seconds, what) {
  for (let i = 0; i < seconds * 5; i++) {
    if (await run(expression)) return;
    await sleep(200);
  }
  throw new Error(`timeout: ${what}`);
}
const invoke = (command, args = {}) =>
  run(`window.__TAURI__.core.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)})`);

// ---- 本物のマウス操作(ドラッグや右クリックは、これでないと再現できない)

// 要素の位置。fx, fy は要素の中の割合(0.5, 0.5 がまんなか)
// ドラッグの途中で画面がスクロールすると位置がずれるので、スクロールは scrollTo で先に済ませておく
const scrollTo = (selector) => run(`${element(selector)}.scrollIntoView({ block: "center" })`);
async function pointIn(selector, fx = 0.5, fy = 0.5) {
  const box = await run(`(() => { const b = ${element(selector)}.getBoundingClientRect(); return [b.left, b.top, b.width, b.height]; })()`);
  return [box[0] + box[2] * fx, box[1] + box[3] * fy];
}
const mouse = (type, [x, y], button = "left") =>
  send("Input.dispatchMouseEvent", {
    type, x, y, button,
    buttons: type === "mouseReleased" ? 0 : button === "right" ? 2 : 1,
    clickCount: type === "mouseMoved" ? 0 : 1,
  });
async function dragFromTo(from, to) {
  await mouse("mouseMoved", from);
  await mouse("mousePressed", from);
  for (let step = 1; step <= 8; step++) {
    await mouse("mouseMoved", [from[0] + ((to[0] - from[0]) * step) / 8, from[1] + ((to[1] - from[1]) * step) / 8]);
    await sleep(40);
  }
  await mouse("mouseReleased", to);
  await sleep(150);
}
const pressKeys = (keys) =>
  execFileSync("powershell", [
    "-NoProfile",
    "-Command",
    `Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait('${keys}')`,
  ]);
async function screenshot(name) {
  if (!process.argv[2]) return;
  const shot = await send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(process.argv[2], name), Buffer.from(shot.result.data, "base64"));
}

const result = {};

// テスト前の設定を覚えておく(最後に戻す)
await waitUntil(`document.querySelector("#toggle").textContent === "録画する" && typeof recordings !== "undefined"`, 30, "app ready");
const savedSettings = await run(`localStorage.getItem("rucoder")`);
const autostartBefore = await invoke("get_autostart");

try {
  // ---- 設定画面: 自動起動の切り替えが OS に反映されること、キーの一覧が出ること
  await click('[data-tab="settings"]');
  await setChecked("#autostart", true);
  await sleep(800);
  result.autostartOn = await invoke("get_autostart");
  await setChecked("#autostart", false);
  await sleep(800);
  result.autostartOff = await invoke("get_autostart");
  result.keyHints = await text("#key-hints");
  for (const feature of ["preview", "separateTracks", "replay", "camera", "sizeLimit"]) {
    await setChecked(`[data-setting="${feature}"]`, true);
  }
  await setChecked('[data-setting="autoReplay"]', false);
  await screenshot("settings.png");

  // ---- 録画画面: プレビューが届くこと
  await click('[data-tab="record"]');
  await waitUntil(`document.querySelector("#preview-img").src.startsWith("data:image/jpeg")`, 15, "preview frame");
  result.preview = "届いた";

  // 範囲をドラッグで決める
  await click('#target [data-value="region"]');
  await scrollTo("#stage");
  await dragFromTo(await pointIn("#stage", 0.05, 0.08), await pointIn("#stage", 0.55, 0.6));
  result.regionAfterDraw = await text("#frame-size");
  // 右下のつまみで広げる
  await dragFromTo(await pointIn('.region-handle[data-dir="se"]'), await pointIn("#stage", 0.7, 0.75));
  result.regionAfterResize = await text("#frame-size");

  // ワイプ: テスト映像にして、ドラッグで動かす
  await choose("#camera", "test");
  const pipBefore = await run(`JSON.stringify(settings.pip)`);
  await dragFromTo(await pointIn("#pip", 0.4, 0.4), await pointIn("#frame", 0.2, 0.25));
  result.pipMoved = (await run(`JSON.stringify(settings.pip)`)) !== pipBefore;

  // 小さなボタンを押すとパネルが開くこと。クリップの設定を変える
  await click("#clip-chip");
  result.clipPanelOpen = await run(`!document.querySelector("#clip-popover").hidden`);
  await choose("#clip-seconds", "15");
  await choose("#clip-quality", "mid");
  await choose("#clip-height", "720");
  await choose("#clip-fps", "30");
  await click("#clip-chip");
  result.clipChip = await text("#clip-chip");

  // 撮る音: 右クリックでメニューが出ること。音源を足して、アプリを 1 つ選ぶ
  await run(`settings.sources = structuredClone(DEFAULTS.sources); showSources()`);
  await scrollTo("#sources");
  const chat = await pointIn("#sources .source:nth-child(2)", 0.5, 0.5);
  await mouse("mousePressed", chat, "right");
  await mouse("mouseReleased", chat, "right");
  await sleep(600);
  result.menuItems = await run(`[...document.querySelectorAll("#menu button")].map((b) => b.firstChild.textContent).slice(0, 4)`);
  await run(`closeMenu()`);
  await click("#add-source");
  await sleep(800);
  // メニューの 2 番目(「PC の音すべて」の次)が最初のアプリ
  await run(`document.querySelectorAll("#menu button")[1].click()`);
  result.sources = await run(`[...document.querySelectorAll("#sources .source-name")].map((n) => n.textContent)`);

  // ---- 録画: 保存 + リプレイで始め、ボタンとキーでクリップし、キーで止める
  await setChecked("#capture-audio", true);
  await setChecked("#save-file", true);
  await setChecked("#replay", true);
  await click("#toggle");
  result.recording = await waitFor("#status", "録画中", 20);
  await sleep(3500);
  // 録画中にワイプを動かす
  await scrollTo("#stage");
  await dragFromTo(await pointIn("#pip", 0.4, 0.4), await pointIn("#frame", 0.7, 0.3));
  await sleep(1500);
  await screenshot("record.png");
  await click("#clip");
  result.clipByButton = await waitFor("#status", "クリップを保存しました", 20);
  await sleep(1500);
  pressKeys("^+{F9}");
  result.clipByKey = await waitFor("#status", "クリップを保存しました", 20, result.clipByButton);
  result.timer = await text("#timer");
  pressKeys("^+{F8}");
  result.saved = await waitFor("#status", "保存しました", 20);
  const savedPath = result.saved.replace("保存しました: ", "");

  // ---- 録画された一覧から、いま録った動画を編集画面で開く
  await waitUntil(`[...document.querySelectorAll(".video-card")].some((c) => c.dataset.path === ${JSON.stringify(savedPath)})`, 15, "gallery card");
  result.galleryCards = await run(`document.querySelectorAll(".video-card").length`);
  await run(`[...document.querySelectorAll(".video-card")].find((c) => c.dataset.path === ${JSON.stringify(savedPath)}).click()`);
  await waitFor("#edit-status", "範囲と音を", 20);
  await waitUntil(`document.querySelectorAll("#tracks .lane").length > 0`, 20, "tracks");
  result.tracks = await run(`[...document.querySelectorAll("#tracks .track-title strong")].map((n) => n.textContent)`);
  result.previewSeconds = await run(`document.querySelector("#preview").duration`);

  // 範囲: 開始のつまみを右へ、終了のつまみを左へドラッグ
  await scrollTo("#film");
  await dragFromTo(await pointIn("#handle-start"), await pointIn("#film", 0.2, 0.5));
  await dragFromTo(await pointIn("#handle-end"), await pointIn("#film", 0.8, 0.5));
  result.range = await text("#range-text");
  // 音: 1 つ目を 50 % に、2 つ目を消音に
  await choose("#tracks .lane:nth-child(1) input[type=range]", "50", "input");
  await click("#tracks .lane:nth-child(2) .sound-button");
  result.trackValues = await run(`[...document.querySelectorAll("#tracks .track-title span")].map((n) => n.textContent)`);
  // 容量: 10 MB
  await click('#size-limit [data-value="10"]');
  result.sizeNote = await text("#size-note");
  await sleep(1500);
  await screenshot("edit.png");
  await click("#export-save");
  result.exported = await waitFor("#edit-status", "書き出しました", 90);
} finally {
  // 設定をテスト前の状態に戻す
  await run(savedSettings === null ? `localStorage.removeItem("rucoder")` : `localStorage.setItem("rucoder", ${JSON.stringify(savedSettings)})`);
  await invoke("set_autostart", { enabled: autostartBefore });
  result.autostartRestored = (await invoke("get_autostart")) === autostartBefore;
}

console.log(JSON.stringify(result, null, 2));
socket.close();
