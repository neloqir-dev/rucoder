// 録画画面: プレビュー、範囲とワイプのドラッグ、撮る音、出力、録画とクリップ、録画された一覧。
// (invoke、settings、openMenu などは state.js で用意したものを使う)

const toggle = $("#toggle");
const clipButton = $("#clip");
const timer = $("#timer");
const status = $("#status");
const targetGroup = $("#target");
const windowSelect = $("#window-select");
const monitorSelect = $("#monitor-select");
const stage = $("#stage");
const frame = $("#frame");
const shade = $("#shade");
const frameSize = $("#frame-size");
const pip = $("#pip");
const previewImage = $("#preview-img");
const stageNote = $("#stage-note");
const sourcesBox = $("#sources");
const gallery = $("#gallery");

let recording = false; // 録画・配信・リプレイ待機のどれかが動いている
let replayActive = false; // リプレイを使って開始している
let busy = false; // 開始・停止の処理中
let startedAt = 0;
let tick = null;
let screenSize = [1920, 1080]; // 録画するモニターの大きさ(ピクセル)。起動時に問い合わせる
let monitors = []; // つながっているモニター(メインが先頭)
let microphones = []; // つながっているマイク
let disk = null; // 「ビデオ」フォルダのドライブの空き容量 { free, total }
let diskWarned = false; // 録画中に「空きが少ない」と 1 回知らせたら true

function showStatus(text, isError = false) {
  status.textContent = text;
  status.classList.toggle("error", isError);
}

// ================================================================ 録画する範囲

// いま録画する範囲(画面全体を 1 とした割合)。範囲指定でなければ画面全体
function frameRect() {
  const region = settings.target === "region" ? settings.region : null;
  if (!region) return { x: 0, y: 0, width: 1, height: 1 };
  return {
    x: region.x / screenSize[0],
    y: region.y / screenSize[1],
    width: region.width / screenSize[0],
    height: region.height / screenSize[1],
  };
}

// 録画する映像の大きさ(ピクセル)。ウィンドウのときは選んだウィンドウの大きさ
function sourceSize() {
  if (settings.target === "region" && settings.region) return [settings.region.width, settings.region.height];
  if (settings.target === "window") {
    const option = windowSelect.selectedOptions[0];
    if (option?.dataset.width) return [Number(option.dataset.width), Number(option.dataset.height)];
  }
  return screenSize;
}

// 解像度の上限を当てはめた、出力の大きさ
function outputSize() {
  const [width, height] = sourceSize();
  const max = settings.clip.maxHeight;
  if (!max || height <= max) return [width, height];
  return [Math.round((width * max) / height), max];
}

// 枠とワイプを、いまの設定どおりの位置に置く
function showFrame() {
  const rect = frameRect();
  const isRegion = settings.target === "region";
  stage.classList.toggle("region", isRegion);
  frame.style.left = `${rect.x * 100}%`;
  frame.style.top = `${rect.y * 100}%`;
  frame.style.width = `${rect.width * 100}%`;
  frame.style.height = `${rect.height * 100}%`;

  // 範囲の外を暗くする。clip-path で、幕から範囲の形を切り抜く
  shade.hidden = !isRegion;
  const [l, t, r, b] = [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height].map((v) => `${v * 100}%`);
  shade.style.clipPath = `polygon(evenodd, 0 0, 100% 0, 100% 100%, 0 100%, 0 0, ${l} ${t}, ${r} ${t}, ${r} ${b}, ${l} ${b}, ${l} ${t})`;

  frameSize.hidden = !isRegion;
  if (isRegion && settings.region) frameSize.textContent = `${settings.region.width} × ${settings.region.height}`;
  for (const handle of frame.querySelectorAll(".region-handle")) handle.hidden = !isRegion || recording;

  // ワイプ: カメラを使うときだけ出す。位置と幅は、録画する範囲に対する割合
  pip.hidden = !(settings.features.camera && settings.camera !== "off") || settings.format.audioOnly;
  pip.style.left = `${settings.pip.x * 100}%`;
  pip.style.top = `${settings.pip.y * 100}%`;
  pip.style.width = `${settings.pip.width * 100}%`;
  // カメラの縦横比は 4:3 として表示する。枠の縦横比が変わっても形が崩れないよう、高さを計算する
  const box = frame.getBoundingClientRect();
  pip.style.height = box.width ? `${((settings.pip.width * box.width * 3) / 4 / box.height) * 100}%` : "30%";

  showChips();
}

// 範囲の四隅と辺に付けるつまみ。dir は動かす辺("n" は上、"se" は右下、など)
for (const [dir, x, y] of [
  ["nw", 0, 0], ["n", 50, 0], ["ne", 100, 0], ["w", 0, 50],
  ["e", 100, 50], ["sw", 0, 100], ["s", 50, 100], ["se", 100, 100],
]) {
  const handle = document.createElement("span");
  handle.className = "handle region-handle";
  handle.dataset.dir = dir;
  handle.style.left = `${x}%`;
  handle.style.top = `${y}%`;
  handle.style.cursor = { n: "ns", s: "ns", e: "ew", w: "ew", nw: "nwse", se: "nwse", ne: "nesw", sw: "nesw" }[dir] + "-resize";
  frame.append(handle);
}

// ---- マウスでのドラッグ(範囲を作る・動かす・大きさを変える、ワイプを動かす・大きさを変える)

let drag = null; // ドラッグ中の情報。していなければ null

// マウスの位置を、プレビュー全体に対する割合(0〜1)で返す
function stagePoint(event) {
  const box = stage.getBoundingClientRect();
  return {
    x: Math.min(Math.max((event.clientX - box.left) / box.width, 0), 1),
    y: Math.min(Math.max((event.clientY - box.top) / box.height, 0), 1),
  };
}

