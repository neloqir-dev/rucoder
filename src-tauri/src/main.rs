// リリース版では黒いコンソール窓を出さない
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod editor;
mod platform;
#[cfg(target_os = "linux")]
mod portal;
mod preview;
mod recorder;
mod replay;
mod share;

use base64::Engine as _;
use gstreamer as gst;
use recorder::{AudioFormat, AudioSource, Camera, CameraLayout, Codec, Container, EncoderChoice, Options, Recorder, Video};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

/// アプリ全体で共有する状態。
/// Mutex は「同時に 1 か所からしか触れない」ようにする鍵。
/// AtomicBool は、鍵なしで安全に読み書きできる true/false。
struct AppState {
    /// 録画中なら Some、していなければ None
    recorder: Mutex<Option<Recorder>>,
    /// プレビューを出している間は Some。(映しているモニター, プレビュー)
    preview: Mutex<Option<(Option<u64>, preview::Preview)>>,
    /// 書き出し中かどうか
    exporting: AtomicBool,
    /// 書き出しの中止を頼まれたかどうか
    cancel_export: AtomicBool,
    /// 登録しているショートカットキー。名前("start" / "stop" / "clip")→ キー
    shortcuts: Mutex<HashMap<String, Shortcut>>,
}

// ------------------------------------------------------------ 共通の道具

/// 「ビデオ」フォルダの中に、「名前-年月日-時分秒.拡張子」というパスを作る。
fn new_video_path(app: &tauri::AppHandle, prefix: &str, extension: &str) -> Result<PathBuf, String> {
    let folder = app.path().video_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let timestamp = gst::glib::DateTime::now_local()
        .and_then(|now| now.format("%Y%m%d-%H%M%S"))
        .map_err(|e| e.to_string())?;
    Ok(folder.join(format!("{prefix}-{timestamp}.{extension}")))
}

/// 「ビデオ」フォルダの中のファイルかどうかを確かめて、パスを返す。
/// 編集や送信の対象を、このアプリが扱う場所だけに限るため。
fn video_in_library(app: &tauri::AppHandle, path: &str) -> Result<PathBuf, String> {
    let input = PathBuf::from(path);
    let folder = app.path().video_dir().map_err(|e| e.to_string())?;
    // canonicalize は「..」などを解決した正式なパスに直す処理
    let inside = match (input.canonicalize(), folder.canonicalize()) {
        (Ok(input), Ok(folder)) => input.starts_with(folder),
        _ => false,
    };
    if inside {
        Ok(input)
    } else {
        Err("「ビデオ」フォルダの中の動画だけ扱えます".into())
    }
}

/// 動画の隣に、音声トラックの呼び名を書いた小さなファイル(同じ名前で .json)を置く。
/// 編集画面で「ゲーム音」「チャット音」などの名前を出すために使う。
fn write_track_names(video: &Path, tracks: &[String]) {
    if let Ok(json) = serde_json::to_string(&serde_json::json!({ "tracks": tracks })) {
        let _ = std::fs::write(video.with_extension("json"), json);
    }
}

