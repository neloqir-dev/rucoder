//! 編集: 録画した動画の一部を切り出し、音ごとの音量を調整して、新しい MP4 に書き出す。
//!
//! 流れは「ファイルを読む → 映像と音声を元に戻す(デコード) → 指定範囲だけ流す
//! → 音を混ぜ直す → もう一度圧縮する → MP4 に詰める」。
//! 圧縮し直すので、1 コマ単位で正確に切れ、ファイルの大きさも狙って決められる。
//!
//! 音声トラックの決まりごと(recorder.rs と対になっている):
//! - 1 本だけの動画: その 1 本が音のすべて
//! - 2 本以上の動画: 1 本目は全部を混ぜた音、2 本目以降が音源ごとの音。
//!   編集では 2 本目以降を「音源」として扱い、音量を変えて混ぜ直す

use crate::recorder::{audio_encoder, video_encoder};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_pbutils as pbutils;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// 音声に割り当てるデータ量の見積もり(kbit/秒)。容量の計算に使う。
const AUDIO_KBPS: f64 = 160.0;

/// 動画ファイルの基本情報。
pub struct MediaInfo {
    pub duration_ms: u64,
    /// 映像の大きさ
    pub width: u32,
    pub height: u32,
    /// 音声トラックの本数(0 なら音声なし)
    pub audio_tracks: usize,
}

impl MediaInfo {
    /// 編集で「音源」として扱うトラックの番号(ファイルの中での順番、0 始まり)。
    pub fn source_tracks(&self) -> Vec<usize> {
        match self.audio_tracks {
            0 => Vec::new(),
            1 => vec![0],
            count => (1..count).collect(), // 1 本目(ミックス)は飛ばす
        }
    }
}

/// 音源 1 つの調整。画面から JSON で渡される。
#[derive(Clone, Deserialize)]
pub struct TrackSetting {
    /// 音量。1.0 がそのまま、0.5 で半分、1.5 で 1.5 倍
    pub volume: f64,
    /// true なら消音(書き出しに入れない)
    pub muted: bool,
}

/// 書き出しの設定。
pub struct ExportOptions {
    pub start_ms: u64,
    pub end_ms: u64,
    /// 音源ごとの調整。音源の数より少なければ、残りは「そのまま」として扱う
    pub tracks: Vec<TrackSetting>,
    /// ファイルの大きさの上限(バイト)。None なら上限なし
    pub target_bytes: Option<u64>,
}

/// 書き出した結果。
pub struct Exported {
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
}

/// 動画ファイルを調べて、長さ・大きさ・音声の本数を返す。
pub fn probe(path: &Path) -> Result<MediaInfo, String> {
    let uri = gst::glib::filename_to_uri(path, None).map_err(|e| e.to_string())?;
    let discoverer =
        pbutils::Discoverer::new(gst::ClockTime::from_seconds(10)).map_err(|e| e.to_string())?;
    let info = discoverer
        .discover_uri(&uri)
        .map_err(|e| format!("動画を読めません: {e}"))?;
    let videos = info.video_streams();
    let Some(video) = videos.first() else {
        return Err("映像が入っていないファイルです".into());
    };
    Ok(MediaInfo {
        width: video.width(),
        height: video.height(),
        duration_ms: info.duration().map(|d| d.mseconds()).unwrap_or(0),
        audio_tracks: info.audio_streams().len(),
    })
}

/// ファイルの中身を「映像」「音声 0」「音声 1」…に分ける部品の名前。
/// MKV は matroskademux、それ以外(MP4)は qtdemux。どちらも出口の名前は video_0, audio_0, … になる。
fn demuxer(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref() {
        Some("mkv") | Some("webm") => "matroskademux",
        _ => "qtdemux",
    }
}

/// 縦横比を保ったまま、高さが `max_height` 以下になる大きさを返す(幅・高さとも偶数)。
pub fn fit_height(size: (u32, u32), max_height: Option<u32>) -> (u32, u32) {
    let (width, height) = size;
    let even = |value: u32| (value & !1).max(2);
    match max_height {
        Some(max) if height > max => {
            let scaled = (width as u64 * max as u64 + height as u64 / 2) / height.max(1) as u64;
            (even(scaled as u32), even(max))
        }
        _ => (even(width), even(height)),
    }
}