// 割合で表した四角を、画面のピクセル(偶数)に直して範囲として保存する
function setRegion(left, top, right, bottom) {
  const even = (value) => Math.round(value / 2) * 2;
  const width = Math.max(64, even((right - left) * screenSize[0]));
  const height = Math.max(64, even((bottom - top) * screenSize[1]));
  settings.region = {
    x: Math.min(even(left * screenSize[0]), screenSize[0] - width),
    y: Math.min(even(top * screenSize[1]), screenSize[1] - height),
    width: Math.min(width, screenSize[0]),
    height: Math.min(height, screenSize[1]),
  };
}

stage.addEventListener("pointerdown", (event) => {
  if (event.button !== 0) return;
  const point = stagePoint(event);
  const rect = frameRect();
  const onPip = event.target.closest("#pip");

  if (onPip) {
    // ワイプは録画中でも動かせる
    drag = { kind: event.target.id === "pip-handle" ? "pip-size" : "pip-move", start: point, pip: { ...settings.pip } };
  } else if (settings.target === "region" && !recording) {
    const handle = event.target.closest(".region-handle");
    if (handle) drag = { kind: "resize", dir: handle.dataset.dir, rect };
    else if (event.target === frame) drag = { kind: "move", start: point, rect };
    else drag = { kind: "new", start: point }; // 枠の外から引き始めたら、新しい範囲を作る
  }
  if (drag) stage.setPointerCapture(event.pointerId);
});

stage.addEventListener("pointermove", (event) => {
  if (!drag) return;
  const point = stagePoint(event);
  const rect = drag.rect;

  if (drag.kind === "new") {
    setRegion(Math.min(drag.start.x, point.x), Math.min(drag.start.y, point.y), Math.max(drag.start.x, point.x), Math.max(drag.start.y, point.y));
  } else if (drag.kind === "move") {
    const left = Math.min(Math.max(rect.x + point.x - drag.start.x, 0), 1 - rect.width);
    const top = Math.min(Math.max(rect.y + point.y - drag.start.y, 0), 1 - rect.height);
    setRegion(left, top, left + rect.width, top + rect.height);
  } else if (drag.kind === "resize") {
    // 動かす辺だけをマウスの位置に合わせる
    let [left, top, right, bottom] = [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height];
    if (drag.dir.includes("w")) left = Math.min(point.x, right - 0.04);
    if (drag.dir.includes("e")) right = Math.max(point.x, left + 0.04);
    if (drag.dir.includes("n")) top = Math.min(point.y, bottom - 0.04);
    if (drag.dir.includes("s")) bottom = Math.max(point.y, top + 0.04);
    setRegion(left, top, right, bottom);
  } else {
    // ワイプ。動いた量を、録画する範囲に対する割合に直す
    const frameNow = frameRect();
    const dx = (point.x - drag.start.x) / frameNow.width;
    const dy = (point.y - drag.start.y) / frameNow.height;
    if (drag.kind === "pip-move") {
      settings.pip.x = Math.min(Math.max(drag.pip.x + dx, 0), 1 - settings.pip.width);
      settings.pip.y = Math.min(Math.max(drag.pip.y + dy, 0), 0.95);
    } else {
      settings.pip.width = Math.min(Math.max(drag.pip.width + dx, 0.08), 1 - settings.pip.x);
    }
  }
  showFrame();
});

stage.addEventListener("pointerup", async () => {
  if (!drag) return;
  const wasPip = drag.kind.startsWith("pip");
  drag = null;
  saveSettings();
  // 録画中にワイプを動かしたら、すぐ録画に反映する
  if (wasPip && recording) {
    try {
      await invoke("set_camera_layout", { layout: settings.pip });
    } catch (error) {
      showStatus(String(error), true);
    }
  }
});

// ---- 画面全体 / ウィンドウ / 範囲 の切り替え

function showTarget() {
  showSegment(targetGroup, settings.target);
  windowSelect.hidden = settings.target !== "window";
  // ウィンドウを録るときは、どのモニターかは関係ないので出さない
  monitorSelect.hidden = monitors.length < 2 || settings.target === "window";
  // 範囲がいまのモニターからはみ出していたら(モニターを変えたときなど)、置き直す
  const region = settings.region;
  if (region && (region.x + region.width > screenSize[0] || region.y + region.height > screenSize[1])) {
    settings.region = null;
  }
  if (settings.target === "region" && !settings.region) {
    // 最初は、画面のまんなかに 1280 × 720(画面が小さければその半分)の範囲を置く
    const width = Math.min(1280, screenSize[0] / 2) & ~1;
    const height = Math.min(720, screenSize[1] / 2) & ~1;
    settings.region = { x: ((screenSize[0] - width) / 2) & ~1, y: ((screenSize[1] - height) / 2) & ~1, width, height };
  }
  if (settings.target === "window") loadWindows();
  showFrame();
}

bindSegments(targetGroup, (value) => {
  settings.target = value;
  saveSettings();
  showTarget();
});

// 開いているウィンドウを選択肢に並べる
async function loadWindows() {
  const selected = windowSelect.value;
  const windows = await invoke("list_windows");
  windowSelect.replaceChildren();
  for (const window of windows) {
    const option = new Option(`${window.name} — ${window.title}`, String(window.hwnd));
    option.dataset.width = window.width;
    option.dataset.height = window.height;
    windowSelect.append(option);
  }
  if (windows.some((window) => String(window.hwnd) === selected)) windowSelect.value = selected;
  showChips();
}
windowSelect.addEventListener("pointerdown", () => {
  if (!recording) loadWindows();
});
windowSelect.addEventListener("change", showChips);

// ================================================================ モニター

// 録画するモニター。設定で選んだものが見つからなければメイン
function currentMonitor() {
  return monitors.find((monitor) => monitor.name === settings.monitorName) ?? monitors[0] ?? null;
}