fn read_track_names(video: &Path) -> Vec<String> {
    std::fs::read_to_string(video.with_extension("json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| serde_json::from_value(value["tracks"].clone()).ok())
        .unwrap_or_default()
}

/// 画質の指定と出力の大きさ・コマ数から、ビットレート(kbit/秒)を決める。
/// 1080p・30 コマを基準に、画素が増えるほど、コマが増えるほど多くする。
/// H.265 は H.264 より効率がよいので、同じ見た目なら 6 割ほどのデータ量で足りる。
fn bitrate_for(quality: &str, size: (u32, u32), fps: u32, codec: Codec) -> u32 {
    let base = match quality {
        "low" => 4_000.0,
        "high" => 14_000.0,
        _ => 8_000.0,
    };
    let pixels = (size.0 as f64 * size.1 as f64) / (1920.0 * 1080.0);
    let frames = if fps > 30 { 1.4 } else { 1.0 };
    let efficiency = if codec == Codec::H265 { 0.6 } else { 1.0 };
    ((base * pixels.powf(0.75) * frames * efficiency) as u32).clamp(800, 40_000)
}

// ---------------------------------------------------- 画面に渡す情報の一覧

/// この OS でできること。画面側で、使えない項目を隠すのに使う。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    /// PC の音を録れる
    system_audio: bool,
    /// アプリごとの音を録れる
    app_audio: bool,
    /// ウィンドウ単位・範囲指定で録画できる
    partial_capture: bool,
    /// 録画前のプレビューを出せる
    preview: bool,
    /// H.265 で録画できる(対応する GPU か OS の機能がある)
    h265: bool,
}

#[tauri::command]
fn capabilities() -> Capabilities {
    Capabilities {
        system_audio: platform::system_audio_source().is_some(),
        app_audio: platform::app_audio_source(0).is_some(),
        partial_capture: platform::partial_capture_supported(),
        preview: platform::preview_supported(),
        h265: recorder::codec_available(Codec::H265),
    }
}

/// 圧縮に使うもの(エンコーダー)の状態。設定画面に出す。
#[derive(serde::Serialize)]
struct EncoderStatus {
    /// いま選んでいる方法
    choice: EncoderChoice,
    /// いまの方法で H.264 / H.265 に使われる部品名(使えなければ null)
    h264: Option<&'static str>,
    h265: Option<&'static str>,
    /// それぞれの方法が、この PC で使えるか(H.264 で調べる)
    gpu: Option<&'static str>,
    os: Option<&'static str>,
    cpu: Option<&'static str>,
}

fn encoder_status() -> EncoderStatus {
    EncoderStatus {
        choice: recorder::encoder_choice(),
        h264: recorder::encoder_name(Codec::H264, recorder::encoder_choice()),
        h265: recorder::encoder_name(Codec::H265, recorder::encoder_choice()),
        gpu: recorder::encoder_name(Codec::H264, EncoderChoice::Gpu),
        os: recorder::encoder_name(Codec::H264, EncoderChoice::Os),
        cpu: recorder::encoder_name(Codec::H264, EncoderChoice::Cpu),
    }
}

/// 圧縮に使うもの(自動 / GPU / OS 標準 / CPU)を決める。録画とクリップ、編集の書き出しのすべてに効く。
/// 決めたあとの状態を返す。
#[tauri::command(async)]
fn set_encoder(choice: EncoderChoice) -> EncoderStatus {
    recorder::set_encoder_choice(choice);
    encoder_status()
}

/// つながっているカメラの名前一覧。
#[tauri::command(async)]
fn list_cameras() -> Vec<String> {
    recorder::list_cameras()
}

/// 開いているウィンドウの一覧(ウィンドウ録画と、アプリごとの録音の選択肢)。
#[tauri::command(async)]
fn list_windows() -> Vec<platform::AppWindow> {
    platform::list_windows()
}

/// 音を録る対象として選べるアプリの一覧(ウィンドウのないアプリも含む)。
#[tauri::command(async)]
fn list_audio_apps() -> Vec<platform::AudioApp> {
    platform::list_audio_apps()
}

/// つながっているマイクの一覧。
#[tauri::command(async)]
fn list_microphones() -> Vec<platform::Microphone> {
    platform::list_microphones()
}

/// 画面(メインのモニター)の大きさ。範囲指定の計算に使う。
#[tauri::command]
fn screen_size(app: tauri::AppHandle) -> Result<(u32, u32), String> {
    let monitor = app
        .primary_monitor()
        .map_err(|e| e.to_string())?
        .ok_or("モニターが見つかりません")?;
    Ok((monitor.size().width, monitor.size().height))
}

/// モニター 1 台分。画面の選択肢と、範囲指定・通知の位置の計算に使う。
#[derive(serde::Serialize)]
struct MonitorInfo {
    /// OS が付けた名前(例: \\.\DISPLAY2)。設定に覚えておくのはこちら
    name: String,
    /// 録画の部品に渡す番号(Windows の HMONITOR)。PC を起動し直すと変わることがある
    handle: Option<u64>,
    /// 左上の位置と大きさ(実際のピクセル)
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    /// メインのモニターなら true
    primary: bool,
}

/// つながっているモニターの一覧。メインのモニターが先頭で、あとは左から順。
#[tauri::command]
fn list_monitors(app: tauri::AppHandle) -> Result<Vec<MonitorInfo>, String> {
    let primary = app.primary_monitor().map_err(|e| e.to_string())?.and_then(|m| m.name().cloned());
    let monitors = app.available_monitors().map_err(|e| e.to_string())?;
    let mut list: Vec<MonitorInfo> = monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| {
            let (position, size) = (monitor.position(), monitor.size());
            let name = monitor.name().cloned().unwrap_or_else(|| format!("画面 {}", index + 1));
            MonitorInfo {
                // モニターのまんなかの点から、録画の部品に渡す番号を調べる
                handle: platform::monitor_handle_at(
                    position.x + size.width as i32 / 2,
                    position.y + size.height as i32 / 2,
                ),
                primary: primary.as_ref() == Some(&name),
                name,
                x: position.x,
                y: position.y,
                width: size.width,
                height: size.height,
            }
        })
        .collect();
    list.sort_by_key(|monitor| (!monitor.primary, monitor.x, monitor.y));
    Ok(list)
}

/// 指定のモニター(見つからなければメイン)の大きさ。
fn monitor_size(app: &tauri::AppHandle, handle: Option<u64>) -> Result<(u32, u32), String> {
    let monitors = list_monitors(app.clone())?;
    monitors
        .iter()
        .find(|monitor| handle.is_some() && monitor.handle == handle)
        .or_else(|| monitors.iter().find(|monitor| monitor.primary))
        .or(monitors.first())
        .map(|monitor| (monitor.width, monitor.height))
        .ok_or_else(|| "モニターが見つかりません".into())
}

/// 「ビデオ」フォルダがあるドライブの空き容量。
#[derive(serde::Serialize)]
struct DiskSpace {
    free: u64,
    total: u64,
}

