//! OS ごとに違う部分(画面と音声の取り込み方)をここに集める。
//!
//! `#[cfg(target_os = "...")]` は「その OS 向けにビルドするときだけ有効」という印。
//! 同じ名前の関数を OS ごとに用意しておくと、呼ぶ側は OS を気にしなくて済む。

use serde::{Deserialize, Serialize};

/// 画面のどこを録るか。
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Target {
    /// 画面全体。monitor はモニターの番号(Windows の HMONITOR)。None ならメインのモニター
    Screen {
        #[serde(default)]
        monitor: Option<u64>,
    },
    /// ウィンドウ 1 つ(hwnd は Windows がウィンドウに付ける番号)
    Window { hwnd: u64 },
    /// 画面の一部(左上の位置と大きさ。単位は、そのモニターの左上を 0 としたピクセル)
    Region {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        #[serde(default)]
        monitor: Option<u64>,
    },
}

/// 画面の取り込み設定。
#[derive(Clone)]
pub struct Capture {
    pub target: Target,
    /// 1 秒あたりのコマ数
    pub fps: u32,
    pub show_cursor: bool,
}

/// 画面の取り込み方。
pub struct ScreenSource {
    /// パイプラインに書く記述。指定のコマ数の映像が出てくるところまで
    pub description: String,
    /// 録画が終わるまで持ち続ける必要があるもの(Linux の画面共有の許可など)。
    /// 中身は使わず、Recorder が持っているだけでよい
    pub guard: Option<Box<dyn std::any::Any + Send>>,
}

/// 画面の一覧やウィンドウ選びに出す、開いているウィンドウ 1 つ分。
#[derive(Serialize)]
pub struct AppWindow {
    /// ウィンドウの番号。ウィンドウ単位の録画に使う
    pub hwnd: u64,
    /// プロセス ID(OS がアプリに付ける番号)。アプリごとの録音に使う
    pub pid: u32,
    /// 実行ファイルの名前(例: Discord.exe)
    pub name: String,
    /// ウィンドウのタイトル
    pub title: String,
    /// ウィンドウの中身の大きさ
    pub width: u32,
    pub height: u32,
}

/// 音を録る対象として選べるアプリ 1 つ分。
#[derive(Serialize)]
pub struct AudioApp {
    /// 実行ファイルの名前(例: Discord.exe)
    pub name: String,
    /// ウィンドウのタイトル。ウィンドウを出していないアプリでは空
    pub title: String,
    /// 録音の対象にするプロセス ID。子プロセスの音も一緒に録れるので、親だけを入れる
    pub pids: Vec<u32>,
}

/// マイクなど、音を取り込む機器 1 つ分。
#[derive(Serialize)]
pub struct Microphone {
    /// 機器を指定するための ID
    pub id: String,
    pub name: String,
}

// ---------------------------------------------------------------- Windows

#[cfg(target_os = "windows")]
pub fn screen_source(capture: &Capture) -> Result<ScreenSource, String> {
    let mut description = format!("d3d11screencapturesrc show-cursor={}", capture.show_cursor);
    // どのモニターを録るか。指定がなければメインのモニター
    if let Target::Screen { monitor: Some(handle) } | Target::Region { monitor: Some(handle), .. } = &capture.target {
        description.push_str(&format!(" monitor-handle={handle}"));
    }
    match &capture.target {
        Target::Screen { .. } => {}
        // ウィンドウ単位の録画。他のウィンドウが上に重なっても映り込まない
        Target::Window { hwnd } => {
            // window-capture-mode=client は「枠や影を除いた、中身の部分だけ」を録る指定
            description.push_str(&format!(" window-handle={hwnd} capture-api=wgc window-capture-mode=client"));
        }
        // 範囲は偶数に丸める(H.264 は奇数の大きさを扱えない)
        Target::Region { x, y, width, height, .. } => {
            description.push_str(&format!(
                " crop-x={x} crop-y={y} crop-width={} crop-height={}",
                (width & !1).max(2),
                (height & !1).max(2)
            ));
        }
    }
    description.push_str(&format!(" ! video/x-raw,framerate={}/1", capture.fps));
    Ok(ScreenSource { description, guard: None })
}

/// PC から鳴っている音の取り込み方。その OS で未対応なら None。
#[cfg(target_os = "windows")]
pub fn system_audio_source() -> Option<&'static str> {
    Some("wasapi2src loopback=true")
}