// モニターの一覧を問い合わせて、選択肢と画面の大きさを更新する
async function loadMonitors() {
  monitors = await invoke("list_monitors");
  monitorSelect.replaceChildren();
  monitors.forEach((monitor, index) => {
    const label = `モニター ${index + 1}${monitor.primary ? "(メイン)" : ""} ${monitor.width} × ${monitor.height}`;
    monitorSelect.append(new Option(label, monitor.name));
  });
  const monitor = currentMonitor();
  if (monitor) {
    monitorSelect.value = monitor.name;
    screenSize = [monitor.width, monitor.height];
  } else {
    screenSize = await invoke("screen_size");
  }
  stage.style.aspectRatio = `${screenSize[0]} / ${screenSize[1]}`;
}

monitorSelect.addEventListener("change", async () => {
  settings.monitorName = monitorSelect.value;
  saveSettings();
  await loadMonitors();
  showTarget();
  showPreview();
});

// ================================================= 小さなボタンと、開くパネル

const captureChip = $("#capture-chip");
const clipChip = $("#clip-chip");
const formatChip = $("#format-chip");
const popovers = [
  [captureChip, $("#capture-popover")],
  [clipChip, $("#clip-popover")],
  [formatChip, $("#format-popover")],
];

function closePopovers(except = null) {
  for (const [chip, popover] of popovers) {
    if (popover === except) continue;
    popover.hidden = true;
    chip.setAttribute("aria-expanded", "false");
  }
}
for (const [chip, popover] of popovers) {
  chip.addEventListener("click", () => {
    const open = popover.hidden;
    closePopovers();
    popover.hidden = !open;
    chip.setAttribute("aria-expanded", String(open));
  });
}
// パネルの外を押したら閉じる
document.addEventListener("pointerdown", (event) => {
  if (!event.target.closest(".popover-anchor")) closePopovers();
});

const CLIP_LABELS = { 15: "15 秒", 30: "30 秒", 60: "1 分", 120: "2 分" };
const QUALITY_LABELS = { high: "高", mid: "中", low: "低" };

// 画質・大きさ・コマ数から、映像 1 秒あたりのデータ量(kbit)を見積もる。Rust 側の計算と同じ式
function estimateKbps() {
  const [width, height] = outputSize();
  const base = { low: 4000, mid: 8000, high: 14000 }[settings.clip.quality];
  const frames = settings.clip.fps > 30 ? 1.4 : 1;
  // H.265 は同じ画質を約 6 割のデータ量で出せる
  const codec = currentCodec() === "h265" ? 0.6 : 1;
  return Math.min(Math.max(base * ((width * height) / (1920 * 1080)) ** 0.75 * frames, 800), 40000) * codec;
}

// 音声の形式ごとの、1 秒あたりのデータ量(kbit)のおおよその値
const AUDIO_KBPS = { mp3: 192, m4a: 160, opus: 160, flac: 900, wav: 1536 };
const AUDIO_NAMES = { mp3: "MP3", m4a: "M4A", opus: "Opus", flac: "FLAC", wav: "WAV" };

// 録画(録音)1 秒あたりに増えるファイルの大きさ(バイト)の見積もり
function estimateBytesPerSecond() {
  if (settings.format.audioOnly) {
    // 音源ごとにも分けて保存するときは、混ぜたものと音源ごとのファイルの分を足す
    const sources = settings.sources.filter((source) => source.on).length;
    const files = settings.features.separateTracks && sources > 1 ? sources + 1 : 1;
    return (AUDIO_KBPS[settings.format.audioFormat] * files * 1000) / 8;
  }
  // 音声は 1 本あたり約 160 kbit として足す
  return ((estimateKbps() + 160) * 1000) / 8;
}

// 実際に使う圧縮方式。配信は H.264 だけ、H.265 が使えない PC でも H.264 にする
function currentCodec() {
  if (!capabilities.h265) return "h264";
  if (settings.features.streaming && settings.streaming) return "h264";
  return settings.format.codec;
}

// ボタンの文字と、パネルの中の見積もりを更新する
function showChips() {
  captureChip.textContent = settings.captureAudio ? "画面と音" : "画面だけ";
  showFormat();
  const [, height] = outputSize();
  const clip = settings.clip;
  clipChip.textContent = `${CLIP_LABELS[clip.seconds]}、${QUALITY_LABELS[clip.quality]}、${height}p、${clip.fps} コマ`;

  const bytesPerSecond = ((estimateKbps() + 160) * 1000) / 8;
  $("#clip-estimate").textContent =
    `クリップ 1 つは約 ${formatBytes(bytesPerSecond * clip.seconds)}、録画は 1 分あたり約 ${formatBytes(bytesPerSecond * 60)} になります(予想)。`;
  clipButton.textContent = `直前 ${CLIP_LABELS[clip.seconds]}をクリップ`;
  $("#replay-sub").textContent = `直前 ${CLIP_LABELS[clip.seconds]}を保持`;
  showDiskSpace();
}

// ---- 保存する形式

const formatKind = $("#format-kind");
const formatContainer = $("#format-container");
const formatCodec = $("#format-codec");
const audioFormat = $("#audio-format");

// 形式のボタンの文字と、パネルの中身を、いまの設定に合わせる
function showFormat() {
  const format = settings.format;
  const audioOnly = format.audioOnly;
  showSegment(formatKind, audioOnly ? "audio" : "video");
  $("#video-format").hidden = audioOnly;
  $("#audio-format-field").hidden = !audioOnly;
  formatContainer.value = format.container;
  formatCodec.value = currentCodec();
  audioFormat.value = format.audioFormat;
  // H.265 を使えない PC では選べないようにする
  formatCodec.querySelector('[value="h265"]').disabled = !capabilities.h265;

  formatChip.textContent = audioOnly
    ? `音声だけ(${AUDIO_NAMES[format.audioFormat]})`
    : `${format.container.toUpperCase()}(${currentCodec() === "h265" ? "H.265" : "H.264"})`;

  // 選んだものの説明
  const notes = [];
  if (audioOnly) {
    notes.push("映像は録らず、音だけを保存します。");
    if (settings.features.separateTracks) notes.push("音源が 2 つ以上あるときは、まとめた音と、音源ごとのファイルを保存します。");
  } else {
    if (format.container === "mkv") notes.push("MKV は、録画中に PC が止まっても、それまでの分が残りやすい形式です。");
    if (!capabilities.h265) notes.push("この PC では H.265 で録画できないため、H.264 を使います。");
    else if (format.codec === "h265" && currentCodec() === "h264") notes.push("配信するときは H.264 を使います。");
    else if (currentCodec() === "h265") notes.push("H.265 は H.264 より約 4 割小さくなりますが、古い機器や一部のサイトでは再生できません。");
    notes.push("VVC(H.266)と AV1 は、この PC で録画に使える部品がないため選べません。");
  }
  $("#format-note").textContent = notes.join("");

  toggle.textContent = recording ? toggle.textContent : audioOnly ? "録音する" : "録画する";
  showOutputs();
}