#[tauri::command(async)]
fn disk_space(app: tauri::AppHandle) -> Result<DiskSpace, String> {
    let folder = app.path().video_dir().map_err(|e| e.to_string())?;
    let _ = std::fs::create_dir_all(&folder);
    let (free, total) = platform::disk_space(&folder).ok_or("空き容量を調べられません")?;
    Ok(DiskSpace { free, total })
}

// ---------------------------------------------------------------- プレビュー

/// プレビューを始める。画像は "preview-frame" イベントで画面に届く(JPEG を base64 にした文字列)。
/// `monitor` は映すモニターの番号。None ならメインのモニター。
#[tauri::command(async)]
fn start_preview(app: tauri::AppHandle, state: State<'_, AppState>, monitor: Option<u64>) -> Result<(), String> {
    let mut slot = state.preview.lock().map_err(|e| e.to_string())?;
    if slot.as_ref().is_some_and(|(current, _)| *current == monitor) {
        return Ok(());
    }
    // 別のモニターを映していたら、先に止めてから作り直す
    slot.take();
    let preview = preview::Preview::start(monitor, move |jpeg| {
        let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
        let _ = app.emit("preview-frame", encoded);
    })?;
    *slot = Some((monitor, preview));
    Ok(())
}

/// プレビューを止める(画面を見ていない間は動かさない)。
#[tauri::command(async)]
fn stop_preview(state: State<'_, AppState>) -> Result<(), String> {
    state.preview.lock().map_err(|e| e.to_string())?.take();
    Ok(())
}

// -------------------------------------------------------------------- 録画

/// 画面から渡される録画の設定。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordSettings {
    /// 録る音。空なら音なし
    audio: Vec<AudioSource>,
    /// 音源ごとに別の音声トラックでも保存するか
    separate_tracks: bool,
    /// "off" / "test" / "device:カメラ名"
    camera: String,
    layout: CameraLayout,
    /// 画面のどこを録るか
    target: platform::Target,
    fps: u32,
    /// "low" / "mid" / "high"
    quality: String,
    /// 出力の高さの上限(720 や 1080)。null なら取り込んだ大きさのまま
    max_height: Option<u32>,
    show_cursor: bool,
    /// MP4 に保存するか
    save_file: bool,
    /// 配信先(ストリームキー込み)。配信しないなら null
    rtmp_url: Option<String>,
    /// リプレイ用に覚えておく秒数。使わないなら null
    replay_seconds: Option<u64>,
    /// 圧縮方式 "h264" / "h265"
    codec: Codec,
    /// 保存する形式 "mp4" / "mkv"
    container: Container,
    /// 音声だけを録るときの形式("mp3" など)。映像も録るなら null
    audio_only: Option<AudioFormat>,
}

/// 録画を始めた結果。画面に返す。
#[derive(serde::Serialize)]
struct Started {
    /// 保存先のパス(保存しないなら null)
    path: Option<String>,
    /// MP4 に入る音声トラックの呼び名(順番どおり)
    tracks: Vec<String>,
    /// 出力する映像の大きさ
    width: u32,
    height: u32,
    /// 音声だけの録音で、音源ごとに分けて保存しているファイル
    separate_files: Vec<String>,
}

/// 録画・配信・リプレイ待機の開始。画面(JavaScript)から invoke("start_recording", ...) で呼ばれる。
#[tauri::command(async)]
fn start_recording(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    settings: RecordSettings,
) -> Result<Started, String> {
    let mut slot = state.recorder.lock().map_err(|e| e.to_string())?;
    if slot.is_some() {
        return Err("すでに録画中です".into());
    }

    if let Some(url) = &settings.rtmp_url {
        if !url.starts_with("rtmp://") && !url.starts_with("rtmps://") {
            return Err("配信先は rtmp:// か rtmps:// で始まる URL にしてください".into());
        }
    }
    let camera = match settings.camera.as_str() {
        "off" => Camera::Off,
        "test" => Camera::TestPattern,
        other => match other.strip_prefix("device:") {
            Some(name) => Camera::Device(name.to_string()),
            None => return Err(format!("カメラの指定が不正です: {other}")),
        },
    };

    // 取り込む映像の大きさを調べて、出力の大きさとビットレートを決める
    // (音声だけのときは映像を録らないので、ウィンドウが見つからなくても気にしない)
    let audio_only = settings.audio_only.is_some();
    let source_size = match &settings.target {
        _ if audio_only => (1920, 1080),
        platform::Target::Screen { monitor } => monitor_size(&app, *monitor)?,
        platform::Target::Region { width, height, monitor, .. } => {
            let screen = monitor_size(&app, *monitor)?;
            ((*width).min(screen.0), (*height).min(screen.1))
        }
        platform::Target::Window { hwnd } => platform::list_windows()
            .into_iter()
            .find(|window| window.hwnd == *hwnd)
            .map(|window| (window.width, window.height))
            .ok_or("選んだウィンドウが見つかりません。一覧を更新して選び直してください")?,
    };
    let fps = if settings.fps > 30 { 60 } else { 30 };
    let out_size = editor::fit_height(source_size, settings.max_height);
    let mut kbps = bitrate_for(&settings.quality, out_size, fps, settings.codec);
    if settings.rtmp_url.is_some() {
        kbps = kbps.min(8_000); // 配信では回線に合わせて抑える
    }

    // 保存先: 「ビデオ」フォルダ / recording-年月日-時分秒.mp4(形式に合った拡張子)
    let extension = match settings.audio_only {
        Some(format) => format.extension(),
        None => settings.container.extension(),
    };
    let file = if settings.save_file {
        Some(new_video_path(&app, "recording", extension)?)
    } else {
        None
    };

    let options = Options {
        audio: settings.audio,
        separate_tracks: settings.separate_tracks,
        camera,
        layout: settings.layout,
        video: Video {
            capture: platform::Capture {
                target: settings.target,
                fps,
                show_cursor: settings.show_cursor,
            },
            kbps,
            out_size: Some(out_size),
            codec: settings.codec,
            container: settings.container,
        },
        file,
        // 音声だけのときは、配信とリプレイは使わない(どちらも映像が必要)
        rtmp_url: if audio_only { None } else { settings.rtmp_url },
        replay_seconds: if audio_only { None } else { settings.replay_seconds },
        audio_only: settings.audio_only,
    };
    let recorder = match Recorder::start(&options) {
        Ok(recorder) => recorder,
        Err(error) => {
            // 始められなかったときは、作りかけの空のファイルを残さない
            if let Some(file) = &options.file {
                let _ = std::fs::remove_file(file);
            }
            return Err(error);
        }
    };
    if let (Some(file), false) = (&options.file, audio_only) {
        write_track_names(file, recorder.tracks());
    }
    let started = Started {
        path: options.file.map(|path| path.to_string_lossy().into_owned()),
        tracks: recorder.tracks().to_vec(),
        width: out_size.0,
        height: out_size.1,
        separate_files: recorder.separate_files().iter().map(|path| path.to_string_lossy().into_owned()).collect(),
    };
    *slot = Some(recorder);
    Ok(started)
}