/// 「PC の音すべて」から、指定したアプリ(とその子プロセス)の音だけを除いた取り込み方。
/// チャットのアプリを別の音源として録るときに、同じ音が二重に入らないようにするために使う。
/// この方法で除けるアプリは 1 つだけ(Windows の機能の制限)。2 つ以上のときは system_audio_pids_except を使う。
#[cfg(target_os = "windows")]
pub fn system_audio_source_without(pid: u32) -> Option<String> {
    Some(format!(
        "wasapi2src loopback=true loopback-mode=exclude-process-tree loopback-target-pid={pid}"
    ))
}

#[cfg(not(target_os = "windows"))]
pub fn system_audio_source_without(_pid: u32) -> Option<String> {
    None
}

/// マイクの取り込み方。`device` を渡すとその機器、None なら既定の機器。
#[cfg(target_os = "windows")]
pub fn microphone_source(device: Option<&str>) -> String {
    match device {
        // 機器の ID は { } や \ を含むので、引用符で囲む
        Some(id) => format!("wasapi2src device=\"{}\"", id.replace('\\', "\\\\").replace('"', "")),
        None => "wasapi2src".to_string(),
    }
}

/// 指定したアプリ(とそこから起動された子プロセス)の音だけを録る取り込み方。
#[cfg(target_os = "windows")]
pub fn app_audio_source(pid: u32) -> Option<String> {
    Some(format!(
        "wasapi2src loopback=true loopback-mode=include-process-tree loopback-target-pid={pid}"
    ))
}

/// 画面上の 1 点を含むモニターの番号(HMONITOR)。録画の部品にモニターを伝えるのに使う。
#[cfg(target_os = "windows")]
pub fn monitor_handle_at(x: i32, y: i32) -> Option<u64> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
    let handle = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    (!handle.is_invalid()).then_some(handle.0 as usize as u64)
}

#[cfg(not(target_os = "windows"))]
pub fn monitor_handle_at(_x: i32, _y: i32) -> Option<u64> {
    None
}

/// フォルダがあるドライブの (空き容量, 全体の容量) をバイトで返す。
#[cfg(target_os = "windows")]
pub fn disk_space(folder: &std::path::Path) -> Option<(u64, u64)> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let (mut free, mut total) = (0u64, 0u64);
    // free には「このユーザーが使える空き」が入る(ディスク全体の空きより少ないことがある)
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder.as_os_str()), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((free, total))
}

#[cfg(unix)]
pub fn disk_space(folder: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut info) } != 0 {
        return None;
    }
    let unit = info.f_frsize as u64;
    Some((info.f_bavail as u64 * unit, info.f_blocks as u64 * unit))
}

/// この OS で、ウィンドウ単位や範囲指定の録画ができるか。
#[cfg(target_os = "windows")]
pub fn partial_capture_supported() -> bool {
    true
}

/// この OS で、録画前のプレビューを出せるか。
#[cfg(target_os = "windows")]
pub fn preview_supported() -> bool {
    true
}

/// つながっているマイクの一覧。
#[cfg(target_os = "windows")]
pub fn list_microphones() -> Vec<Microphone> {
    use gstreamer as gst;
    use gstreamer::prelude::*;

    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let mut microphones = Vec::new();
    for device in monitor.devices().iter() {
        // 機器から取り込み部品を作ってみて、設定を読む
        let Ok(element) = device.create_element(None) else {
            continue;
        };
        // 録音に使っている部品(wasapi2src)で扱える機器だけを対象にする。
        // 別の仕組み(ASIO など)の機器は、設定項目が違うので飛ばす
        let is_wasapi = element.factory().is_some_and(|factory| factory.name() == "wasapi2src");
        if !is_wasapi {
            continue;
        }
        // loopback が true のものはスピーカー側(PC の音)なので、マイクではない
        if element.property::<bool>("loopback") {
            continue;
        }
        let name = device.display_name().to_string();
        // 「既定の機器」は「指定しない」と同じなので一覧には入れない
        if name.starts_with("Default ") {
            continue;
        }
        if let Some(id) = element.property::<Option<String>>("device") {
            microphones.push(Microphone { id, name });
        }
    }
    monitor.stop();
    microphones
}