bindSegments(formatKind, (value) => {
  settings.format.audioOnly = value === "audio";
  saveSettings();
  showChips();
  showFrame();
});
for (const [element, key] of [
  [formatContainer, "container"],
  [formatCodec, "codec"],
  [audioFormat, "audioFormat"],
]) {
  element.addEventListener("change", () => {
    settings.format[key] = element.value;
    saveSettings();
    showChips();
  });
}

// ---- 空き容量

// 空き容量と、いまの設定であと何時間くらい録れるかを表示する(問い合わせは refreshDiskSpace で)
function showDiskSpace() {
  const element = $("#disk-space");
  if (!disk) {
    element.textContent = "";
    return;
  }
  const seconds = disk.free / estimateBytesPerSecond();
  const hours = seconds / 3600;
  const left = hours >= 1 ? `約 ${hours >= 10 ? Math.floor(hours) : hours.toFixed(1)} 時間分` : `約 ${Math.max(0, Math.floor(seconds / 60))} 分`;
  element.textContent = `空き ${formatBytes(disk.free)}(いまの設定で${left})`;
  // 残りが 2 GB か 30 分を切ったら、赤くして知らせる
  const low = disk.free < 2_000_000_000 || seconds < 30 * 60;
  element.classList.toggle("low", low);
  if (low && recording && !diskWarned) {
    diskWarned = true;
    notify("保存先の空き容量が少なくなっています", "error");
  }
}

async function refreshDiskSpace() {
  try {
    disk = await invoke("disk_space");
  } catch {
    disk = null;
  }
  showDiskSpace();
}

// パネルの中の入力欄と設定をつなぐ。[要素, 読む関数, 書く関数]
const clipFields = [
  ["#clip-seconds", () => settings.clip.seconds, (v) => (settings.clip.seconds = Number(v))],
  ["#clip-quality", () => settings.clip.quality, (v) => (settings.clip.quality = v)],
  ["#clip-height", () => settings.clip.maxHeight, (v) => (settings.clip.maxHeight = Number(v))],
  ["#clip-fps", () => settings.clip.fps, (v) => (settings.clip.fps = Number(v))],
];
for (const [selector, read, write] of clipFields) {
  const element = $(selector);
  element.value = String(read());
  element.addEventListener("change", () => {
    write(element.value);
    saveSettings();
    showChips();
  });
}

// チェックボックスと設定をつなぐ。[要素, 設定の名前]
for (const [selector, key] of [
  ["#capture-audio", "captureAudio"],
  ["#show-cursor", "showCursor"],
  ["#save-file", "saveFile"],
  ["#replay", "replay"],
  ["#streaming", "streaming"],
]) {
  const element = $(selector);
  element.checked = settings[key];
  element.addEventListener("change", () => {
    settings[key] = element.checked;
    saveSettings();
    showChips();
    showOutputs();
    showSources();
  });
}

// ================================================================== 出力

const rtmpServer = $("#rtmp-server");
const rtmpKey = $("#rtmp-key");
const camera = $("#camera");

// 「配信する」がオフの間は、配信先の入力欄を使えなくする。
// 音声だけを録るときは、ファイルに保存するだけにする(リプレイ、ワイプ、配信は映像が要る)
function showOutputs() {
  const audioOnly = settings.format.audioOnly;
  $("#output-note").hidden = !audioOnly;
  for (const element of [$("#save-file"), $("#replay"), $("#streaming"), camera]) {
    element.disabled = recording || audioOnly;
  }
  rtmpServer.disabled = !settings.streaming || recording || audioOnly;
  rtmpKey.disabled = !settings.streaming || recording || audioOnly;
}

// 配信先サーバーの URL は覚えておく。ストリームキーは秘密の情報なので保存しない(毎回入力する)
rtmpServer.value = settings.rtmpServer;
rtmpServer.addEventListener("change", () => {
  settings.rtmpServer = rtmpServer.value.trim();
  saveSettings();
});

// 配信先の URL を「サーバー URL/ストリームキー」の形に組み立てる。配信しないなら null
function currentRtmpUrl() {
  if (!(settings.features.streaming && settings.streaming)) return null;
  const server = rtmpServer.value.trim().replace(/\/+$/, "");
  const key = rtmpKey.value.trim();
  if (!server || !key) throw "配信するには、サーバー URL とストリームキーを入力してください";
  return `${server}/${key}`;
}

// つながっているカメラを、ワイプの選択肢に足す
async function loadCameras() {
  for (const name of await invoke("list_cameras")) {
    camera.append(new Option(name, `device:${name}`));
  }
  // 前に選んだカメラがもうなければ「なし」に戻す
  camera.value = [...camera.options].some((option) => option.value === settings.camera) ? settings.camera : "off";
  settings.camera = camera.value;
  showFrame();
}
camera.addEventListener("change", () => {
  settings.camera = camera.value;
  saveSettings();
  showFrame();
});

// ================================================================= 撮る音

// 音源の説明(名前の下に出す小さな文字)
function sourceDetail(source) {
  if (source.kind === "system") return "PC の音すべて";
  if (source.kind === "mic") {
    return microphones.find((mic) => mic.id === source.device)?.name ?? "既定のマイク";
  }
  return source.apps.length ? source.apps.map((app) => app.replace(/\.exe$/i, "")).join("、") : "右クリックでアプリを選ぶ";
}