/// 上限に収めるための映像のビットレート(kbit/秒)と、出力の高さの上限を決める。
fn plan_for_target(target_bytes: u64, duration_ms: u64) -> Result<(u32, Option<u32>), String> {
    let seconds = (duration_ms as f64 / 1000.0).max(0.1);
    // 全体で使える量から、少しの余裕(8%)と音声の分を引いたものが映像の取り分
    let total_kbps = target_bytes as f64 * 8.0 / 1000.0 / seconds;
    let video_kbps = total_kbps * 0.92 - AUDIO_KBPS;
    if video_kbps < 150.0 {
        return Err("この長さでは上限に収まりません。範囲を短くするか、上限を大きくしてください".into());
    }
    // データ量が少ないときは、画面を小さくしたほうがきれいに見える
    let max_height = match video_kbps as u32 {
        4500.. => Some(1080),
        2000.. => Some(720),
        900.. => Some(480),
        _ => Some(360),
    };
    Ok(((video_kbps as u32).min(20_000), max_height))
}

/// `input` の指定範囲を切り出し、音を調整して `output` に書き出す。
/// - `cancel` が true になったら中止する
/// - `on_progress` には進み具合が 0.0〜1.0 で渡される
pub fn export(
    input: &Path,
    output: &Path,
    options: &ExportOptions,
    cancel: &AtomicBool,
    on_progress: impl Fn(f64),
) -> Result<Exported, String> {
    let info = probe(input)?;
    let end_ms = options.end_ms.min(info.duration_ms);
    if options.start_ms >= end_ms {
        return Err("開始位置は終了位置より前にしてください".into());
    }
    let duration_ms = end_ms - options.start_ms;

    // 映像のビットレートと大きさを決める
    let (mut kbps, max_height) = match options.target_bytes {
        Some(target) => plan_for_target(target, duration_ms)?,
        None => (8000, None),
    };
    let size = fit_height((info.width, info.height), max_height);

    // 上限があるときは、書き出した結果が上限を超えたらビットレートを下げてやり直す(最大 5 回)。
    // エンコーダーによっては、指定より大きく出ることがあるため
    for attempt in 0..5 {
        let result = run_export(input, output, &info, options, end_ms, size, kbps, cancel, &on_progress);
        if let Err(error) = result {
            // 失敗や中止のときは、書きかけのファイルを残さない
            let _ = std::fs::remove_file(output);
            return Err(error);
        }
        let bytes = std::fs::metadata(output).map_err(|e| e.to_string())?.len();
        match options.target_bytes {
            Some(target) if bytes > target && attempt < 4 => {
                // 超えた割合だけ下げ、さらに 10% の余裕を取る
                kbps = ((kbps as f64) * (target as f64 / bytes as f64) * 0.9).max(100.0) as u32;
            }
            Some(target) if bytes > target => {
                let _ = std::fs::remove_file(output);
                return Err("上限に収められませんでした。範囲を短くするか、上限を大きくしてください".into());
            }
            _ => return Ok(Exported { bytes, width: size.0, height: size.1 }),
        }
    }
    unreachable!("ループの中で必ず戻る")
}