/// 録画中にワイプの位置と大きさを変える。
#[tauri::command(async)]
fn set_camera_layout(state: State<'_, AppState>, layout: CameraLayout) -> Result<(), String> {
    let slot = state.recorder.lock().map_err(|e| e.to_string())?;
    if let Some(recorder) = slot.as_ref() {
        recorder.set_camera_layout(layout);
    }
    Ok(())
}

/// 録画中に問題が起きていないか調べる。画面から 1 秒おきに呼ばれる。
/// 配信が切れた等のエラーがあれば、録画を片付けてエラーを返す。
#[tauri::command(async)]
fn check_recording(state: State<'_, AppState>) -> Result<(), String> {
    let mut slot = state.recorder.lock().map_err(|e| e.to_string())?;
    let error = slot.as_ref().and_then(|recorder| recorder.take_error());
    match error {
        Some(reason) => {
            if let Some(recorder) = slot.take() {
                recorder.abort();
            }
            Err(format!("エラーで停止しました: {reason}"))
        }
        None => Ok(()),
    }
}

/// 録画停止。保存したファイルのパスを返す(保存していなければ null)。
#[tauri::command(async)]
fn stop_recording(state: State<'_, AppState>) -> Result<Option<String>, String> {
    // take() で中身を取り出し、状態を None(録画していない)に戻す
    let recorder = state
        .recorder
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .ok_or("録画していません")?;
    let file = recorder.stop()?;
    Ok(file.map(|path| path.to_string_lossy().into_owned()))
}

// ----------------------------------------------------- リプレイ(クリップ)

/// 直前の数十秒を「ビデオ」フォルダに保存して、そのパスを返す。
/// 画面のボタンとショートカットキーの両方から使う。
fn save_replay_now(app: &tauri::AppHandle) -> Result<String, String> {
    let state = app.state::<AppState>();
    let slot = state.recorder.lock().map_err(|e| e.to_string())?;
    let recorder = slot.as_ref().ok_or("クリップを保存するには、先に録画かリプレイ待機を始めてください")?;
    let output = new_video_path(app, "replay", recorder.clip_extension())?;
    recorder.save_replay(&output)?;
    write_track_names(&output, recorder.tracks());
    Ok(output.to_string_lossy().into_owned())
}

/// 画面の「クリップ」ボタンから呼ばれる。
#[tauri::command(async)]
fn save_replay(app: tauri::AppHandle) -> Result<String, String> {
    save_replay_now(&app)
}

/// ショートカットキーで保存した結果。画面に "replay-result" イベントで知らせる。
#[derive(Clone, serde::Serialize)]
struct ReplayResult {
    path: Option<String>,
    error: Option<String>,
}

/// 直前を保存して、結果を画面に知らせる。ショートカットキーと通知領域のメニューから使う。
/// 保存に少し時間がかかるので、別のスレッドで行う。
fn save_replay_in_background(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let result = match save_replay_now(&app) {
            Ok(path) => ReplayResult { path: Some(path), error: None },
            Err(error) => ReplayResult { path: None, error: Some(error) },
        };
        let _ = app.emit("replay-result", result);
    });
}

// ------------------------------------------------- 画面の通知(オーバーレイ)