// 一覧を作り直す。基本は 3 つ分の高さで、増えた分は下にスクロールすると出てくる
function showSources() {
  sourcesBox.replaceChildren();
  settings.sources.forEach((source, index) => {
    const row = document.createElement("div");
    row.className = "source";

    const on = document.createElement("button");
    on.type = "button";
    on.className = "sound-button";
    on.setAttribute("aria-pressed", String(source.on && settings.captureAudio));
    on.setAttribute("aria-label", `${source.label}を録る`);
    on.textContent = source.label;
    on.disabled = recording || !settings.captureAudio;
    on.addEventListener("click", () => {
      source.on = !source.on;
      saveSettings();
      showSources();
    });

    const name = document.createElement("div");
    name.className = "source-name";
    const label = document.createElement("strong");
    label.textContent = source.label;
    label.title = "ダブルクリックで名前を変える";
    label.addEventListener("dblclick", () => {
      if (!recording) renameSource(index);
    });
    const detail = document.createElement("span");
    detail.textContent = sourceDetail(source);
    name.append(label, detail);

    // 右クリックと同じメニューを、ボタンからも開けるようにする
    const more = document.createElement("button");
    more.type = "button";
    more.className = "more-button";
    more.setAttribute("aria-label", `${source.label}に使う音を選ぶ`);
    more.textContent = "⋯";
    more.disabled = recording;
    more.addEventListener("click", () => {
      const box = more.getBoundingClientRect();
      openSourceMenu(index, box.left, box.bottom);
    });

    row.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      if (!recording) openSourceMenu(index, event.clientX, event.clientY);
    });
    row.append(on, name, more);
    sourcesBox.append(row);
  });
  $("#add-source").disabled = recording;
}

// 音源のメニュー: どのアプリ(どのマイク)の音を使うかを選ぶ。
// アプリは押すたびに選ぶ・外すが切り替わり、メニューは開いたままなので、続けていくつも選べる
let audioAppsCache = null; // メニューを開き直すときに、アプリの一覧を何度も問い合わせないため

async function openSourceMenu(index, x, y, refresh = true) {
  const source = settings.sources[index];
  if (!source) return;
  const change = () => {
    saveSettings();
    showSources();
  };
  // 選んだあと、同じ場所でメニューを作り直す(チェックの印を更新する)
  const reopen = () => {
    change();
    openSourceMenu(index, x, y, false);
  };
  const short = (name) => name.replace(/\.exe$/i, "");
  const items = [];

  if (source.kind === "mic") {
    microphones = await invoke("list_microphones");
    items.push({ title: `${source.label}に使う機器` });
    items.push({ label: "既定のマイク", checked: !source.device, action: () => { source.device = null; change(); } });
    for (const mic of microphones) {
      items.push({ label: mic.name, checked: source.device === mic.id, action: () => { source.device = mic.id; change(); } });
    }
  } else {
    if (refresh || !audioAppsCache) audioAppsCache = capabilities.appAudio ? await invoke("list_audio_apps") : [];
    const running = audioAppsCache;
    const chosen = source.kind === "app" ? source.apps : [];
    const toggleApp = (name) => {
      const has = chosen.includes(name);
      source.apps = has ? chosen.filter((app) => app !== name) : [...chosen, name];
      source.kind = "app";
      // 自分で足した音源は、選んだアプリの名前を呼び名にする(名前を変えたあとは変えない)
      if (source.auto) source.label = source.apps[0] ? short(source.apps[0]) : "音源";
      reopen();
    };

    items.push({ title: `${source.label}に使う音(複数選ぶと、まとめて 1 本にします)` });
    if (capabilities.systemAudio) {
      items.push({
        label: "PC の音すべて",
        hint: "個別に録るアプリは除く",
        checked: source.kind === "system",
        action: () => { source.kind = "system"; source.apps = []; reopen(); },
      });
    }
    // 選んでいるアプリは、いま動いていなくても一覧に出す(ここから 1 つずつ外せる)
    for (const name of chosen) {
      const app = running.find((window) => window.name === name);
      items.push({
        label: short(name),
        hint: app ? "外す" : "起動していません・外す",
        checked: true,
        keepOpen: true,
        action: () => toggleApp(name),
      });
    }
    // 動いているアプリのうち、まだ選んでいないもの
    for (const app of running.filter((window) => !chosen.includes(window.name))) {
      items.push({
        label: short(app.name),
        hint: app.title ? app.title.slice(0, 14) : "窓なし",
        checked: false,
        keepOpen: true,
        action: () => toggleApp(app.name),
      });
    }
  }
  items.push({ separator: true });
  items.push({ label: "名前を変える", action: () => renameSource(index) });
  items.push({
    label: "この音源を外す",
    danger: true,
    action: () => { settings.sources.splice(index, 1); change(); },
  });
  openMenu(x, y, items);
}

// 音源の呼び名を、その場で書き換えられるようにする。Enter で決定、Esc でやめる
function renameSource(index) {
  const source = settings.sources[index];
  const label = sourcesBox.querySelectorAll(".source")[index]?.querySelector(".source-name strong");
  if (!source || !label) return;
  const field = document.createElement("input");
  field.type = "text";
  field.className = "rename";
  field.value = source.label;
  field.maxLength = 24;
  field.setAttribute("aria-label", "音源の名前");
  label.replaceWith(field);
  field.focus();
  field.select();
  let done = false;
  const finish = (save) => {
    if (done) return;
    done = true;
    const name = field.value.trim();
    if (save && name) {
      source.label = name;
      source.auto = false; // 自分で付けた名前は、アプリを選び直しても変えない
      saveSettings();
    }
    showSources();
  };
  field.addEventListener("keydown", (event) => {
    if (event.key === "Enter") finish(true);
    if (event.key === "Escape") finish(false);
  });
  field.addEventListener("blur", () => finish(true));
}