/// 書き出しを 1 回実行する。
#[allow(clippy::too_many_arguments)]
fn run_export(
    input: &Path,
    output: &Path,
    info: &MediaInfo,
    options: &ExportOptions,
    end_ms: u64,
    size: (u32, u32),
    kbps: u32,
    cancel: &AtomicBool,
    on_progress: &impl Fn(f64),
) -> Result<(), String> {
    // qtdemux は MP4 の中身を「映像」「音声 0」「音声 1」…に分ける部品。
    // 映像は指定の大きさにして圧縮し直す
    let mut description = format!(
        "filesrc name=src ! {demuxer} name=d \
         d.video_0 ! queue ! decodebin ! queue name=vq ! videoconvert ! videoscale \
         ! video/x-raw,width={width},height={height},pixel-aspect-ratio=1/1 ! videoconvert \
         ! {encoder} ! h264parse ! queue ! mux. \
         mp4mux name=mux ! filesink name=sink",
        demuxer = demuxer(input),
        width = size.0,
        height = size.1,
        encoder = video_encoder(kbps, 30)?
    );

    // 音声: 消音でない音源を、それぞれの音量で 1 本に混ぜる
    let default = TrackSetting { volume: 1.0, muted: false };
    let used: Vec<(usize, f64)> = info
        .source_tracks()
        .into_iter()
        .enumerate()
        .filter_map(|(position, track)| {
            let setting = options.tracks.get(position).unwrap_or(&default);
            (!setting.muted).then_some((track, setting.volume.clamp(0.0, 2.0)))
        })
        .collect();
    if !used.is_empty() {
        description.push_str(&format!(
            " audiomixer name=amix ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=2 ! {encoder} ! aacparse ! queue ! mux.",
            encoder = audio_encoder()?
        ));
        for (track, volume) in &used {
            description.push_str(&format!(
                " d.audio_{track} ! queue ! decodebin ! queue name=aq{track} \
                 ! audioconvert ! audioresample ! volume volume={volume} ! amix."
            ));
        }
    }

    let pipeline = gst::parse::launch(&description)
        .map_err(|e| format!("パイプラインを作れません: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
    let set_location = |name: &str, path: &Path| -> Result<(), String> {
        let element = pipeline.by_name(name).ok_or("部品が見つかりません")?;
        element.set_property("location", path.to_string_lossy().as_ref());
        Ok(())
    };
    set_location("src", input)?;
    set_location("sink", output)?;

    let result = run(&pipeline, options.start_ms, end_ms, cancel, on_progress);
    let _ = pipeline.set_state(gst::State::Null);
    result
}

/// パイプラインを動かし、終わるまで待つ。
fn run(
    pipeline: &gst::Pipeline,
    start_ms: u64,
    end_ms: u64,
    cancel: &AtomicBool,
    on_progress: &impl Fn(f64),
) -> Result<(), String> {
    let bus = pipeline.bus().ok_or("bus を取得できません")?;

    // 位置を移動する前のデータが MP4 に書かれると壊れたファイルになる。
    // そこで、デコード直後のキュー(vq と aq0, aq1, …)の出口をいったんせき止めておく
    let mut gates = Vec::new();
    let queues = pipeline.iterate_elements().into_iter().flatten().filter(|element| {
        let name = element.name();
        name == "vq" || name.starts_with("aq")
    });
    for queue in queues {
        let pad = queue.static_pad("src").ok_or("キューの出口がありません")?;
        let reached = Arc::new(AtomicBool::new(false));
        let flag = reached.clone();
        let probe = pad
            .add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, move |_, _| {
                flag.store(true, Ordering::SeqCst); // データがここまで来た、という印
                gst::PadProbeReturn::Ok
            })
            .ok_or("せき止めを設定できません")?;
        gates.push((pad, probe, reached));
    }

    // 一時停止の状態にして、ファイルを読み始める
    pipeline
        .set_state(gst::State::Paused)
        .map_err(|_| bus_error(&bus).unwrap_or_else(|| "動画を開けません".into()))?;

    // すべての出口までデータが来る(=ファイルの中身が分かった)のを最大 15 秒待つ
    let mut waited = 0;
    while !gates.iter().all(|(_, _, reached)| reached.load(Ordering::SeqCst)) {
        if let Some(reason) = bus_error(&bus) {
            return Err(format!("動画を読めません: {reason}"));
        }
        if waited >= 15_000 {
            return Err("動画の読み込みが時間切れになりました".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }

    // 「ここからここまでだけ流して」と頼む(seek)。ACCURATE は 1 コマ単位で正確に、の意味
    let demuxer = pipeline.by_name("d").ok_or("分離の部品が見つかりません")?;
    demuxer
        .seek(
            1.0,
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::SeekType::Set,
            gst::ClockTime::from_mseconds(start_ms),
            gst::SeekType::Set,
            gst::ClockTime::from_mseconds(end_ms),
        )
        .map_err(|_| "指定した位置に移動できません".to_string())?;

    // 同じ時刻か、前より古い時刻のコマを捨てる。
    // MKV は時刻を 1/1000 秒単位で丸めて保存するので、範囲の始まりに「同じ時刻のコマ」が
    // 2 枚できることがある。そのまま圧縮すると 2 枚目に時刻が付かず、MP4 に詰められない
    if let Some(pad) = pipeline.by_name("vq").and_then(|queue| queue.static_pad("src")) {
        let last = Arc::new(std::sync::Mutex::new(None::<gst::ClockTime>));
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            let Some(gst::PadProbeData::Buffer(buffer)) = &info.data else {
                return gst::PadProbeReturn::Ok;
            };
            let (Some(pts), Ok(mut last)) = (buffer.pts(), last.lock()) else {
                return gst::PadProbeReturn::Ok;
            };
            if last.is_some_and(|previous| pts <= previous) {
                return gst::PadProbeReturn::Drop;
            }
            *last = Some(pts);
            gst::PadProbeReturn::Ok
        });
    }

    // せき止めを外して、書き出しを始める
    for (pad, probe, _) in gates {
        pad.remove_probe(probe);
    }
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| "書き出しを開始できません".to_string())?;

    // 終わり(EOS)かエラーが来るまで待つ。待つ間に進み具合を知らせる
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("書き出しを中止しました".into());
        }
        let message = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(200),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        match message {
            Some(m) => {
                return match m.view() {
                    gst::MessageView::Error(e) => Err(format!("書き出しに失敗しました: {}", e.error())),
                    _ => {
                        on_progress(1.0);
                        Ok(())
                    }
                };
            }
            None => {
                if let Some(position) = pipeline.query_position::<gst::ClockTime>() {
                    let done = position.mseconds().saturating_sub(start_ms) as f64;
                    on_progress((done / (end_ms - start_ms) as f64).clamp(0.0, 1.0));
                }
            }
        }
    }
}