/// 通知を出した回数。「あとから出た通知があるのに、前の通知の時間切れで消してしまう」のを防ぐ。
static OVERLAY_TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 通知用のウィンドウを作る(最初は隠しておく)。
///
/// - いちばん手前に出す・枠なし・背景は透明・タスクバーに出さない
/// - クリックは下のアプリにそのまま通す・フォーカスを奪わない(ゲームの操作を邪魔しない)
/// - content_protected(true) で「画面の取り込みに映さない」。録画にもクリップにも入らない
fn create_overlay(app: &tauri::App) -> tauri::Result<()> {
    let window = tauri::WebviewWindowBuilder::new(app, "overlay", tauri::WebviewUrl::App("overlay.html".into()))
        .title("Rucoder overlay")
        .inner_size(460.0, 64.0)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .focusable(false)
        .visible(false)
        .content_protected(true)
        .build()?;
    window.set_ignore_cursor_events(true)?;
    Ok(())
}

/// ウィンドウを、操作の対象(フォーカス)を奪わずに表示する。
/// 普通の表示だと通知のウィンドウが操作の対象になり、ゲームのキー入力が効かなくなってしまう。
#[cfg(target_os = "windows")]
fn show_without_focus(window: &tauri::WebviewWindow) -> Result<(), String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE,
    };
    let handle = HWND(window.hwnd().map_err(|e| e.to_string())?.0 as _);
    unsafe {
        // 「アクティブにしないで表示」し、いちばん手前に置き直す
        let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(handle, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn show_without_focus(window: &tauri::WebviewWindow) -> Result<(), String> {
    window.show().map_err(|e| e.to_string())
}

/// 通知のウィンドウを隠す。表示と同じく Windows の機能を直接呼ぶ
/// (表示を Tauri を通さずに行ったので、隠すのも同じやり方に揃える)。
#[cfg(target_os = "windows")]
fn hide_overlay(window: &tauri::WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    if let Ok(handle) = window.hwnd() {
        unsafe {
            let _ = ShowWindow(HWND(handle.0 as _), SW_HIDE);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn hide_overlay(window: &tauri::WebviewWindow) {
    let _ = window.hide();
}

/// 画面の隅に、数秒だけ通知を出す。
/// - `text`: 表示する文
/// - `kind`: "start"(録画開始)/ "save"(保存)/ "clip"(クリップ)/ "error"(失敗)。丸の色が変わる
/// - `corner`: "top-right" / "top-left" / "bottom-right" / "bottom-left"。null なら右上
/// - `seconds`: 出しておく秒数。null なら 3 秒
/// - `monitor`: 出すモニターの名前(list_monitors の name)。null か見つからなければメイン
#[tauri::command]
fn show_overlay(
    app: tauri::AppHandle,
    text: String,
    kind: String,
    corner: Option<String>,
    seconds: Option<f64>,
    monitor: Option<String>,
) -> Result<(), String> {
    let window = app.get_webview_window("overlay").ok_or("通知のウィンドウがありません")?;
    let corner = corner.unwrap_or_else(|| "top-right".into());
    let monitors = window.available_monitors().unwrap_or_default();
    let target = match monitor.as_deref() {
        Some(wanted) => monitors.into_iter().find(|m| m.name().map(String::as_str) == Some(wanted)),
        None => None,
    }
    .or_else(|| window.primary_monitor().ok().flatten());
    // 位置は実際のピクセルで指定するので、余白には表示倍率(scale)を掛ける
    if let Some(monitor) = target {
        let scale = monitor.scale_factor();
        let (width, height) = window
            .outer_size()
            .map(|size| (size.width as i32, size.height as i32))
            .unwrap_or((460, 64));
        let margin = (24.0 * scale) as i32;
        // 下側はタスクバーに重ならないよう、余白を多めに取る
        let bottom_margin = (72.0 * scale) as i32;
        let (left, top) = (monitor.position().x, monitor.position().y);
        let (right, bottom) = (left + monitor.size().width as i32, top + monitor.size().height as i32);
        let x = if corner.ends_with("left") { left + margin } else { right - width - margin };
        let y = if corner.starts_with("bottom") { bottom - height - bottom_margin } else { top + margin };
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
    let shown_ms = (seconds.unwrap_or(3.0).clamp(1.0, 10.0) * 1000.0) as u64;
    let align = if corner.ends_with("left") { "left" } else { "right" };
    app.emit_to(
        "overlay",
        "overlay",
        serde_json::json!({ "text": text, "kind": kind, "ms": shown_ms, "align": align }),
    )
    .map_err(|e| e.to_string())?;
    show_without_focus(&window)?;

    // 指定の時間がたったら隠す(薄くなって消える分を少し足す)。
    // その間に次の通知が出ていたら、そちらの番に任せる
    let turn = OVERLAY_TURN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(shown_ms + 400));
        if OVERLAY_TURN.load(Ordering::SeqCst) == turn {
            hide_overlay(&window);
        }
    });
    Ok(())
}

// ------------------------------------------------------ ショートカットキー

/// ショートカットキーを登録し直す。
/// - `action`: "start"(録画を始める)/ "stop"(止めて保存)/ "clip"(クリップ保存)
/// - `shortcut`: "Control+Shift+F9" のような文字列。null か空なら、そのキーを外す
#[tauri::command]
fn set_shortcut(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    action: String,
    shortcut: Option<String>,
) -> Result<(), String> {
    let manager = app.global_shortcut();
    let mut shortcuts = state.shortcuts.lock().map_err(|e| e.to_string())?;

    let text = shortcut.unwrap_or_default();
    if text.trim().is_empty() {
        if let Some(old) = shortcuts.remove(&action) {
            let _ = manager.unregister(old);
        }
        return Ok(());
    }
    let new: Shortcut = text.parse().map_err(|_| format!("このキーは登録できません: {text}"))?;
    if shortcuts.get(&action) == Some(&new) {
        return Ok(());
    }
    if shortcuts.iter().any(|(other, key)| *other != action && *key == new) {
        return Err(format!("{text} は別の操作に使っています"));
    }
    // 先に新しいキーを登録し、成功してから古いキーを外す(失敗しても古いキーは残る)
    manager
        .register(new)
        .map_err(|_| format!("{text} は他のアプリが使っているため登録できません"))?;
    if let Some(old) = shortcuts.insert(action, new) {
        let _ = manager.unregister(old);
    }
    Ok(())
}

// ------------------------------------------------------------ 常駐の設定

/// PC の起動時に自動で開く設定になっているか。
#[tauri::command]
fn get_autostart(app: tauri::AppHandle) -> Result<bool, String> {
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

/// PC の起動時に自動で開くかどうかを切り替える。
#[tauri::command]
fn set_autostart(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let autolaunch = app.autolaunch();
    let result = if enabled { autolaunch.enable() } else { autolaunch.disable() };
    result.map_err(|e| e.to_string())
}

/// PC の起動時の自動起動で開かれたかどうか(そのときは --autostart が付く)。
fn launched_at_login() -> bool {
    std::env::args().any(|argument| argument == "--autostart")
}

/// ウィンドウを表示して手前に出す。
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        // 画面側に知らせて、プレビューを動かし直してもらう
        let _ = app.emit("window-shown", ());
    }
}

/// 録画中なら正しく終わらせてから、アプリを終了する。
fn quit(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    if let Ok(mut slot) = state.recorder.lock() {
        if let Some(recorder) = slot.take() {
            let _ = recorder.stop();
        }
    }
    app.exit(0);
}

// ------------------------------------------------------- 動画の一覧と編集

/// 一覧に出す動画ファイル 1 つ分。
#[derive(serde::Serialize)]
struct RecordingFile {
    path: String,
    name: String,
    /// "clip"(リプレイで保存したもの)/ "export"(書き出したもの)/ "recording" / "audio"(音声だけ)
    kind: &'static str,
    /// ファイルの大きさ(バイト)
    bytes: u64,
    /// 最後に変更された時刻(1970 年からのミリ秒)
    modified: u64,
    /// 音声トラックの呼び名(分かっていれば)
    tracks: Vec<String>,
}

/// 一覧に出す動画の拡張子と、音声の拡張子。
const VIDEO_EXTENSIONS: [&str; 2] = ["mp4", "mkv"];
const AUDIO_EXTENSIONS: [&str; 5] = ["mp3", "m4a", "wav", "flac", "opus"];

/// 「ビデオ」フォルダにある動画と音声を、新しい順に返す。
#[tauri::command(async)]
fn list_recordings(app: tauri::AppHandle) -> Result<Vec<RecordingFile>, String> {
    let folder = app.path().video_dir().map_err(|e| e.to_string())?;
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Ok(Vec::new()); // フォルダがまだないなら空
    };
    let mut files: Vec<RecordingFile> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
            path.is_file()
                && (VIDEO_EXTENSIONS.contains(&extension.as_str()) || AUDIO_EXTENSIONS.contains(&extension.as_str()))
        })
        .filter_map(|path| {
            let metadata = path.metadata().ok()?;
            let modified = metadata.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            let name = path.file_name()?.to_string_lossy().into_owned();
            let extension = path.extension()?.to_string_lossy().to_lowercase();
            let kind = if AUDIO_EXTENSIONS.contains(&extension.as_str()) {
                "audio"
            } else if name.contains("-cut") {
                "export"
            } else if name.starts_with("replay-") {
                "clip"
            } else {
                "recording"
            };
            Some(RecordingFile {
                tracks: read_track_names(&path),
                path: path.to_string_lossy().into_owned(),
                name,
                kind,
                bytes: metadata.len(),
                modified: modified.as_millis() as u64,
            })
        })
        .collect();
    files.sort_by(|a, b| b.modified.cmp(&a.modified));
    Ok(files)
}