$("#add-source").addEventListener("click", (event) => {
  settings.sources.push({ label: "音源", kind: "app", apps: [], device: null, on: true, auto: true });
  saveSettings();
  showSources();
  sourcesBox.scrollTop = sourcesBox.scrollHeight;
  const box = event.currentTarget.getBoundingClientRect();
  openSourceMenu(settings.sources.length - 1, box.left, box.top);
});

// 録画に渡す音源の一覧を作る。アプリの名前を、いま動いているプロセスの番号に直す。
// 戻り値は { audio: Rust に渡す一覧, skipped: 使えなかった音源の名前 }
async function buildAudio() {
  const audio = [];
  const skipped = [];
  if (!settings.captureAudio) return { audio, skipped };
  const apps = capabilities.appAudio ? await invoke("list_audio_apps") : [];
  const usedPids = new Set();

  for (const source of settings.sources) {
    if (!source.on) continue;
    if (source.kind === "system") {
      if (capabilities.systemAudio) audio.push({ label: source.label, kind: "system" });
      else skipped.push(source.label);
    } else if (source.kind === "mic") {
      audio.push({ label: source.label, kind: "mic", device: source.device });
    } else {
      // 同じプロセスを 2 つの音源で録ることはできないので、先に使われたものは除く
      const pids = [...new Set(apps.filter((app) => source.apps.includes(app.name)).flatMap((app) => app.pids))].filter((pid) => !usedPids.has(pid));
      for (const pid of pids) usedPids.add(pid);
      if (pids.length) audio.push({ label: source.label, kind: "app", pids });
      else if (source.apps.length) skipped.push(source.label);
    }
  }
  return { audio, skipped };
}

// ============================================================ 録画とクリップ

function showElapsed() {
  const seconds = Math.floor((Date.now() - startedAt) / 1000);
  const part = (value) => String(value).padStart(2, "0");
  timer.textContent = `${part(Math.floor(seconds / 3600))}:${part(Math.floor(seconds / 60) % 60)}:${part(seconds % 60)}`;
}

// 1 秒おきに経過時間を更新し、Rust 側でエラーが起きていないか確かめる
async function everySecond() {
  showElapsed();
  // 1 分ごとに空き容量を確かめ直す
  if (Math.floor((Date.now() - startedAt) / 1000) % 60 === 59) refreshDiskSpace();
  if (busy) return;
  try {
    await invoke("check_recording");
  } catch (error) {
    // 配信が切れた等。Rust 側はすでに停止している
    setRecording(false);
    showStatus(String(error), true);
  }
}

function setRecording(value, label = settings.format.audioOnly ? "録音する" : "録画する") {
  recording = value;
  if (!value) replayActive = false;
  if (value) diskWarned = false;
  toggle.textContent = label;
  toggle.classList.toggle("recording", value);
  clipButton.disabled = !replayActive;
  // 動いている間は設定を変えられないようにする(ワイプの位置と大きさだけは変えられる)
  for (const element of document.querySelectorAll(".toolbar button, .toolbar select, .toolbar input, #output-card input, #output-card select")) {
    element.disabled = value;
  }
  if (value) closePopovers();
  showSources();
  showOutputs();
  showFrame();
  clearInterval(tick);
  if (value) {
    startedAt = Date.now();
    showElapsed();
    tick = setInterval(everySecond, 1000);
  }
  refreshDiskSpace();
}

// 録画する範囲を、Rust に渡す形にする
function currentTarget() {
  const monitor = currentMonitor()?.handle ?? null;
  if (!capabilities.partialCapture || settings.target === "screen") return { kind: "screen", monitor };
  if (settings.target === "window") {
    if (!windowSelect.value) throw "録画するウィンドウを選んでください";
    return { kind: "window", hwnd: Number(windowSelect.value) };
  }
  return { kind: "region", ...settings.region, monitor };
}

// replayOnly が true のときは、保存も配信もせず、リプレイ待機だけを始める
// (設定の「開いたらリプレイ待機を始める」で使う)
async function start(replayOnly = false) {
  const features = settings.features;
  const audioOnly = settings.format.audioOnly;
  if (audioOnly && replayOnly) throw "音声だけを録る設定のときは、リプレイ待機は使えません";
  // 音声だけのときは、必ずファイルに保存する(リプレイと配信は使わない)
  const save = audioOnly || (!replayOnly && settings.saveFile);
  const useReplay = !audioOnly && features.replay && (replayOnly || settings.replay);
  const rtmpUrl = replayOnly || audioOnly ? null : currentRtmpUrl();
  if (!save && !rtmpUrl && !useReplay) {
    throw "「ファイルに保存」「リプレイ」「配信する」のどれかをオンにしてください";
  }
  const { audio, skipped } = await buildAudio();
  if (audioOnly && !audio.length) {
    throw "録る音がありません。「音をキャプチャする」と、撮る音のどれかをオンにしてください";
  }

  // Rust 側の RecordSettings と同じ形
  const started = await invoke("start_recording", {
    settings: {
      audio,
      separateTracks: features.separateTracks,
      camera: features.camera ? settings.camera : "off",
      layout: settings.pip,
      target: currentTarget(),
      fps: settings.clip.fps,
      quality: settings.clip.quality,
      maxHeight: settings.clip.maxHeight || null,
      showCursor: settings.showCursor,
      saveFile: save,
      rtmpUrl,
      replaySeconds: useReplay ? settings.clip.seconds : null,
      codec: currentCodec(),
      container: settings.format.container,
      audioOnly: audioOnly ? settings.format.audioFormat : null,
    },
  });
  replayActive = useReplay;
  setRecording(true, save ? "止めて保存" : "止める");

  const parts = [];
  if (rtmpUrl) parts.push("配信中");
  if (started.path) parts.push(`${audioOnly ? "録音中" : "録画中"}: ${started.path}`);
  if (useReplay) parts.push("リプレイ待機中");
  if (!audioOnly) parts.push(`${started.width} × ${started.height}`);
  // 音源ごとのトラックがあるときは、何番目が何の音かを表示する
  if (!audioOnly && started.tracks.length > 1) parts.push("音声トラック: " + started.tracks.map((name, i) => `${i + 1} ${name}`).join("、"));
  // 音声だけのときは、音源ごとのファイルも別に保存している
  if (started.separateFiles?.length) parts.push(`音源ごとのファイルも ${started.separateFiles.length} 個保存します`);
  if (skipped.length) parts.push(`起動していないため録れない音源: ${skipped.join("、")}`);
  showStatus(parts.join(" / "));
  notify(rtmpUrl ? "配信を開始しました" : audioOnly ? "録音を開始しました" : save ? "録画を開始しました" : "リプレイ待機を開始しました", "start");
}

