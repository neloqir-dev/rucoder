// 設定画面: 機能のオン・オフ、ショートカットキー、Discord の送り先、自動起動。
// 最後に、アプリ全体の起動時の処理もここで行う。
// (invoke、settings、start などは state.js と record.js で用意したものを使う)

const settingsStatus = $("#settings-status");
const autostart = $("#autostart");
const webhook = $("#webhook");

function showSettingsStatus(text, isError = false) {
  settingsStatus.textContent = text;
  settingsStatus.classList.toggle("error", isError);
}

// ---- 機能のオン・オフ

// data-setting="名前" の付いたスイッチを、settings.features の同じ名前の項目とつなぐ
for (const element of document.querySelectorAll("[data-setting]")) {
  const key = element.dataset.setting;
  element.checked = settings.features[key];
  element.addEventListener("change", () => {
    settings.features[key] = element.checked;
    saveSettings();
    // オフにした機能を画面から消し、プレビューやワイプの表示も合わせる
    applyFeatures();
    showFrame();
    showChips();
    showSizeLimit();
    showPreview();
  });
}

// ---- 画面の通知の位置・時間・モニター

for (const [selector, key, toValue] of [
  ["#overlay-corner", "corner", String],
  ["#overlay-seconds", "seconds", Number],
  ["#overlay-monitor", "monitor", String],
]) {
  const element = $(selector);
  element.value = String(settings.overlay[key]);
  element.addEventListener("change", () => {
    settings.overlay[key] = toValue(element.value);
    saveSettings();
  });
}
// 「試しに出す」で、いまの設定の通知を出してみる
$("#overlay-test").addEventListener("click", () => notify("通知はここに出ます", "clip", true));

// ---- 圧縮に使うもの(GPU / Windows 標準 / CPU)

const encoderSelect = $("#encoder");

// エンコーダーの部品名を、分かりやすい名前にする
function encoderLabel(name) {
  if (!name) return null;
  if (name.startsWith("nv")) return "NVIDIA の GPU(NVENC)";
  if (name.startsWith("qsv")) return "Intel の GPU(Quick Sync)";
  if (name.startsWith("amf")) return "AMD の GPU(AMF)";
  if (name.startsWith("mf")) return "Windows 標準(Media Foundation)";
  if (name.startsWith("vtenc")) return "macOS 標準(VideoToolbox)";
  if (name.startsWith("openh264")) return "CPU(OpenH264)";
  return `CPU(${name})`;
}

// Rust 側に選んだものを伝え、実際に何が使われるかを表示する
async function applyEncoder() {
  const status = await invoke("set_encoder", { choice: settings.encoder });
  // この PC で使えない方法は選べなくする
  for (const option of encoderSelect.options) {
    if (option.value !== "auto") option.disabled = !status[option.value];
  }
  encoderSelect.value = settings.encoder;
  const note = $("#encoder-note");
  if (!status.h264) {
    note.textContent = "選んだ方法は、この PC では使えません。「自動」にしてください。";
    note.classList.add("error");
  } else {
    note.classList.remove("error");
    note.textContent =
      `いま使うもの: H.264 は ${encoderLabel(status.h264)}、` +
      `H.265 は ${encoderLabel(status.h265) ?? "使えません(H.264 で録画します)"}`;
  }
  // H.265 を使えるかどうかが変わるので、録画画面の形式の表示も更新する
  capabilities.h265 = Boolean(status.h265);
  return status;
}

encoderSelect.addEventListener("change", async () => {
  settings.encoder = encoderSelect.value;
  saveSettings();
  try {
    await applyEncoder();
    showChips();
    showSettingsStatus("圧縮に使うものを変えました。次の録画から使います");
  } catch (error) {
    showSettingsStatus(String(error), true);
  }
});

// ---- Discord の送り先

webhook.value = settings.webhook;
webhook.addEventListener("change", () => {
  settings.webhook = webhook.value.trim();
  saveSettings();
  const ok = !settings.webhook || settings.webhook.startsWith("https://discord.com/api/webhooks/") || settings.webhook.startsWith("https://discordapp.com/api/webhooks/");
  showSettingsStatus(
    ok ? "Discord の送り先を保存しました" : "ウェブフック URL は https://discord.com/api/webhooks/ で始まります。確かめてください",
    !ok,
  );
});