/// ウィンドウを開いているアプリの一覧を返す。
///
/// Windows の機能(Win32 API)を直接呼ぶので `unsafe` が必要になる。
/// unsafe は「ここは Rust の安全チェックの外なので、人間が正しさを保証する」という印。
#[cfg(target_os = "windows")]
pub fn list_windows() -> Vec<AppWindow> {
    use windows::core::{BOOL, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible,
    };

    /// 実行ファイルの名前を調べる。
    fn process_name(pid: u32) -> Option<String> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            let result = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            );
            let _ = CloseHandle(handle);
            result.ok()?;
            let path = String::from_utf16_lossy(&buffer[..length as usize]);
            Some(path.rsplit(['\\', '/']).next()?.to_string())
        }
    }

    /// ウィンドウ 1 つごとに Windows から呼ばれる関数。見つけたものを一覧に足す。
    unsafe extern "system" fn on_window(window: HWND, param: LPARAM) -> BOOL {
        // param には、下で渡した一覧(Vec)の場所が入っている
        let windows = unsafe { &mut *(param.0 as *mut Vec<AppWindow>) };
        let mut title = [0u16; 256];
        let length = unsafe { GetWindowTextW(window, &mut title) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        let mut rect = RECT::default();
        let _ = unsafe { GetClientRect(window, &mut rect) };
        let (width, height) = ((rect.right - rect.left).max(0) as u32, (rect.bottom - rect.top).max(0) as u32);

        let visible = unsafe { IsWindowVisible(window) }.as_bool();
        let minimized = unsafe { IsIconic(window) }.as_bool();
        // 「隠されている」ウィンドウ(裏で待機している設定アプリなど)は、録画も録音もできないので外す。
        // Windows に「このウィンドウは隠されているか」を問い合わせ、答えを cloaked に受け取る
        let mut cloaked = 0u32;
        let _ = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        // 見えていて、タイトルがあり、自分自身ではなく、ある程度の大きさがあるものだけ
        if visible && !minimized && cloaked == 0 && length > 0 && pid != std::process::id() && width >= 64 && height >= 64 {
            if let Some(name) = process_name(pid) {
                windows.push(AppWindow {
                    hwnd: window.0 as usize as u64,
                    pid,
                    name,
                    title: String::from_utf16_lossy(&title[..length as usize]),
                    width,
                    height,
                });
            }
        }
        true.into() // true を返すと、次のウィンドウに進む
    }

    let mut windows: Vec<AppWindow> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(on_window), LPARAM(&mut windows as *mut _ as isize));
    }
    windows.sort_by_key(|window| window.name.to_lowercase());
    windows
}

/// 動いているプロセス 1 つ分: (プロセス ID, 親のプロセス ID, 実行ファイルの名前)
#[cfg(target_os = "windows")]
type Process = (u32, u32, String);

/// 動いているすべてのプロセスを調べる。
#[cfg(target_os = "windows")]
fn processes() -> Vec<Process> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut found = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            // 名前は 0 で終わる文字の並びなので、0 の手前までを取り出す
            let length = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
            found.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    found
}

/// 音の出口(スピーカーやヘッドホン)に音を出す準備をしているプロセスの ID を調べる。
/// Windows の「音量ミキサー」に並ぶアプリと同じもの。
#[cfg(target_os = "windows")]
fn sound_pids() -> windows::core::Result<Vec<u32>> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    let mut pids = Vec::new();
    unsafe {
        // Windows の音の機能(COM という仕組み)を、このスレッドで使えるようにする
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for index in 0..devices.GetCount()? {
            // 機器 1 つが調べられなくても、ほかの機器は調べる
            let Ok(device) = devices.Item(index) else { continue };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            for number in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(number) else { continue };
                let Ok(session) = session.cast::<IAudioSessionControl2>() else { continue };
                if let Ok(pid) = session.GetProcessId() {
                    pids.push(pid);
                }
            }
        }
    }
    Ok(pids)
}