/// 音源ごとの音を、1 つずつ別の音声ファイル(.m4a)に取り出す。
///
/// 編集画面のプレビューで、音源ごとの消音や音量をその場で聞けるようにするためのもの。
/// 圧縮し直さず中身を移すだけなので、すぐ終わる。戻り値は音源の順のファイル。
pub fn split_tracks(path: &Path, folder: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let tracks = probe(path)?.source_tracks();
    // 前に取り出したファイルは、もう使わないので消す
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder).map_err(|e| format!("作業用のフォルダを作れません: {e}"))?;
    if tracks.is_empty() {
        return Ok(Vec::new());
    }

    // 毎回ちがう名前にする(同じ名前だと、画面側が古い音を覚えていて鳴らしてしまう)
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis())
        .unwrap_or(0);
    let mut description = format!("filesrc name=src ! {} name=d", demuxer(path));
    for track in &tracks {
        description.push_str(&format!(
            " d.audio_{track} ! queue ! aacparse ! mp4mux ! filesink name=out{track}"
        ));
    }
    let pipeline = gst::parse::launch(&description)
        .map_err(|e| format!("パイプラインを作れません: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
    let source = pipeline.by_name("src").ok_or("部品が見つかりません")?;
    source.set_property("location", path.to_string_lossy().as_ref());
    let mut files = Vec::new();
    for track in &tracks {
        let file = folder.join(format!("{stamp}-{track}.m4a"));
        let sink = pipeline.by_name(&format!("out{track}")).ok_or("部品が見つかりません")?;
        sink.set_property("location", file.to_string_lossy().as_ref());
        files.push(file);
    }

    let outcome = (|| {
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|_| "音声を読めません".to_string())?;
        let bus = pipeline.bus().ok_or("bus を取得できません")?;
        // 終わり(EOS)かエラーの知らせが来るまで待つ
        let message = bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(120),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .ok_or("音声の取り出しが時間切れになりました")?;
        match message.view() {
            gst::MessageView::Error(e) => Err(format!("音声を取り出せません: {}", e.error())),
            _ => Ok(()),
        }
    })();
    let _ = pipeline.set_state(gst::State::Null);
    outcome.map(|()| files)
}