/// 編集画面に出す、動画の音源の情報。
#[derive(serde::Serialize)]
struct AudioInfo {
    /// 音源の呼び名(音源の数だけ)
    names: Vec<String>,
    /// 音源ごとの波形。各区間の大きさ(0.0〜1.0)
    peaks: Vec<Vec<f32>>,
}

/// 動画の音源の名前と波形を調べる。
#[tauri::command(async)]
fn audio_info(app: tauri::AppHandle, path: String, buckets: usize) -> Result<AudioInfo, String> {
    let input = video_in_library(&app, &path)?;
    let peaks = editor::peaks(&input, buckets.clamp(20, 2000))?;

    // 名前は、録画時に書いた一覧から取る。1 本目(ミックス)は音源ではないので飛ばす
    let saved = read_track_names(&input);
    let sources: Vec<String> = if saved.len() >= 2 { saved[1..].to_vec() } else { saved };
    let names = (0..peaks.len())
        .map(|index| sources.get(index).cloned().unwrap_or_else(|| format!("音声 {}", index + 1)))
        .collect();
    Ok(AudioInfo { names, peaks })
}

/// 編集画面のプレビュー用に、音源ごとの音を別々の音声ファイルに取り出す。
/// ファイルは一時フォルダに置き、次に別の動画を開いたときに消す。
#[tauri::command(async)]
fn preview_tracks(app: tauri::AppHandle, path: String) -> Result<Vec<String>, String> {
    let input = video_in_library(&app, &path)?;
    let folder = std::env::temp_dir().join("rucoder-preview");
    let files = editor::split_tracks(&input, &folder)?;
    Ok(files.iter().map(|file| file.to_string_lossy().into_owned()).collect())
}

