// 編集画面: 使う範囲を決め、音ごとに音量と消音を調整し、容量を指定して書き出す・Discord に送る。
// (invoke、settings、recordings などは state.js と record.js で用意したものを使う)

const editFile = $("#edit-file");
const preview = $("#preview");
const film = $("#film");
const filmFrames = $("#film-frames");
const tracksBox = $("#tracks");
const editStatus = $("#edit-status");
const editProgress = $("#edit-progress");
const sizeGroup = $("#size-limit");
const sizeCustom = $("#size-custom");
const exportSend = $("#export-send");
const exportSave = $("#export-save");

// いま編集している動画の状態
const edit = {
  path: null,
  duration: 0, // 全体の長さ(秒)
  start: 0, // 使う範囲の始まり(秒)
  end: 0, // 使う範囲の終わり(秒)
  tracks: [], // 音源: { name, volume(0〜150), muted, peaks, canvas }
};
let exporting = false;

function showEditStatus(text, isError = false) {
  editStatus.textContent = text;
  editStatus.classList.toggle("error", isError);
}

// ============================================================ 動画を開く

// 編集できるのは動画だけ(音声だけのファイルは除く)
function videoFiles() {
  return recordings.filter((file) => file.kind !== "audio");
}

// 選択肢を、動画の一覧(record.js が読み込んだもの)で作り直す
function showEditFiles() {
  editFile.replaceChildren();
  for (const file of videoFiles()) {
    editFile.append(new Option(`${formatWhen(file.modified)} の${KIND_LABELS[file.kind]}(${formatBytes(file.bytes)})`, file.path));
  }
  if (videoFiles().some((file) => file.path === edit.path)) editFile.value = edit.path;
}

// 録画された一覧から選んだときに呼ばれる
function openInEditor(path) {
  showTab("edit");
  openVideo(path);
}

async function openVideo(path) {
  setupAudio();
  closePreviewAudio();
  edit.path = path;
  edit.proxy = null; // H.265 などのときに作る、プレビュー用の映像
  editFile.value = path;
  edit.tracks = [];
  tracksBox.replaceChildren();
  preview.src = convertFileSrc(path);
  showEditStatus("読み込み中…");
}
editFile.addEventListener("change", () => openVideo(editFile.value));

// 編集タブを開いたとき、まだ何も開いていなければ、いちばん新しい動画を開く
tabListeners.push((name) => {
  if (name !== "edit") {
    preview.pause();
  } else if (!edit.path && videoFiles().length) {
    openVideo(videoFiles()[0].path);
  } else if (!videoFiles().length) {
    showEditStatus("まだ録画がありません。録画画面で録画すると、ここで編集できます。");
  }
});

// 動画の長さが分かったら、範囲を「最初から最後まで」にして、ゲージと波形を作る
// この PC で映像を表示できない動画(H.265 など)のために、GPU でプレビュー用の H.264 の映像を作って差し替える。
// 書き出しには元の動画を使うので、画質は変わらない。差し替えたら true
async function useProxy() {
  const path = edit.path;
  edit.proxy = "making";
  showEditStatus("この動画(H.265)を表示できるように、プレビュー用の映像を作っています…");
  try {
    const proxy = await invoke("preview_video", { path });
    if (path !== edit.path) return true;
    edit.proxy = proxy;
    preview.src = convertFileSrc(proxy); // 読み込めたら、もう一度 loadedmetadata が呼ばれる
    return true;
  } catch (error) {
    if (path === edit.path) showEditStatus(`プレビュー用の映像を作れませんでした: ${error}`, true);
    return false;
  }
}

preview.addEventListener("loadedmetadata", async () => {
  // 長さは読めても映像を表示できない(H.265 など)ときは、プレビュー用の映像に差し替える
  if (!preview.videoWidth && !edit.proxy && (await useProxy())) return;
  edit.duration = preview.duration;
  edit.start = 0;
  edit.end = preview.duration;
  showRange();
  showRuler();
  drawFilm(edit.path, edit.proxy);
  // H.265 の動画は、長さは読めても映像を表示できないことがある(書き出しはできる)
  showEditStatus(
    preview.videoWidth
      ? "範囲と音を調整して、書き出してください。"
      : "この PC では、この動画(H.265)の映像を表示できません。範囲と音の調整、書き出しはできます。Microsoft Store の「HEVC ビデオ拡張機能」を入れると表示できることがあります。",
  );

  // 音源の名前と波形を調べる(少し時間がかかるので、あとから表示する)
  const path = edit.path;
  try {
    const info = await invoke("audio_info", { path, buckets: 400 });
    if (path !== edit.path) return; // 待っている間に別の動画を開いていたら捨てる
    edit.tracks = info.names.map((name, index) => ({ name, volume: 100, muted: false, peaks: info.peaks[index] }));
    showTracks();
    loadPreviewAudio(path);
  } catch (error) {
    showEditStatus(String(error), true);
  }
});
preview.addEventListener("error", () => {
  // 読み込めなかったら、まずプレビュー用の映像を作って試す
  if (preview.getAttribute("src") && !edit.proxy) {
    useProxy();
    return;
  }
  if (preview.getAttribute("src")) {
    showEditStatus("この動画はこの PC では再生できません。H.265 で録画した動画は、Microsoft Store の「HEVC ビデオ拡張機能」を入れると再生できることがあります", true);
  }
});