/// 動画ごとに変わる短い名前。元のファイルの場所・大きさ・更新時刻から作るので、
/// 同じ動画なら同じ名前になり、作り直さずに使い回せる。
fn cache_name(path: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut hasher);
        meta.modified().ok().hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

/// パイプラインを最後まで動かし、終わり(EOS)を待つ。`what` はエラーの文に使う呼び名。
fn run_to_end(pipeline: &gst::Pipeline, timeout_seconds: u64, what: &str) -> Result<(), String> {
    let outcome = (|| {
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|_| format!("{what}を作れません"))?;
        let bus = pipeline.bus().ok_or("bus を取得できません")?;
        let message = bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(timeout_seconds),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .ok_or(format!("{what}の作成が時間切れになりました"))?;
        match message.view() {
            gst::MessageView::Error(e) => Err(format!("{what}を作れません: {}", e.error())),
            _ => Ok(()),
        }
    })();
    let _ = pipeline.set_state(gst::State::Null);
    outcome
}

/// 映像を取り出して絵に戻すまでの記述(H.265 も GPU で戻せる)。filesrc の名前は src。
fn decode_video_description(path: &Path) -> String {
    format!("filesrc name=src ! {} name=d d.video_0 ! queue ! decodebin ! videoconvert", demuxer(path))
}

