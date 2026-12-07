// 編集画面のプレビューで、音源ごとの消音が実際の音に効くかを確かめる(Windows 用)。
// 「ビデオ」フォルダにある、音源が 2 つ以上の動画を使う。ファイルは作らない。
//   node tools/edit_audio_test.mjs   (アプリをデバッグ用の口 9223 付きで起動しておく)

const targets = await (await fetch("http://127.0.0.1:9223/json")).json();
const socket = new WebSocket(targets.find((target) => target.type === "page").webSocketDebuggerUrl);
await new Promise((resolve) => socket.addEventListener("open", resolve));
let nextId = 1;
const waiting = new Map();
socket.addEventListener("message", (event) => {
  const message = JSON.parse(event.data);
  waiting.get(message.id)?.(message);
  waiting.delete(message.id);
});
async function run(expression) {
  const id = nextId++;
  socket.send(JSON.stringify({ id, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true, userGesture: true } }));
  const reply = await new Promise((resolve) => waiting.set(id, resolve));
  if (reply.result.exceptionDetails) throw new Error(JSON.stringify(reply.result.exceptionDetails));
  return reply.result.result.value;
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// 音源が 2 つ以上ある動画を探して開く
const opened = await run(`(async () => {
  const file = recordings.find((file) => file.tracks.length >= 3);
  if (!file) return null;
  openInEditor(file.path);
  return file.path.split("\\\\").pop() + " / " + file.tracks.join("、");
})()`);
if (!opened) {
  console.log(JSON.stringify({ error: "音源が 2 つ以上の動画がありません" }));
  process.exit(0);
}
// 音源ごとの音声ファイルが用意されるまで待つ
let ready = false;
for (let i = 0; i < 100 && !ready; i++) {
  await sleep(200);
  ready = await run("edit.tracks.length > 0 && edit.tracks.every((track) => !!track.audio)");
}
const result = { opened, ready, videoGain: await run("videoGain.gain.value"), videoMuted: await run("preview.muted") };
if (ready) {
  // 音源ごとに音の大きさを測る部品(analyser)をつなぎ、再生しながら読む
  result.levels = await run(`(async () => {
    const meters = edit.tracks.map((track) => {
      const meter = audioContext.createAnalyser();
      track.gain.connect(meter);
      return meter;
    });
    // 最後の 2 つは「動画そのものの音」と「全体(スピーカーに出る直前の音源の合計)」
    for (const node of [videoGain, masterGain]) {
      const meter = audioContext.createAnalyser();
      node.connect(meter);
      meters.push(meter);
    }
    const loudest = async () => {
      const peaks = meters.map(() => 0);
      for (let i = 0; i < 30; i++) {
        await new Promise((resolve) => setTimeout(resolve, 50));
        meters.forEach((meter, index) => {
          const data = new Float32Array(meter.fftSize);
          meter.getFloatTimeDomainData(data);
          peaks[index] = Math.max(peaks[index], ...data.map(Math.abs));
        });
      }
      return peaks.map((peak) => Number(peak.toFixed(4)));
    };
    preview.currentTime = 0;
    await preview.play();
    const normal = await loudest();
    const drift = edit.tracks.map((track) => Number((track.audio.currentTime - preview.currentTime).toFixed(3)));
    // 1 つ目の音源を消音にする(画面のボタンを押す)
    const buttons = [...document.querySelectorAll("#tracks .sound-button")];
    buttons.forEach((button) => button.click());
    const allMuted = await loudest();
    buttons.forEach((button) => button.click());
    // 動画の音量ボタンで消音にしたとき(全体が消えること)
    preview.muted = true;
    const videoButtonMuted = await loudest();
    preview.muted = false;
    const firstMuted = allMuted;
    preview.pause();
    await new Promise((resolve) => setTimeout(resolve, 300));
    const paused = edit.tracks.map((track) => track.audio.paused);
    return { names: [...edit.tracks.map((track) => track.name), "動画そのものの音", "全体"], normal, allMuted, videoButtonMuted, drift, paused, context: audioContext.state };
  })()`);
}
console.log(JSON.stringify(result, null, 2));
socket.close();