// ============================================================ プレビューの音
//
// 動画そのものの音は「全部を混ぜた音」なので、消音や音量を変えても聞こえ方が変わらない。
// そこで音源ごとの音を別々の音声ファイルに取り出してもらい、動画に合わせて同時に鳴らす。
// 動画そのものの音は、動画の音量ボタンをどう操作しても鳴らないようにしておき、
// 動画の音量ボタンとスライダーは「全体の音量」として音源ごとの音に効かせる。

let audioContext = null; // 音をつなぎ替えたり音量を変えたりする、ブラウザの音の仕組み
let masterGain = null; // 全体の音量(動画の音量ボタンとスライダーに合わせる)
let videoGain = null; // 動画そのものの音(全部を混ぜた音)の音量。音源ごとの音を鳴らす間は 0

// 音の通り道を作る(最初の 1 回だけ)
function setupAudio() {
  if (audioContext) return;
  audioContext = new AudioContext();
  masterGain = audioContext.createGain();
  masterGain.connect(audioContext.destination);
  videoGain = audioContext.createGain();
  audioContext.createMediaElementSource(preview).connect(videoGain).connect(audioContext.destination);
}

// 動画の音量ボタンとスライダーを、音源ごとの音にも効かせる
function applyMasterVolume() {
  if (masterGain) masterGain.gain.value = preview.muted ? 0 : preview.volume;
}
preview.addEventListener("volumechange", applyMasterVolume);
// 音の仕組みは、人が操作するまで止まっていることがあるので、再生のたびに動かす
preview.addEventListener("play", () => audioContext?.resume());

// 音源 1 つの消音と音量を、プレビューの音に反映する
function applyTrackVolume(track) {
  if (track.gain) track.gain.gain.value = track.muted ? 0 : track.volume / 100;
}

// 音源ごとの音を止めて、動画そのものの音に戻す
function closePreviewAudio() {
  for (const track of edit.tracks) {
    if (!track.audio) continue;
    track.audio.pause();
    track.audio.removeAttribute("src");
    track.audio = null;
    track.gain = null;
  }
  if (videoGain) videoGain.gain.value = 1;
}

async function loadPreviewAudio(path) {
  try {
    const files = await invoke("preview_tracks", { path });
    if (path !== edit.path || files.length === 0 || files.length !== edit.tracks.length) return;
    setupAudio();
    edit.tracks.forEach((track, index) => {
      const audio = new Audio();
      audio.crossOrigin = "anonymous";
      audio.preload = "auto";
      audio.src = convertFileSrc(files[index]);
      // 音 → この音源の音量(gain) → 全体の音量 → スピーカー、の順につなぐ
      const gain = audioContext.createGain();
      audioContext.createMediaElementSource(audio).connect(gain).connect(masterGain);
      track.audio = audio;
      track.gain = gain;
      applyTrackVolume(track);
    });
    videoGain.gain.value = 0;
    applyMasterVolume();
    syncPreviewAudio(true);
  } catch (error) {
    // 取り出せなかったときは、録画時の音(全部を混ぜた音)のまま再生する
    console.warn(error);
  }
}

// 音源ごとの音を、動画の再生位置と再生・停止に合わせる
function syncPreviewAudio(force) {
  const playing = !preview.paused && !preview.ended;
  for (const track of edit.tracks) {
    const audio = track.audio;
    if (!audio) continue;
    // 0.2 秒以上ずれたら合わせ直す
    if (force || Math.abs(audio.currentTime - preview.currentTime) > 0.2) audio.currentTime = preview.currentTime;
    if (!playing) audio.pause();
    else if (audio.paused) {
      audioContext.resume();
      audio.play().catch(() => {});
    }
  }
}
preview.addEventListener("play", () => syncPreviewAudio(true));
preview.addEventListener("pause", () => syncPreviewAudio(false));
preview.addEventListener("ended", () => syncPreviewAudio(false));
preview.addEventListener("seeked", () => syncPreviewAudio(true));
preview.addEventListener("timeupdate", () => syncPreviewAudio(false));