/// 画面で再生できない動画(H.265 など)のために、プレビュー用の軽い H.264 の動画(映像だけ、720p まで)を作る。
/// 圧縮には、設定の「圧縮に使うもの」(ふつうは GPU)を使う。
/// 同じ動画なら前に作ったものを使い回す。作り直すときは、古いプレビュー用の動画を消す。
pub fn preview_video(path: &Path, folder: &Path) -> Result<PathBuf, String> {
    let output = folder.join(format!("{}.mp4", cache_name(path)));
    if output.exists() {
        return Ok(output);
    }
    let _ = std::fs::remove_dir_all(folder);
    std::fs::create_dir_all(folder).map_err(|e| format!("作業用のフォルダを作れません: {e}"))?;
    let info = probe(path)?;
    let (width, height) = fit_height((info.width, info.height), Some(720));
    let description = format!(
        "{} ! videoscale ! video/x-raw,width={width},height={height},pixel-aspect-ratio=1/1 ! videoconvert ! {} ! h264parse ! mp4mux ! filesink name=out",
        decode_video_description(path),
        video_encoder(2500, 30)?
    );
    let pipeline = gst::parse::launch(&description)
        .map_err(|e| format!("パイプラインを作れません: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
    // 書きかけのファイルを使ってしまわないよう、別の名前で書いてから名前を変える
    let partial = output.with_extension("part");
    pipeline.by_name("src").ok_or("部品が見つかりません")?.set_property("location", path.to_string_lossy().as_ref());
    pipeline.by_name("out").ok_or("部品が見つかりません")?.set_property("location", partial.to_string_lossy().as_ref());
    // 長い動画でも終わるよう、動画の長さに応じて待つ時間を延ばす
    let timeout = 60 + info.duration_ms / 1000 * 2;
    run_to_end(&pipeline, timeout, "プレビュー用の映像")?;
    std::fs::rename(&partial, &output).map_err(|e| e.to_string())?;
    Ok(output)
}

/// 一覧に出すサムネイル(最初のコマの JPEG、幅 320)を作る。同じ動画なら前に作ったものを使い回す。
pub fn video_thumbnail(path: &Path, folder: &Path) -> Result<PathBuf, String> {
    let output = folder.join(format!("{}.jpg", cache_name(path)));
    if output.exists() {
        return Ok(output);
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("作業用のフォルダを作れません: {e}"))?;
    // jpegenc の snapshot は、1 枚目を書いたら終わりの合図を出す
    let description = format!(
        "{} ! videoscale ! video/x-raw,width=320,pixel-aspect-ratio=1/1 ! jpegenc snapshot=true ! filesink name=out",
        decode_video_description(path)
    );
    let pipeline = gst::parse::launch(&description)
        .map_err(|e| format!("パイプラインを作れません: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
    pipeline.by_name("src").ok_or("部品が見つかりません")?.set_property("location", path.to_string_lossy().as_ref());
    pipeline.by_name("out").ok_or("部品が見つかりません")?.set_property("location", output.to_string_lossy().as_ref());
    if let Err(error) = run_to_end(&pipeline, 20, "サムネイル") {
        let _ = std::fs::remove_file(&output);
        return Err(error);
    }
    Ok(output)
}

/// 音源ごとの波形(音の大きさの移り変わり)を調べる。
/// 戻り値は音源ごとの配列で、中身は `buckets` 個に区切った各区間の大きさ(0.0〜1.0)。
pub fn peaks(path: &Path, buckets: usize) -> Result<Vec<Vec<f32>>, String> {
    let info = probe(path)?;
    let tracks = info.source_tracks();
    if tracks.is_empty() {
        return Ok(Vec::new());
    }
    // 1 区間の長さ(ナノ秒)。level という部品が、区間ごとに音の大きさを知らせてくれる
    let interval = (info.duration_ms.max(1) * 1_000_000 / buckets.max(1) as u64).max(10_000_000);

    let mut description = format!("filesrc name=src ! {} name=d", demuxer(path));
    for track in &tracks {
        description.push_str(&format!(
            " d.audio_{track} ! queue ! decodebin ! audioconvert ! audio/x-raw,channels=1 \
             ! level name=level{track} interval={interval} post-messages=true ! fakesink sync=false"
        ));
    }
    let pipeline = gst::parse::launch(&description)
        .map_err(|e| format!("パイプラインを作れません: {e}"))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
    let source = pipeline.by_name("src").ok_or("部品が見つかりません")?;
    source.set_property("location", path.to_string_lossy().as_ref());

    let mut result: Vec<Vec<f32>> = vec![Vec::new(); tracks.len()];
    let outcome = read_levels(&pipeline, &tracks, &mut result);
    let _ = pipeline.set_state(gst::State::Null);
    outcome.map(|()| result)
}

/// level からの知らせを最後まで読み、音源ごとに大きさを集める。
fn read_levels(
    pipeline: &gst::Pipeline,
    tracks: &[usize],
    result: &mut [Vec<f32>],
) -> Result<(), String> {
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| "音声を読めません".to_string())?;
    let bus = pipeline.bus().ok_or("bus を取得できません")?;
    loop {
        let Some(message) = bus.timed_pop(gst::ClockTime::from_seconds(20)) else {
            return Err("波形の読み取りが時間切れになりました".to_string());
        };
        match message.view() {
            gst::MessageView::Eos(_) => return Ok(()),
            gst::MessageView::Error(e) => return Err(format!("音声を読めません: {}", e.error())),
            gst::MessageView::Element(element) => {
                let Some(structure) = element.structure() else { continue };
                if structure.name() != "level" {
                    continue;
                }
                // どの音源の知らせかは、送り主の部品名(level1 など)で分かる
                let name = message.src().map(|s| s.name().to_string()).unwrap_or_default();
                let track = name.trim_start_matches("level").parse::<usize>().ok();
                let Some(position) = track.and_then(|t| tracks.iter().position(|x| *x == t)) else {
                    continue;
                };
                // peak はデシベル(0 が最大、小さいほど静か)。0.0〜1.0 の大きさに直す
                let decibel = structure
                    .get::<gst::glib::ValueArray>("peak")
                    .ok()
                    .and_then(|values| values.iter().next().and_then(|v| v.get::<f64>().ok()))
                    .unwrap_or(-100.0);
                result[position].push(10f64.powf(decibel / 20.0).clamp(0.0, 1.0) as f32);
            }
            _ => {}
        }
    }
}

/// bus に溜まっているエラーがあれば文字列にする。
fn bus_error(bus: &gst::Bus) -> Option<String> {
    let message = bus.pop_filtered(&[gst::MessageType::Error])?;
    match message.view() {
        gst::MessageView::Error(e) => Some(e.error().to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 音源が 2 つの動画から、音声ファイルが 2 つ取り出せること。
    #[test]
    #[ignore]
    fn splits_source_tracks_into_files() {
        let sample = make_sample("editor-test-split.mp4", 3);
        let folder = std::env::temp_dir().join("editor-test-split");
        let files = split_tracks(&sample, &folder).unwrap();
        assert_eq!(files.len(), 2);
        for file in &files {
            assert!(std::fs::metadata(file).unwrap().len() > 1000, "{file:?} が小さすぎる");
        }
        let _ = std::fs::remove_dir_all(&folder);
        cleanup(&[&sample]);
    }

    /// テスト用に 10 秒の動画を作る(画面や音声デバイスは使わない)。
    /// 音声は、トラックごとに高さの違う音を入れる。
    fn make_sample(name: &str, audio_tracks: usize) -> PathBuf {
        gst::init().unwrap();
        let path = std::env::temp_dir().join(name);
        let mut description = format!(
            "videotestsrc num-buffers=300 ! video/x-raw,width=1280,height=720,framerate=30/1 \
             ! videoconvert ! {} ! h264parse ! mux. \
             mp4mux name=mux ! filesink name=sink",
            video_encoder(4000, 30).unwrap()
        );
        for track in 0..audio_tracks {
            // 1 バッファ 1024 サンプル、48kHz なので 469 個で約 10 秒
            description.push_str(&format!(
                " audiotestsrc num-buffers=469 freq={} volume=0.5 ! audio/x-raw,rate=48000,channels=2 \
                 ! audioconvert ! {} ! aacparse ! mux.",
                440 + track * 220,
                audio_encoder().unwrap()
            ));
        }
        let pipeline = gst::parse::launch(&description).unwrap();
        let pipeline = pipeline.downcast::<gst::Pipeline>().unwrap();
        let sink = pipeline.by_name("sink").unwrap();
        sink.set_property("location", path.to_string_lossy().as_ref());
        pipeline.set_state(gst::State::Playing).unwrap();
        let bus = pipeline.bus().unwrap();
        let message = bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(60),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .unwrap();
        assert_eq!(message.type_(), gst::MessageType::Eos);
        pipeline.set_state(gst::State::Null).unwrap();
        path
    }

    fn assert_duration(path: &Path, expected_ms: u64) -> MediaInfo {
        let info = probe(path).unwrap();
        let difference = info.duration_ms.abs_diff(expected_ms);
        assert!(difference <= 150, "長さが {} ms(期待は {expected_ms} ms)", info.duration_ms);
        info
    }

    fn options(start_ms: u64, end_ms: u64) -> ExportOptions {
        ExportOptions { start_ms, end_ms, tracks: Vec::new(), target_bytes: None }
    }

    fn cleanup(paths: &[&Path]) {
        for path in paths {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn exports_range_with_one_audio_track() {
        let input = make_sample("editor-test-av.mp4", 1);
        assert_duration(&input, 10_000);
        let output = std::env::temp_dir().join("editor-test-av-cut.mp4");

        let last = std::sync::Mutex::new(0.0);
        export(&input, &output, &options(2_000, 5_000), &AtomicBool::new(false), |p| {
            *last.lock().unwrap() = p;
        })
        .unwrap();

        let info = assert_duration(&output, 3_000);
        assert_eq!(info.audio_tracks, 1);
        assert_eq!((info.width, info.height), (1280, 720));
        assert_eq!(*last.lock().unwrap(), 1.0);
        cleanup(&[&input, &output]);
    }

    #[test]
    fn exports_video_without_audio() {
        let input = make_sample("editor-test-v.mp4", 0);
        let output = std::env::temp_dir().join("editor-test-v-cut.mp4");
        export(&input, &output, &options(6_500, 99_000), &AtomicBool::new(false), |_| {}).unwrap();
        let info = assert_duration(&output, 3_500);
        assert_eq!(info.audio_tracks, 0);
        cleanup(&[&input, &output]);
    }

    /// 音声が 4 本(ミックス + 音源 3 つ)の動画は、音源 3 つを混ぜ直した 1 本になること。
    /// 全部を消音にしたら、音声なしになること。
    #[test]
    fn mixes_source_tracks_into_one() {
        let input = make_sample("editor-test-multi.mp4", 4);
        assert_eq!(probe(&input).unwrap().source_tracks(), vec![1, 2, 3]);
        let output = std::env::temp_dir().join("editor-test-multi-cut.mp4");

        let mut some = options(1_000, 4_000);
        some.tracks = vec![
            TrackSetting { volume: 0.5, muted: false },
            TrackSetting { volume: 1.0, muted: true },
            TrackSetting { volume: 1.5, muted: false },
        ];
        export(&input, &output, &some, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(assert_duration(&output, 3_000).audio_tracks, 1);

        let mut silent = options(1_000, 4_000);
        silent.tracks = vec![TrackSetting { volume: 1.0, muted: true }; 3];
        export(&input, &output, &silent, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(assert_duration(&output, 3_000).audio_tracks, 0);
        cleanup(&[&input, &output]);
    }

    /// 上限を指定すると、その大きさ以下になり、必要なら画面が小さくなること。
    #[test]
    fn fits_under_target_size() {
        let input = make_sample("editor-test-size.mp4", 1);
        let output = std::env::temp_dir().join("editor-test-size-cut.mp4");

        let mut limited = options(0, 8_000);
        limited.target_bytes = Some(1_000_000); // 8 秒を 1 MB に
        let exported = export(&input, &output, &limited, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(exported.bytes <= 1_000_000, "{} バイト", exported.bytes);
        assert!(exported.bytes > 300_000, "小さすぎます: {} バイト", exported.bytes);
        assert_eq!(exported.height, 360); // データ量が少ないので 360p まで下がる
        assert_duration(&output, 8_000);

        // 無理な上限はエラーになり、ファイルを作らない
        cleanup(&[&output]);
        let mut impossible = options(0, 8_000);
        impossible.target_bytes = Some(100_000);
        assert!(export(&input, &output, &impossible, &AtomicBool::new(false), |_| {}).is_err());
        assert!(!output.exists());
        cleanup(&[&input]);
    }

    /// 波形: 音源の数だけ配列が返り、鳴っている音は大きさが 0 より十分大きいこと。
    #[test]
    fn reads_peaks_for_each_source_track() {
        let input = make_sample("editor-test-peaks.mp4", 3);
        let peaks = peaks(&input, 100).unwrap();
        assert_eq!(peaks.len(), 2); // ミックスを除いた音源 2 つ
        for track in &peaks {
            assert!((80..=120).contains(&track.len()), "区間の数が {}", track.len());
            let loudest = track.iter().cloned().fold(0.0, f32::max);
            assert!(loudest > 0.2, "音が小さすぎます: {loudest}");
        }
        cleanup(&[&input]);
    }

    #[test]
    fn rejects_bad_range_and_cancel_removes_output() {
        let input = make_sample("editor-test-c.mp4", 0);
        let output = std::env::temp_dir().join("editor-test-c-cut.mp4");
        assert!(export(&input, &output, &options(5_000, 5_000), &AtomicBool::new(false), |_| {}).is_err());
        // 最初から中止の合図が出ている場合
        assert!(export(&input, &output, &options(0, 5_000), &AtomicBool::new(true), |_| {}).is_err());
        assert!(!output.exists());
        cleanup(&[&input]);
    }

    #[test]
    fn fit_height_keeps_aspect_and_even_numbers() {
        assert_eq!(fit_height((1920, 1080), Some(720)), (1280, 720));
        assert_eq!(fit_height((1920, 1080), None), (1920, 1080));
        assert_eq!(fit_height((1277, 713), None), (1276, 712));
        assert_eq!(fit_height((1000, 2000), Some(480)), (240, 480));
    }
}