// ---- PC の起動時に自動で開く

// いまの設定を OS に問い合わせて、スイッチに反映する
invoke("get_autostart")
  .then((enabled) => (autostart.checked = enabled))
  .catch((error) => showSettingsStatus(String(error), true));

autostart.addEventListener("change", async () => {
  try {
    await invoke("set_autostart", { enabled: autostart.checked });
  } catch (error) {
    autostart.checked = !autostart.checked; // 失敗したら元に戻す
    showSettingsStatus(String(error), true);
  }
});

// ---- ショートカットキー

const KEY_NAMES = { start: "録画を始める", stop: "止めて保存", clip: "クリップ保存" };

// 設定画面の欄と、上のバーの一覧に、いまのキーを表示する
function showKeys() {
  const hints = $("#key-hints");
  hints.replaceChildren();
  for (const action of ["start", "stop", "clip"]) {
    const key = settings.keys[action];
    document.querySelector(`[data-key="${action}"]`).value = key ? formatKey(key) : "なし";
    if (!key) continue;
    const hint = document.createElement("span");
    const cap = document.createElement("kbd");
    cap.textContent = formatKey(key);
    hint.append(`${KEY_NAMES[action]} `, cap);
    hints.append(hint);
  }
}

// キーを登録して、保存と表示を更新する。失敗したら例外になる
async function applyKey(action, key) {
  await invoke("set_shortcut", { action, shortcut: key });
  settings.keys[action] = key;
  saveSettings();
  showKeys();
}

// 「変更」を押したあと、最初に押されたキーの組み合わせを登録する
for (const button of document.querySelectorAll("[data-key-change]")) {
  button.addEventListener("click", () => {
    const action = button.dataset.keyChange;
    const field = document.querySelector(`[data-key="${action}"]`);
    field.value = "キーを押してください";

    const onKey = async (event) => {
      event.preventDefault();
      // Ctrl や Shift だけでは決めず、次のキーを待つ
      if (["Control", "Shift", "Alt", "Meta"].includes(event.key)) return;
      window.removeEventListener("keydown", onKey, true);
      if (event.key === "Escape") {
        showKeys();
        return;
      }
      // 例: Ctrl + Shift + F9 なら "Control+Shift+F9"
      const parts = [];
      if (event.ctrlKey) parts.push("Control");
      if (event.shiftKey) parts.push("Shift");
      if (event.altKey) parts.push("Alt");
      if (event.metaKey) parts.push("Super");
      parts.push(event.code);
      try {
        await applyKey(action, parts.join("+"));
        showSettingsStatus(`「${KEY_NAMES[action]}」を ${formatKey(settings.keys[action])} にしました`);
      } catch (error) {
        showKeys();
        showSettingsStatus(String(error), true);
      }
    };
    window.addEventListener("keydown", onKey, true);
  });
}

// ---- 起動時

async function init() {
  // 保存してあるキーを登録する。他のアプリが使っていて登録できなければ、そのキーは「なし」にする
  for (const action of ["start", "stop", "clip"]) {
    try {
      await invoke("set_shortcut", { action, shortcut: settings.keys[action] });
    } catch (error) {
      settings.keys[action] = "";
      showSettingsStatus(String(error), true);
    }
  }
  showKeys();
  // 圧縮に使うものを先に決めておく(録画画面で H.265 を選べるかどうかに関わる)
  await applyEncoder().catch((error) => showSettingsStatus(String(error), true));
  await initRecord();

  // 「開いたらリプレイ待機を始める」がオンなら、保存も配信もせずリプレイだけ始める
  // (音声だけを録る設定のときは、リプレイは使えないので始めない)
  if (settings.features.replay && settings.features.autoReplay && !settings.format.audioOnly) {
    runAction(() => start(true));
  }
}

init().catch((error) => showStatus(String(error), true));