/// 画面で再生できない動画(H.265 など)のプレビュー用に、軽い H.264 の動画を作ってそのパスを返す。
#[tauri::command(async)]
fn preview_video(app: tauri::AppHandle, path: String) -> Result<String, String> {
    let input = video_in_library(&app, &path)?;
    let folder = std::env::temp_dir().join("rucoder-preview-video");
    Ok(editor::preview_video(&input, &folder)?.to_string_lossy().into_owned())
}

/// 一覧のサムネイル(JPEG)を作ってそのパスを返す。画面で再生できない動画に使う。
#[tauri::command(async)]
fn video_thumbnail(app: tauri::AppHandle, path: String) -> Result<String, String> {
    let input = video_in_library(&app, &path)?;
    let folder = std::env::temp_dir().join("rucoder-thumbs");
    Ok(editor::video_thumbnail(&input, &folder)?.to_string_lossy().into_owned())
}

/// 書き出し先のファイル名を決める。「元の名前-cut.mp4」、すでにあれば「-cut-2」…
fn cut_output_path(input: &Path) -> PathBuf {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    let mut output = input.with_file_name(format!("{stem}-cut.mp4"));
    let mut number = 2;
    while output.exists() {
        output = input.with_file_name(format!("{stem}-cut-{number}.mp4"));
        number += 1;
    }
    output
}

/// 書き出した結果。画面に返す。
#[derive(serde::Serialize)]
struct ExportResult {
    path: String,
    bytes: u64,
    width: u32,
    height: u32,
}

/// 動画の一部を切り出し、音を調整して書き出す。終わるまで戻らない。
/// 進み具合は "export-progress" というイベントで画面に送る(0.0〜1.0)。
/// - `tracks`: 音源ごとの音量と消音
/// - `target_bytes`: ファイルの大きさの上限。上限なしなら null
#[tauri::command(async)]
fn export_video(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
    start_ms: u64,
    end_ms: u64,
    tracks: Vec<editor::TrackSetting>,
    target_bytes: Option<u64>,
) -> Result<ExportResult, String> {
    let input = video_in_library(&app, &path)?;

    // swap は「true にして、直前の値を返す」。直前が true なら、すでに書き出し中
    if state.exporting.swap(true, Ordering::SeqCst) {
        return Err("すでに書き出し中です".into());
    }
    state.cancel_export.store(false, Ordering::SeqCst);

    let output = cut_output_path(&input);
    let options = editor::ExportOptions { start_ms, end_ms, tracks, target_bytes };
    let result = editor::export(&input, &output, &options, &state.cancel_export, |progress| {
        let _ = app.emit("export-progress", progress);
    });
    state.exporting.store(false, Ordering::SeqCst);

    result.map(|exported| ExportResult {
        path: output.to_string_lossy().into_owned(),
        bytes: exported.bytes,
        width: exported.width,
        height: exported.height,
    })
}

/// 書き出しを中止する。
#[tauri::command]
fn cancel_export(state: State<'_, AppState>) {
    state.cancel_export.store(true, Ordering::SeqCst);
}

/// 動画を Discord に送る。`webhook` は送り先のウェブフック URL。
#[tauri::command(async)]
fn send_to_discord(
    app: tauri::AppHandle,
    webhook: String,
    path: String,
    message: String,
) -> Result<(), String> {
    let file = video_in_library(&app, &path)?;
    if !share::is_discord_webhook(webhook.trim()) {
        return Err("Discord のウェブフック URL(https://discord.com/api/webhooks/ で始まるもの)を設定してください".into());
    }
    share::upload(webhook.trim(), &file, &message)
}