// ================================================== 映像のゲージと、使う範囲

// 映像のゲージ: 動画を 12 か所で止めて、その絵を小さく並べる
// source を渡すと、その動画からコマを写し取る(H.265 のときのプレビュー用の映像)
async function drawFilm(path, source = null) {
  filmFrames.replaceChildren();
  const canvases = Array.from({ length: 12 }, () => {
    const canvas = document.createElement("canvas");
    canvas.width = 160;
    canvas.height = 90;
    filmFrames.append(canvas);
    return canvas;
  });
  // 画面には出さない動画を 1 つ用意して、順番に位置を動かしながら絵を写し取る
  const reader = document.createElement("video");
  reader.muted = true;
  reader.preload = "auto";
  reader.src = convertFileSrc(source && source !== "making" ? source : path);
  await new Promise((resolve) => reader.addEventListener("loadeddata", resolve, { once: true }));
  for (const [index, canvas] of canvases.entries()) {
    if (path !== edit.path) return;
    reader.currentTime = ((index + 0.5) / canvases.length) * reader.duration;
    await new Promise((resolve) => reader.addEventListener("seeked", resolve, { once: true }));
    canvas.getContext("2d").drawImage(reader, 0, 0, canvas.width, canvas.height);
  }
}

// 秒を、ゲージの中の位置(%)に直す
function percent(seconds) {
  return edit.duration ? `${(Math.min(Math.max(seconds / edit.duration, 0), 1) * 100).toFixed(3)}%` : "0%";
}

// 範囲の枠、つまみ、暗くする部分、再生位置の線を置き直す
function showRange() {
  $("#film-range").style.left = percent(edit.start);
  $("#film-range").style.width = percent(edit.end - edit.start);
  $("#handle-start").style.left = percent(edit.start);
  $("#handle-end").style.left = percent(edit.end);
  $("#dim-left").style.left = "0";
  $("#dim-left").style.width = percent(edit.start);
  $("#dim-right").style.left = percent(edit.end);
  $("#dim-right").style.right = "0";
  $("#playhead").style.left = percent(preview.currentTime);
  const length = edit.end - edit.start;
  $("#range-text").textContent =
    `${edit.start.toFixed(1)} 秒 から ${edit.end.toFixed(1)} 秒 まで(${length.toFixed(1)} 秒)`;
  showSizeNote();
  for (const track of edit.tracks) drawWave(track);
}
preview.addEventListener("timeupdate", () => ($("#playhead").style.left = percent(preview.currentTime)));
preview.addEventListener("seeked", () => ($("#playhead").style.left = percent(preview.currentTime)));

// 下の目盛り(0:00 から最後まで 4 か所)
function showRuler() {
  $("#ruler").replaceChildren(
    ...[0, 1, 2, 3].map((step) => {
      const mark = document.createElement("span");
      mark.textContent = formatClock((edit.duration * step) / 3);
      return mark;
    }),
  );
}

// ---- ゲージの上でのドラッグ: つまみで範囲を変える、それ以外の場所で再生位置を動かす

let filmDrag = null;

function filmSeconds(event) {
  const box = film.getBoundingClientRect();
  return Math.min(Math.max((event.clientX - box.left) / box.width, 0), 1) * edit.duration;
}

function moveFilm(event) {
  const seconds = Math.round(filmSeconds(event) * 10) / 10; // 0.1 秒単位
  if (filmDrag === "start") edit.start = Math.min(seconds, edit.end - 0.5);
  else if (filmDrag === "end") edit.end = Math.max(seconds, edit.start + 0.5);
  // つまみを動かしている間は、その位置の絵をプレビューに出す
  preview.currentTime = filmDrag === "start" ? edit.start : filmDrag === "end" ? edit.end : seconds;
  showRange();
}

film.addEventListener("pointerdown", (event) => {
  if (!edit.duration || exporting) return;
  const handle = event.target.closest(".range-handle");
  filmDrag = handle ? (handle.id === "handle-start" ? "start" : "end") : "seek";
  film.setPointerCapture(event.pointerId);
  moveFilm(event);
});
film.addEventListener("pointermove", (event) => {
  if (filmDrag) moveFilm(event);
});
film.addEventListener("pointerup", () => (filmDrag = null));