/// 「PC の音すべて」から 2 つ以上のアプリを除いて録るときに、代わりに 1 つずつ録るプロセスの一覧。
///
/// Windows の機能で「PC の音から除く」ことができるのは 1 つのアプリだけなので、
/// 2 つ以上を除くときは逆に「音量ミキサーに並ぶアプリのうち、除くもの以外を 1 つずつ録って混ぜる」。
/// - `excluded`: 除くアプリのプロセス ID(個別に録っているアプリ)
/// - `already`: すでに録っているプロセス ID(録画中に、あとから鳴り始めたアプリを足すときに使う)
///
/// 録るときは子プロセスの音もまとめて録るので、親と子の両方は返さない(音が二重になるため)。
#[cfg(target_os = "windows")]
pub fn system_audio_pids_except(excluded: &[u32], already: &[u32]) -> Vec<u32> {
    let processes = processes();
    let parent_of = |pid: u32| processes.iter().find(|process| process.0 == pid).map(|process| process.1);
    // 親、そのまた親…とたどった一覧。番号の使い回しで堂々巡りしないよう、32 段までにする
    let ancestors = |pid: u32| {
        let mut list = Vec::new();
        let mut current = pid;
        for _ in 0..32 {
            match parent_of(current) {
                Some(parent) if parent != 0 && parent != current && !list.contains(&parent) => {
                    list.push(parent);
                    current = parent;
                }
                _ => break,
            }
        }
        list
    };
    // pid が roots のどれか自身か、その子孫なら true
    let inside = |pid: u32, roots: &[u32]| roots.contains(&pid) || ancestors(pid).iter().any(|a| roots.contains(a));

    // このアプリ自身(編集画面のプレビューの音など)も除く
    let mut skip = excluded.to_vec();
    skip.push(std::process::id());

    let mut pids = sound_pids().unwrap_or_default();
    pids.sort_unstable();
    pids.dedup();
    pids.retain(|&pid| pid != 0 && !inside(pid, &skip) && !inside(pid, already));
    // 除くアプリの親(explorer.exe など)を録ると、子である除くアプリの音まで入ってしまうので録らない
    pids.retain(|&pid| !excluded.iter().any(|&other| ancestors(other).contains(&pid)));
    // 親と子の両方が並んでいたら、親だけを録る
    let all = pids.clone();
    pids.retain(|&pid| !ancestors(pid).iter().any(|a| all.contains(a)));
    pids
}

#[cfg(not(target_os = "windows"))]
pub fn system_audio_pids_except(_excluded: &[u32], _already: &[u32]) -> Vec<u32> {
    Vec::new()
}

/// 音を録る対象として選べるアプリの一覧を返す。
///
/// 「ウィンドウを開いているアプリ」に加えて、「いま音を出す準備ができているアプリ」も入れる。
/// Discord のように通知領域にしまってあるアプリは、ウィンドウがないので後者で見つける。
#[cfg(target_os = "windows")]
pub fn list_audio_apps() -> Vec<AudioApp> {
    let processes = processes();
    let windows = list_windows();
    let sound = sound_pids().unwrap_or_default();
    let me = std::process::id();
    let name_of = |pid: u32| processes.iter().find(|process| process.0 == pid).map(|process| process.2.to_lowercase());

    // Windows 自身の部品や、ほかのアプリの裏方として動くものは、選んでも意味がないので隠す
    const HIDDEN: &[&str] = &[
        "applicationframehost.exe", "audiodg.exe", "conhost.exe", "dwm.exe", "explorer.exe",
        "lockapp.exe", "nvcontainer.exe", "nvidia overlay.exe", "rucoder.exe", "runtimebroker.exe",
        "searchapp.exe", "searchhost.exe", "shellexperiencehost.exe", "startmenuexperiencehost.exe",
        "svchost.exe", "systemsettings.exe", "taskmgr.exe", "textinputhost.exe",
    ];
    let hidden = |name: &str| {
        HIDDEN.contains(&name)
            || name.contains("webview")
            || name.contains("crashpad")
            || ["svc.exe", "service.exe", "helper.exe"].iter().any(|ending| name.ends_with(ending))
    };

    // 候補にするアプリの名前(小文字): ウィンドウを開いているもの + 音を出す準備があるもの
    let mut names: Vec<String> = windows.iter().map(|window| window.name.to_lowercase()).collect();
    names.extend(sound.iter().filter(|&&pid| pid != 0 && pid != me).filter_map(|&pid| name_of(pid)));
    names.retain(|name| !hidden(name));
    names.sort();
    names.dedup();

    let mut apps = Vec::new();
    for lower in names {
        // 同じ名前のプロセスのうち、親が同じ名前でないもの(いちばん上の親)だけを選ぶ。
        // 録音は子プロセスの音も含めて録るので、親と子の両方を選ぶと音が二重になる
        let mine: Vec<&Process> = processes.iter().filter(|process| process.2.to_lowercase() == lower).collect();
        let pids: Vec<u32> = mine
            .iter()
            .filter(|process| process.0 != me && name_of(process.1).as_deref() != Some(lower.as_str()))
            .map(|process| process.0)
            .collect();
        let Some(first) = mine.first() else { continue };
        if pids.is_empty() {
            continue;
        }
        let title = windows
            .iter()
            .find(|window| window.name.to_lowercase() == lower)
            .map(|window| window.title.clone())
            .unwrap_or_default();
        apps.push(AudioApp { name: first.2.clone(), title, pids });
    }
    apps
}