/// 配布版では、GStreamer の部品をアプリと同じフォルダに同梱している。
/// 同梱の部品があれば、PC に入っている GStreamer ではなく、そちらを使うように設定する。
/// (開発中は同梱フォルダがないので、何もしない = PC に入っている GStreamer を使う)
fn use_bundled_gstreamer() {
    let Some(folder) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) else {
        return;
    };
    let bundled = folder.join("gstreamer");
    if !bundled.join("plugins").is_dir() {
        return;
    }
    // 環境変数で、GStreamer に「部品はここから読む」と伝える
    std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", bundled.join("plugins"));
    std::env::remove_var("GST_PLUGIN_PATH_1_0");
    std::env::remove_var("GST_PLUGIN_PATH");
    // 部品を調べる補助プログラム。本体と同じフォルダに置いてある
    std::env::set_var("GST_PLUGIN_SCANNER_1_0", folder.join("gst-plugin-scanner.exe"));
    // 通信の暗号化(rtmps や https)に使う部品
    std::env::set_var("GIO_MODULE_DIR", bundled.join("gio"));
    // 部品の一覧の控え(次回の起動を速くするためのもの)は、書き込める場所に置く
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let cache = PathBuf::from(local).join("Rucoder");
        let _ = std::fs::create_dir_all(&cache);
        std::env::set_var("GST_REGISTRY_1_0", cache.join("gstreamer-registry.bin"));
    }
}

fn main() {
    use_bundled_gstreamer();
    gst::init().expect("GStreamer を初期化できません。インストールされているか確認してください");

    let mut builder = tauri::Builder::default();
    // 二重起動を防ぐ。すでに動いているときにもう一度開かれたら、動いているほうの画面を出す。
    // (× で閉じても通知領域に残るので、これがないと開くたびにアプリが増えてしまう)
    // 環境変数 RUCODER_ALLOW_SECOND があるときだけは、テスト用に 2 つ目の起動を許す
    if std::env::var_os("RUCODER_ALLOW_SECOND").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _arguments, _folder| {
            show_main_window(app);
        }));
    }
    builder
        // 登録したショートカットキーが押されたときの処理。
        // 他のアプリ(ゲームなど)を操作している最中でも効く。
        // どのキーにするかは、画面から set_shortcut で登録される
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    // 押されたキーが、どの操作に割り当てられているかを調べる
                    let state = app.state::<AppState>();
                    let action = state.shortcuts.lock().ok().and_then(|shortcuts| {
                        shortcuts.iter().find(|(_, key)| *key == shortcut).map(|(name, _)| name.clone())
                    });
                    match action.as_deref() {
                        // クリップ保存は、ここ(Rust 側)でそのまま実行する
                        Some("clip") => save_replay_in_background(app.clone()),
                        // 録画の開始と停止は設定が画面側にあるので、画面に知らせて任せる
                        Some(other) => {
                            let _ = app.emit("hotkey", other.to_string());
                        }
                        None => {}
                    }
                })
                .build(),
        )
        // PC の起動時に自動で開く機能。自動起動のときは --autostart を付けて起動される
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .setup(|app| {
            // 通知領域(タスクバー右下)のアイコンとメニュー
            let show = MenuItem::with_id(app, "show", "開く", true, None::<&str>)?;
            let clip = MenuItem::with_id(app, "clip", "直前をクリップ", true, None::<&str>)?;
            let exit = MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &clip, &exit])?;
            let mut tray = TrayIconBuilder::new()
                .tooltip("Rucoder")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => show_main_window(app),
                    "clip" => save_replay_in_background(app.clone()),
                    "quit" => quit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    // アイコンを左クリックしたらウィンドウを出す
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            create_overlay(app)?;

            // 自動起動のときはウィンドウを出さず、通知領域だけで動き始める
            if !launched_at_login() {
                show_main_window(app.handle());
            }
            Ok(())
        })
        // ウィンドウの × を押しても終了せず、隠すだけにする(終了は通知領域のメニューから)
        .on_window_event(|window, event| {
            // 通知用のウィンドウは対象外(メインのウィンドウだけ)
            if window.label() != "main" {
                return;
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
                // 見えていない間はプレビューを止める(画面の取り込みを無駄に続けない)
                use tauri::Manager as _;
                if let Ok(mut preview) = window.state::<AppState>().preview.lock() {
                    preview.take();
                }
                let _ = window.emit("window-hidden", ());
            }
        })
        .manage(AppState {
            recorder: Mutex::new(None),
            preview: Mutex::new(None),
            exporting: AtomicBool::new(false),
            cancel_export: AtomicBool::new(false),
            shortcuts: Mutex::new(HashMap::new()),
        })
        .invoke_handler(tauri::generate_handler![
            capabilities,
            list_cameras,
            list_windows,
            list_audio_apps,
            list_monitors,
            set_encoder,
            preview_video,
            video_thumbnail,
            disk_space,
            list_microphones,
            screen_size,
            start_preview,
            stop_preview,
            start_recording,
            set_camera_layout,
            check_recording,
            stop_recording,
            save_replay,
            set_shortcut,
            get_autostart,
            set_autostart,
            list_recordings,
            audio_info,
            preview_tracks,
            show_overlay,
            export_video,
            cancel_export,
            send_to_discord
        ])
        .run(tauri::generate_context!())
        .expect("アプリを起動できません");
}