// つまみはキーボードでも動かせる(← → で 0.1 秒ずつ)
for (const [id, key] of [["#handle-start", "start"], ["#handle-end", "end"]]) {
  $(id).addEventListener("keydown", (event) => {
    const step = event.key === "ArrowLeft" ? -0.1 : event.key === "ArrowRight" ? 0.1 : 0;
    if (!step) return;
    event.preventDefault();
    if (key === "start") edit.start = Math.min(Math.max(edit.start + step, 0), edit.end - 0.5);
    else edit.end = Math.max(Math.min(edit.end + step, edit.duration), edit.start + 0.5);
    showRange();
  });
}

// ======================================================== 音ごとの調整と波形

// 音源の行を作り直す。3 つ分の高さで、増えた分は下にスクロールすると出てくる
function showTracks() {
  tracksBox.replaceChildren();
  for (const track of edit.tracks) {
    const row = document.createElement("div");
    row.className = "lane";

    const head = document.createElement("div");
    head.className = "lane-head track-controls";
    const mute = document.createElement("button");
    mute.type = "button";
    mute.className = "sound-button";
    mute.textContent = track.name;
    const detail = document.createElement("div");
    detail.className = "track-detail";
    const title = document.createElement("div");
    title.className = "track-title";
    const name = document.createElement("strong");
    name.textContent = track.name;
    const value = document.createElement("span");
    title.append(name, value);
    const slider = document.createElement("input");
    slider.type = "range";
    slider.min = "0";
    slider.max = "150";
    slider.setAttribute("aria-label", `${track.name}の音量`);
    detail.append(title, slider);
    head.append(mute, detail);

    const body = document.createElement("div");
    body.className = "lane-body wave";
    track.canvas = document.createElement("canvas");
    body.append(track.canvas);
    row.append(head, body);
    tracksBox.append(row);

    // 表示を、音源の状態に合わせる
    const show = () => {
      mute.setAttribute("aria-pressed", String(!track.muted));
      mute.setAttribute("aria-label", `${track.name}を鳴らす`);
      value.textContent = track.muted ? "消音" : `${track.volume} %`;
      applyTrackVolume(track);
      slider.value = String(track.volume);
      drawWave(track);
    };
    mute.addEventListener("click", () => {
      track.muted = !track.muted;
      show();
    });
    slider.addEventListener("input", () => {
      track.volume = Number(slider.value);
      show();
    });
    show();
  }
  const count = edit.tracks.length;
  $("#tracks-note").textContent =
    count === 0
      ? "この動画には音がありません。"
      : count > 3
        ? `音源は ${count} つ。下にスクロールすると残りも出てきます。ここでの消音と音量は、プレビューの音にも書き出した動画にも反映されます。`
        : "ここでの消音と音量は、プレビューの音にも書き出した動画にも反映されます。";
}

// 波形を描く: 細い線をたくさん並べる。使う範囲の中は音源の色、外と消音は灰色
function drawWave(track) {
  const canvas = track.canvas;
  if (!canvas) return;
  const box = canvas.getBoundingClientRect();
  if (!box.width) return;
  // 画面の細かさ(devicePixelRatio)に合わせて、ぼやけないようにする
  const ratio = window.devicePixelRatio || 1;
  canvas.width = Math.round(box.width * ratio);
  canvas.height = Math.round(box.height * ratio);
  const context = canvas.getContext("2d");
  context.clearRect(0, 0, canvas.width, canvas.height);

  const bars = Math.max(40, Math.floor(box.width / 3)); // 線 1 本あたり約 3 ピクセル
  const barWidth = canvas.width / bars;
  const scale = track.volume / 100;
  // 色は style.css で決める: --hue はこの音源の色、--wave-idle は範囲の外と消音のときの色
  const style = getComputedStyle(canvas);
  const activeColor = style.getPropertyValue("--hue").trim() || "#2b57e0";
  const idleColor = style.getPropertyValue("--wave-idle").trim() || "#4b5564";
  for (let index = 0; index < bars; index++) {
    // この線が受け持つ区間の中で、いちばん大きい音を高さにする
    const from = Math.floor((index / bars) * track.peaks.length);
    const to = Math.max(from + 1, Math.floor(((index + 1) / bars) * track.peaks.length));
    let peak = 0;
    for (let i = from; i < to; i++) peak = Math.max(peak, track.peaks[i] ?? 0);
    const height = Math.max(2 * ratio, Math.min(peak * scale, 1) * canvas.height * 0.92);
    const seconds = ((index + 0.5) / bars) * edit.duration;
    const inside = seconds >= edit.start && seconds <= edit.end;
    context.fillStyle = !track.muted && inside ? activeColor : idleColor;
    context.fillRect(index * barWidth, (canvas.height - height) / 2, Math.max(1, barWidth - ratio), height);
  }
}
window.addEventListener("resize", () => edit.tracks.forEach(drawWave));