// ------------------------------------------------------------------ macOS

/// 初回は「画面収録」の許可を求められる(システム設定 > プライバシーとセキュリティ)。
/// ウィンドウ単位と範囲指定は未対応で、画面全体を録る。
#[cfg(target_os = "macos")]
pub fn screen_source(capture: &Capture) -> Result<ScreenSource, String> {
    Ok(ScreenSource {
        description: format!(
            "avfvideosrc capture-screen=true capture-screen-cursor={} ! video/x-raw,framerate={}/1",
            capture.show_cursor, capture.fps
        ),
        guard: None,
    })
}

/// macOS は PC の音を取り込む標準の仕組みがないので、今は未対応。
#[cfg(target_os = "macos")]
pub fn system_audio_source() -> Option<&'static str> {
    None
}

#[cfg(target_os = "macos")]
pub fn microphone_source(_device: Option<&str>) -> String {
    "osxaudiosrc".to_string()
}

// ------------------------------------------------------------------ Linux

/// Linux は画面の仕組みが 2 種類ある。
/// - Wayland(今の Ubuntu の標準): 利用者に許可ダイアログを出して PipeWire から受け取る
/// - X11(古い仕組み): そのまま画面を読める
/// ウィンドウ単位と範囲指定は未対応で、画面全体(Wayland では選んだ画面)を録る。
#[cfg(target_os = "linux")]
pub fn screen_source(capture: &Capture) -> Result<ScreenSource, String> {
    if is_wayland() {
        let cast = crate::portal::ScreenCast::request()?;
        Ok(ScreenSource {
            description: format!(
                "pipewiresrc fd={fd} path={node} do-timestamp=true keepalive-time=1000 \
                 ! videoconvert ! videorate ! video/x-raw,framerate={fps}/1",
                fd = cast.fd(),
                node = cast.node_id(),
                fps = capture.fps
            ),
            guard: Some(Box::new(cast)),
        })
    } else {
        Ok(ScreenSource {
            description: format!(
                "ximagesrc use-damage=false show-pointer={} ! video/x-raw,framerate={}/1",
                capture.show_cursor, capture.fps
            ),
            guard: None,
        })
    }
}

#[cfg(target_os = "linux")]
fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland")
}

/// 「いま音を出しているスピーカー」の音を横から録る(モニターと呼ばれる)。
#[cfg(target_os = "linux")]
pub fn system_audio_source() -> Option<&'static str> {
    Some("pulsesrc device=@DEFAULT_MONITOR@")
}

#[cfg(target_os = "linux")]
pub fn microphone_source(_device: Option<&str>) -> String {
    "pulsesrc".to_string()
}

/// Wayland ではプレビューのたびに許可ダイアログが出てしまうので、X11 のときだけ。
#[cfg(target_os = "linux")]
pub fn preview_supported() -> bool {
    !is_wayland()
}

// ------------------------------------------- Windows 以外で未対応のもの

#[cfg(not(target_os = "windows"))]
pub fn app_audio_source(_pid: u32) -> Option<String> {
    None
}

#[cfg(not(target_os = "windows"))]
pub fn partial_capture_supported() -> bool {
    false
}

#[cfg(target_os = "macos")]
pub fn preview_supported() -> bool {
    true
}

#[cfg(not(target_os = "windows"))]
pub fn list_microphones() -> Vec<Microphone> {
    Vec::new()
}

#[cfg(not(target_os = "windows"))]
pub fn list_windows() -> Vec<AppWindow> {
    Vec::new()
}

#[cfg(not(target_os = "windows"))]
pub fn list_audio_apps() -> Vec<AudioApp> {
    Vec::new()
}

#[cfg(test)]
mod audio_app_tests {
    /// 選べるアプリの一覧が取れて、どのアプリにも録音先のプロセスがあること。
    #[test]
    #[cfg(target_os = "windows")]
    fn lists_audio_apps() {
        let apps = super::list_audio_apps();
        for app in &apps {
            println!("app {} | {:?} | {:?}", app.name, app.title, app.pids);
            assert!(!app.pids.is_empty());
        }
        assert!(!apps.is_empty());
    }
}