// 画面の隅に数秒だけ通知を出す(ゲーム中など、このアプリの画面を見ていないとき用)。
// 通知は録画には映らない。kind で丸の色が変わる: "start" / "save" / "clip" / "error"
// 位置・時間・モニターは設定画面で決めたものを使う。force が true なら、通知がオフでも出す(試しに出すとき)
function notify(text, kind, force = false) {
  if (!settings.features.overlay && !force) return;
  const overlay = settings.overlay;
  // 「録画しているモニター」なら、録画画面で選んだモニターに出す(ウィンドウ録画のときはメイン)
  const monitor = overlay.monitor === "recorded" && settings.target !== "window" ? currentMonitor()?.name ?? null : null;
  invoke("show_overlay", { text, kind, corner: overlay.corner, seconds: overlay.seconds, monitor }).catch(() => {});
}

async function stop() {
  showStatus("終了しています…");
  const path = await invoke("stop_recording");
  const audioOnly = settings.format.audioOnly;
  setRecording(false);
  showStatus(path ? `保存しました: ${path}` : "終了しました");
  notify(path ? (audioOnly ? "録音を保存しました" : "録画を保存しました") : "終了しました", "save");
  loadGallery();
}

// 開始・停止の処理を、二重に走らないようにして実行する
async function runAction(action) {
  if (busy) return;
  toggle.disabled = true;
  busy = true;
  try {
    await action();
  } catch (error) {
    if (!recording) setRecording(false);
    showStatus(String(error), true);
    notify(String(error), "error");
  } finally {
    busy = false;
    toggle.disabled = false;
  }
}

toggle.addEventListener("click", () => runAction(() => (recording ? stop() : start())));

// 「クリップ」ボタン
clipButton.addEventListener("click", async () => {
  clipButton.disabled = true;
  try {
    const path = await invoke("save_replay");
    showStatus(`クリップを保存しました: ${path}`);
    notify("クリップを保存しました", "clip");
    loadGallery();
  } catch (error) {
    showStatus(String(error), true);
  } finally {
    clipButton.disabled = !replayActive;
  }
});

// クリップ保存キーや通知領域のメニューで保存したときは、Rust 側から結果が届く
listen("replay-result", (event) => {
  const { path, error } = event.payload;
  if (path) {
    showStatus(`クリップを保存しました: ${path}`);
    notify("クリップを保存しました", "clip");
    loadGallery();
  } else {
    showStatus(error, true);
    notify(error, "error");
  }
});

// 録画を始める・止めるキーが押されたとき
listen("hotkey", (event) => {
  if (event.payload === "start" && !recording) runAction(() => start());
  if (event.payload === "stop" && recording) runAction(() => stop());
});

// ============================================================== プレビュー

// プレビューの画像が届くたびに差し替える
let lastFrameAt = 0; // 最後にプレビューの画像が届いた時刻
let windowHidden = false; // × で閉じて通知領域にしまわれている間は true
listen("preview-frame", (event) => {
  lastFrameAt = Date.now();
  previewImage.src = `data:image/jpeg;base64,${event.payload}`;
  stageNote.hidden = true;
});

function previewWanted() {
  return !windowHidden && currentTab === "record" && settings.features.preview && capabilities.preview;
}

// 録画画面を見ていて、プレビューがオンのときだけ動かす
async function showPreview() {
  const wanted = previewWanted();
  try {
    if (wanted) lastFrameAt = Date.now();
    if (wanted) await invoke("start_preview", { monitor: currentMonitor()?.handle ?? null });
    else await invoke("stop_preview");
    if (!wanted) {
      previewImage.removeAttribute("src");
      stageNote.hidden = false;
      stageNote.textContent = settings.features.preview ? "この環境ではプレビューを出せません" : "プレビューはオフです(設定でオンにできます)";
    }
  } catch (error) {
    stageNote.hidden = false;
    stageNote.textContent = String(error);
  }
}

// ウィンドウをしまったら止め、出したら動かし直す
listen("window-hidden", () => {
  windowHidden = true;
  showPreview();
});
listen("window-shown", () => {
  windowHidden = false;
  showPreview();
});

// 画像が 4 秒届かなければ、プレビューを作り直す(画面のロックや解像度の変更で止まることがある)
setInterval(async () => {
  if (!previewWanted() || Date.now() - lastFrameAt < 4000) return;
  lastFrameAt = Date.now();
  try {
    await invoke("stop_preview");
    await invoke("start_preview", { monitor: currentMonitor()?.handle ?? null });
  } catch (error) {
    stageNote.hidden = false;
    stageNote.textContent = String(error);
  }
}, 2000);

// ========================================================= 録画された一覧

const KIND_LABELS = { clip: "クリップ", export: "書き出し", recording: "録画", audio: "音声" };

// 「今日 0:12」「昨日 23:59」「11/27 19:02」のような表示にする
function formatWhen(milliseconds) {
  const date = new Date(milliseconds);
  const days = Math.floor((new Date().setHours(0, 0, 0, 0) - new Date(milliseconds).setHours(0, 0, 0, 0)) / 86_400_000);
  const time = `${date.getHours()}:${String(date.getMinutes()).padStart(2, "0")}`;
  if (days === 0) return `今日 ${time}`;
  if (days === 1) return `昨日 ${time}`;
  return `${date.getMonth() + 1}/${date.getDate()} ${time}`;
}