// ============================================================ 容量の上限

// いまの上限(バイト)。上限なし、または機能がオフなら null
function targetBytes() {
  if (!settings.features.sizeLimit || !settings.sizeLimit) return null;
  return settings.sizeLimit * 1_000_000;
}

function showSizeLimit() {
  showSegment(sizeGroup, settings.sizeLimit);
  sizeCustom.value = settings.sizeLimit ? String(settings.sizeLimit) : "";
  showSizeNote();
}

// 上限と範囲の長さから、どのくらいの画質になるかを伝える。Rust 側の計算と同じ式
function showSizeNote() {
  const note = $("#size-note");
  const seconds = edit.end - edit.start;
  const target = targetBytes();
  if (!target) {
    note.textContent = "上限なし。元の画質のまま書き出します。";
  } else if (!seconds) {
    note.textContent = `${settings.sizeLimit} MB 以下に収めます。`;
  } else {
    const kbps = ((target * 8) / 1000 / seconds) * 0.92 - 160;
    if (kbps < 150) {
      note.textContent = `${seconds.toFixed(1)} 秒は ${settings.sizeLimit} MB に収まりません。範囲を短くするか、上限を大きくしてください。`;
    } else {
      const height = kbps >= 4500 ? 1080 : kbps >= 2000 ? 720 : kbps >= 900 ? 480 : 360;
      note.textContent = `${seconds.toFixed(1)} 秒を ${settings.sizeLimit} MB 以下に収めます。画質は最大 ${height}p になります。`;
    }
  }
}

bindSegments(sizeGroup, (value) => {
  settings.sizeLimit = Number(value);
  saveSettings();
  showSizeLimit();
});
sizeCustom.addEventListener("change", () => {
  settings.sizeLimit = Math.max(0, Math.round(Number(sizeCustom.value) || 0));
  saveSettings();
  showSizeLimit();
});

// ======================================================== 書き出しと送信

// Rust 側から届く進み具合(0〜1)をバーに反映する
listen("export-progress", (event) => {
  editProgress.value = event.payload;
});

function setExporting(value) {
  exporting = value;
  editProgress.hidden = !value;
  editProgress.value = 0;
  editFile.disabled = value;
  exportSend.disabled = value;
  // 「保存するだけ」のボタンは、書き出し中は「中止」になる
  exportSave.textContent = value ? "中止" : "ファイルに保存するだけ";
}

// 書き出す。send が true なら、そのあと Discord に送る
async function exportVideo(send) {
  if (!edit.path) {
    showEditStatus("動画を選んでください", true);
    return;
  }
  if (send && !settings.webhook.trim()) {
    showEditStatus("先に、設定画面で Discord のウェブフック URL を入れてください", true);
    return;
  }
  preview.pause();
  setExporting(true);
  showEditStatus("書き出しています…");
  try {
    const result = await invoke("export_video", {
      path: edit.path,
      startMs: Math.round(edit.start * 1000),
      endMs: Math.round(edit.end * 1000),
      // 音量は 100 % を 1.0 として渡す
      tracks: edit.tracks.map((track) => ({ volume: track.volume / 100, muted: track.muted })),
      targetBytes: targetBytes(),
    });
    const summary = `${formatBytes(result.bytes)}、${result.width} × ${result.height}`;
    if (send) {
      showEditStatus(`書き出しました(${summary})。Discord に送っています…`);
      await invoke("send_to_discord", {
        webhook: settings.webhook,
        path: result.path,
        message: $("#discord-message").value.trim(),
      });
      showEditStatus(`Discord に送りました(${summary})。ファイル: ${result.path}`);
    } else {
      showEditStatus(`書き出しました(${summary}): ${result.path}`);
    }
    loadGallery();
  } catch (error) {
    showEditStatus(String(error), true);
  } finally {
    setExporting(false);
  }
}

exportSend.addEventListener("click", () => exportVideo(true));
exportSave.addEventListener("click", () => {
  if (exporting) invoke("cancel_export");
  else exportVideo(false);
});

showSizeLimit();