let recordings = []; // 動画と音声の一覧(編集画面では動画だけを使う)
const player = new Audio(); // 一覧の音声を、その場で鳴らすためのもの
let playingCard = null; // いま鳴らしている音声のカード

// 音声のカードを押したら再生、もう一度押したら止める
function toggleAudio(card, path) {
  const same = playingCard === card;
  player.pause();
  playingCard?.querySelector(".thumb").classList.remove("playing");
  playingCard = null;
  if (same) return;
  player.src = convertFileSrc(path);
  player.play().catch((error) => showStatus(`再生できません: ${error}`, true));
  card.querySelector(".thumb").classList.add("playing");
  playingCard = card;
}
player.addEventListener("ended", () => {
  playingCard?.querySelector(".thumb").classList.remove("playing");
  playingCard = null;
});

// 音声のサムネイル: 波の形の棒を並べる(高さは飾り)
function audioThumb(file) {
  const thumb = document.createElement("span");
  thumb.className = "thumb audio";
  const bars = document.createElement("span");
  bars.className = "bars";
  for (const height of [40, 70, 55, 90, 65, 35, 80, 50, 75, 45, 60, 30]) {
    const bar = document.createElement("span");
    bar.style.height = `${height}%`;
    bar.style.animationDelay = `${(height % 7) * -0.13}s`;
    bars.append(bar);
  }
  const kind = document.createElement("span");
  kind.className = "badge kind";
  kind.textContent = `音声 ${file.path.split(".").pop().toUpperCase()}`;
  const length = document.createElement("span");
  length.className = "badge length";
  length.hidden = true;
  // 長さだけを読む
  const probe = new Audio();
  probe.preload = "metadata";
  probe.addEventListener("loadedmetadata", () => {
    if (Number.isFinite(probe.duration)) {
      length.textContent = formatClock(probe.duration);
      length.hidden = false;
    }
  });
  probe.src = convertFileSrc(file.path);
  thumb.append(bars, kind, length);
  return thumb;
}

async function loadGallery() {
  recordings = await invoke("list_recordings");
  refreshDiskSpace();
  gallery.replaceChildren();
  if (recordings.length === 0) {
    const empty = document.createElement("p");
    empty.className = "note";
    empty.textContent = "まだ録画がありません。「録画する」を押すと、ここに並びます。";
    gallery.append(empty);
  }
  // 新しいものから 12 個まで(サムネイルの読み込みが重くならないように)
  for (const file of recordings.slice(0, 12)) {
    const card = document.createElement("button");
    card.type = "button";
    card.className = "video-card";
    card.dataset.path = file.path;

    if (file.kind === "audio") {
      card.append(audioThumb(file), cardMeta(file));
      card.setAttribute("aria-label", `${formatWhen(file.modified)} の音声を再生`);
      card.addEventListener("click", () => toggleAudio(card, file.path));
      if (player.src === convertFileSrc(file.path) && !player.paused) {
        card.querySelector(".thumb").classList.add("playing");
        playingCard = card;
      }
      gallery.append(card);
      continue;
    }

    const thumb = document.createElement("span");
    thumb.className = "thumb";
    // 動画の最初のコマをサムネイルとして見せる。#t=0.1 は「0.1 秒の位置」という指定
    const video = document.createElement("video");
    video.muted = true;
    video.preload = "metadata";
    video.src = `${convertFileSrc(file.path)}#t=0.1`;
    const kind = document.createElement("span");
    kind.className = "badge kind";
    kind.textContent = KIND_LABELS[file.kind];
    const length = document.createElement("span");
    length.className = "badge length";
    length.hidden = true;
    video.addEventListener("loadedmetadata", () => {
      length.textContent = formatClock(video.duration);
      length.hidden = false;
    });
    // この PC で映像を出せない形式(H.265 など)は、GPU で最初のコマの画像を作って代わりに出す。
    // 読み込みに失敗するか、長さは分かっても映像の幅が 0 のときがそれにあたる
    let replaced = false;
    const cannotShow = async () => {
      if (replaced) return;
      replaced = true;
      try {
        const image = document.createElement("img");
        image.alt = "";
        image.src = convertFileSrc(await invoke("video_thumbnail", { path: file.path }));
        video.replaceWith(image);
      } catch {
        const note = document.createElement("span");
        note.className = "thumb-note";
        note.textContent = "この PC ではサムネイルを出せない形式です";
        thumb.append(note);
      }
    };
    video.addEventListener("error", cannotShow);
    video.addEventListener("loadedmetadata", () => {
      if (!video.videoWidth) cannotShow();
    });
    thumb.append(video, kind, length);

    card.append(thumb, cardMeta(file));
    card.addEventListener("click", () => openInEditor(file.path)); // edit.js の関数
    gallery.append(card);
  }
  if (typeof showEditFiles === "function") showEditFiles(); // 編集画面の選択肢も更新する
}

// カードの下の「いつ」と「大きさ」
function cardMeta(file) {
  const meta = document.createElement("span");
  meta.className = "video-meta";
  const name = document.createElement("strong");
  name.textContent = formatWhen(file.modified);
  const size = document.createElement("span");
  size.textContent = formatBytes(file.bytes);
  meta.append(name, size);
  return meta;
}

// =================================================================== 起動時

async function initRecord() {
  capabilities = await invoke("capabilities");
  await loadMonitors();
  // 範囲やウィンドウの指定ができない OS では、切り替えを出さない
  if (!capabilities.partialCapture) {
    settings.target = "screen";
    targetGroup.hidden = true;
  }
  microphones = await invoke("list_microphones");
  applyFeatures();
  showTarget();
  showSources();
  showOutputs();
  setRecording(false);
  await loadCameras();
  await loadGallery();
  await showPreview();
}

// ウィンドウの大きさが変わったら、ワイプの形を計算し直す
window.addEventListener("resize", showFrame);
tabListeners.push(() => showPreview());
tabListeners.push((name) => {
  if (name === "record") {
    showFrame();
    loadGallery();
  }
});
