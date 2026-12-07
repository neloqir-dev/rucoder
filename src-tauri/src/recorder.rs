//! 録画の本体。GStreamer の「パイプライン」を組み立てて動かす。
//!
//! パイプラインは「部品(エレメント)を `!` でつないだ流れ作業」と考えるとよい。
//!   画面を取り込む → (カメラを重ねる) → H.264 に圧縮 → MP4 に詰める → ファイルに書く

use crate::platform;
use crate::replay::ReplayBuffer;
use gstreamer as gst;
use gstreamer::prelude::*;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

/// カメラ映像をどこから取るか。
pub enum Camera {
    /// カメラを使わない
    Off,
    /// 動くボールのテスト映像(カメラがない PC での確認用)
    TestPattern,
    /// 実際のカメラ。中身はデバイス名
    Device(String),
}

/// ワイプの位置と大きさ。録画する映像の幅・高さを 1 としたときの割合で表す。
/// UI から JSON で渡される。
#[derive(Clone, Copy, Deserialize)]
pub struct CameraLayout {
    /// 左端の位置(0 が左、1 が右)
    pub x: f64,
    /// 上端の位置(0 が上、1 が下)
    pub y: f64,
    /// 横幅(映像の幅に対する割合)。縦はカメラの縦横比から決まる
    pub width: f64,
}

/// 録る音 1 つ分。MP4 の音声トラック 1 本になる。
#[derive(Clone, Deserialize)]
pub struct AudioSource {
    /// トラックの呼び名(「ゲーム音」「チャット音」など)
    pub label: String,
    /// "system"(PC の音すべて)/ "app"(選んだアプリ)/ "mic"(マイク)
    pub kind: String,
    /// kind が "app" のときのプロセス ID。複数あれば 1 本にまとめる
    #[serde(default)]
    pub pids: Vec<u32>,
    /// kind が "mic" のときの機器 ID。None なら既定のマイク
    #[serde(default)]
    pub device: Option<String>,
}

/// 映像の圧縮方式。画面から "h264" / "h265" で渡される。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    /// どこでも再生できる標準の方式
    H264,
    /// 同じ画質なら H.264 の半分ほどの大きさになる新しい方式(HEVC)
    H265,
}

impl Codec {
    /// 圧縮したデータを整える部品(パーサー)の名前。
    pub fn parser(self) -> &'static str {
        match self {
            Codec::H264 => "h264parse",
            Codec::H265 => "h265parse",
        }
    }

    /// 圧縮したデータの種類の名前(GStreamer の caps の名前)。
    pub fn caps_name(self) -> &'static str {
        match self {
            Codec::H264 => "video/x-h264",
            Codec::H265 => "video/x-h265",
        }
    }
}

/// 動画の入れ物(コンテナ)。画面から "mp4" / "mkv" で渡される。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    /// いちばん多くのアプリやサイトで使える形式
    Mp4,
    /// 録画中に PC が落ちても、それまでの分が残る形式(Matroska)
    Mkv,
}

impl Container {
    /// 映像と音声を 1 つのファイルに詰める部品(マルチプレクサー)の名前。
    pub fn muxer(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4mux",
            Container::Mkv => "matroskamux",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
        }
    }
}

/// 音声だけを録るときの形式。画面から "mp3" などで渡される。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    /// どこでも再生できる圧縮形式
    Mp3,
    /// AAC(MP3 より少し高音質)
    M4a,
    /// 圧縮しない形式。音は劣化しないが大きい
    Wav,
    /// 音を劣化させずに小さくする形式
    Flac,
    /// 声に強い新しい圧縮形式
    Opus,
}

impl AudioFormat {
    pub fn extension(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
            AudioFormat::Wav => "wav",
            AudioFormat::Flac => "flac",
            AudioFormat::Opus => "opus",
        }
    }

    /// 「圧縮 ! 入れ物」の記述。前に audioconvert を置いて使う。
    fn encoder(self) -> Result<String, String> {
        // (使う部品, 記述)
        let (element, description) = match self {
            // 192 kbit/秒の固定ビットレート。音楽も声も十分きれいに残る
            AudioFormat::Mp3 => ("lamemp3enc", "lamemp3enc target=bitrate bitrate=192 cbr=true".to_string()),
            AudioFormat::M4a => {
                let aac = audio_encoder()?;
                (aac, format!("{aac} ! aacparse ! mp4mux"))
            }
            AudioFormat::Wav => ("wavenc", "wavenc".to_string()),
            AudioFormat::Flac => ("flacenc", "flacenc".to_string()),
            // Opus は Ogg という入れ物に入れる
            AudioFormat::Opus => ("opusenc", "opusenc bitrate=160000 ! oggmux".to_string()),
        };
        if gst::ElementFactory::find(element).is_none() {
            return Err(format!("この PC では {} で保存できません", self.extension().to_uppercase()));
        }
        Ok(description)
    }
}

/// 映像の設定。
pub struct Video {
    /// 画面のどこを、何コマで録るか
    pub capture: platform::Capture,
    /// ビットレート(1 秒あたりのデータ量、単位 kbit)。大きいほど高画質
    pub kbps: u32,
    /// 出力する映像の大きさ。None なら取り込んだ大きさのまま
    pub out_size: Option<(u32, u32)>,
    /// 圧縮方式
    pub codec: Codec,
    /// 保存するファイルの形式
    pub container: Container,
}

/// 録画時の設定。
pub struct Options {
    /// 録る音。空なら音なし
    pub audio: Vec<AudioSource>,
    /// true なら、保存する MP4 に音源ごとの音声トラックも入れる。
    /// トラック 1 は全部を混ぜた音で、2 以降が音源ごとの音になる
    pub separate_tracks: bool,
    pub camera: Camera,
    pub layout: CameraLayout,
    pub video: Video,
    /// 保存先の MP4 ファイル。None なら保存しない
    pub file: Option<PathBuf>,
    /// 配信先の RTMP の URL(ストリームキー込み)。None なら配信しない
    pub rtmp_url: Option<String>,
    /// リプレイ用に覚えておく秒数。None ならリプレイを使わない
    pub replay_seconds: Option<u64>,
    /// Some なら映像を録らず、音声だけをこの形式で `file` に保存する
    pub audio_only: Option<AudioFormat>,
}

/// ワイプを動かすために覚えておく情報。
struct CameraOverlay {
    /// 合成部品(compositor)のカメラ側の入り口。ここの設定を変えると位置が変わる
    pad: gst::Pad,
    screen_size: (i32, i32),
    camera_size: (i32, i32),
}

/// 録画中の状態を持つ構造体。`start` で作り、`stop` で終わらせる。
pub struct Recorder {
    pipeline: gst::Pipeline,
    file: Option<PathBuf>,
    rtmp_url: Option<String>,
    overlay: Option<CameraOverlay>,
    /// MP4 に入る音声トラックの呼び名(順番どおり)
    tracks: Vec<String>,
    /// 録画中ずっと持っておくもの(Linux の画面共有の許可)。使わないので名前に _ を付ける
    _screen_guard: Option<Box<dyn std::any::Any + Send>>,
    /// 直前の映像を覚えておく入れ物。リプレイを使わないなら None
    replay: Option<ReplayBuffer>,
    /// クリップを保存するときの形式(録画と同じにする)
    container: Container,
    /// 音声だけの録音で、音源ごとに分けて保存するファイル(ミックスの `file` 以外)
    separate_files: Vec<PathBuf>,
    /// 「PC の音すべて」に、あとから鳴り始めたアプリを足す見張り役(2 つ以上のアプリを除くときだけ)
    _system_watch: Vec<SystemWatch>,
}

/// PC につながっているカメラの名前一覧を返す。
pub fn list_cameras() -> Vec<String> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let names = monitor
        .devices()
        .iter()
        .map(|device| device.display_name().to_string())
        .collect();
    monitor.stop();
    names
}

/// 名前からカメラを探す。
fn find_camera(name: &str) -> Option<gst::Device> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    monitor.start().ok()?;
    let device = monitor
        .devices()
        .iter()
        .find(|device| device.display_name() == name)
        .cloned();
    monitor.stop();
    device
}

/// 映像の圧縮(エンコード)に何を使うか。設定画面で選ぶ。
/// - Auto: 速いものから順に自動で選ぶ(GPU → OS 標準 → CPU)
/// - Gpu: グラフィックボード(NVIDIA / Intel / AMD)の圧縮回路だけを使う
/// - Os: Windows や macOS に入っている圧縮の仕組みだけを使う
/// - Cpu: CPU で計算して圧縮する(どの PC でも動くが、重い)
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EncoderChoice {
    Auto,
    Gpu,
    Os,
    Cpu,
}

/// いま選ばれている圧縮の方法。アプリ全体で 1 つなので、static(どこからでも読める値)に置く。
/// 0 = Auto, 1 = Gpu, 2 = Os, 3 = Cpu
static ENCODER_CHOICE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_encoder_choice(choice: EncoderChoice) {
    let value = match choice {
        EncoderChoice::Auto => 0,
        EncoderChoice::Gpu => 1,
        EncoderChoice::Os => 2,
        EncoderChoice::Cpu => 3,
    };
    ENCODER_CHOICE.store(value, std::sync::atomic::Ordering::SeqCst);
}

pub fn encoder_choice() -> EncoderChoice {
    match ENCODER_CHOICE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => EncoderChoice::Gpu,
        2 => EncoderChoice::Os,
        3 => EncoderChoice::Cpu,
        _ => EncoderChoice::Auto,
    }
}

thread_local! {
    /// 録画を始め直すときに、使わないことにしたエンコーダー(このスレッドの中だけで効く)。
    /// GPU の圧縮回路が使える数の上限に達していて開けなかったときに、次の候補へ回すために使う
    static SKIPPED_ENCODERS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// エンコーダーの部品名から、GPU / OS 標準 / CPU のどれにあたるかを返す。
fn encoder_group(name: &str) -> EncoderChoice {
    if name.starts_with("nv") || name.starts_with("qsv") || name.starts_with("amf") {
        EncoderChoice::Gpu
    } else if name.starts_with("mf") || name.starts_with("vtenc") {
        EncoderChoice::Os
    } else {
        EncoderChoice::Cpu
    }
}

/// 指定の圧縮方式で使えるエンコーダーの候補を、使いたい順に返す。(部品名, 設定つきの記述)
fn encoder_candidates(codec: Codec, kbps: u32, fps: u32) -> Vec<(&'static str, String)> {
    // 2 秒ごとに「区切り」(キーフレーム)を入れる。配信サイトの推奨値
    let gop = fps.max(1) * 2;
    // エンコーダーによって、受け取れる色の並べ方が違う。記述の先頭で指定しておく
    // (GPU や OS 標準のものは NV12、ソフトウェアのものは I420)
    let nv12 = "video/x-raw,format=NV12";
    let i420 = "video/x-raw,format=I420";
    match codec {
        Codec::H264 => vec![
            ("nvh264enc", format!("{nv12} ! nvh264enc bitrate={kbps} gop-size={gop} zerolatency=true")), // NVIDIA の GPU
            ("qsvh264enc", format!("{nv12} ! qsvh264enc bitrate={kbps} gop-size={gop}")), // Intel の GPU
            ("amfh264enc", format!("{nv12} ! amfh264enc bitrate={kbps} gop-size={gop}")), // AMD の GPU
            ("mfh264enc", format!("{nv12} ! mfh264enc bitrate={kbps} gop-size={gop}")), // Windows 標準
            (
                "vtenc_h264", // macOS 標準
                format!(
                    "{nv12} ! vtenc_h264 bitrate={kbps} realtime=true allow-frame-reordering=false \
                     max-keyframe-interval={gop}"
                ),
            ),
            ("openh264enc", format!("{i420} ! openh264enc bitrate={} gop-size={gop} rate-control=bitrate", kbps * 1000)),
            ("x264enc", format!("{i420} ! x264enc tune=zerolatency speed-preset=veryfast bitrate={kbps} key-int-max={gop}")),
        ],
        // H.265 は GPU か OS 標準のものだけ(ソフトウェアの x265 は GPL で、録画には重すぎる)
        Codec::H265 => vec![
            ("nvh265enc", format!("{nv12} ! nvh265enc bitrate={kbps} gop-size={gop} zerolatency=true")),
            ("qsvh265enc", format!("{nv12} ! qsvh265enc bitrate={kbps} gop-size={gop}")),
            ("amfh265enc", format!("{nv12} ! amfh265enc bitrate={kbps} gop-size={gop}")),
            ("mfh265enc", format!("{nv12} ! mfh265enc bitrate={kbps} gop-size={gop}")),
            (
                "vtenc_h265",
                format!(
                    "{nv12} ! vtenc_h265 bitrate={kbps} realtime=true allow-frame-reordering=false \
                     max-keyframe-interval={gop}"
                ),
            ),
        ],
    }
}

/// この PC でその圧縮方式が使えるか(いま選んでいる圧縮の方法で)。
/// 設定画面で、使えない方式を選べなくするために使う。
pub fn codec_available(codec: Codec) -> bool {
    encoder_name(codec, encoder_choice()).is_some()
}

/// 指定の圧縮方式と圧縮の方法で、実際に使われるエンコーダーの部品名。使えるものがなければ None。
pub fn encoder_name(codec: Codec, choice: EncoderChoice) -> Option<&'static str> {
    encoder_candidates(codec, 1000, 30)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| choice == EncoderChoice::Auto || encoder_group(name) == choice)
        .find(|name| gst::ElementFactory::find(name).is_some())
}

/// 使える H.264 エンコーダーを探して、パイプライン用の文字列を返す。
/// 返す文字列は「色の並べ方の指定 ! エンコーダー」の形で、前に videoconvert を置いて使う。
/// PC によって入っている部品が違うので、順番に試す。
/// `kbps` は映像のビットレート(1 秒あたりのデータ量、単位 kbit)、`fps` は 1 秒のコマ数。
///
/// 順番の考え方:
/// 1. GPU のエンコーダー(速くて、ゲーム中でも負荷が小さい)
/// 2. OS 標準のエンコーダー
/// 3. どこでも動くソフトウェアのエンコーダー
/// x264enc は品質は高いが GPL というライセンスで、配布版には同梱しないので最後にしている。
pub(crate) fn video_encoder(kbps: u32, fps: u32) -> Result<String, String> {
    video_encoder_for(Codec::H264, kbps, fps)
}

/// 指定の圧縮方式で、使えるエンコーダーの記述を返す。
pub(crate) fn video_encoder_for(codec: Codec, kbps: u32, fps: u32) -> Result<String, String> {
    // 環境変数 RUCODER_ENCODER に部品名を入れると、そのエンコーダーだけを使う(動作確認用)
    let forced = std::env::var("RUCODER_ENCODER").ok();
    let mut candidates = encoder_candidates(codec, kbps, fps);
    let choice = encoder_choice();
    if candidates.iter().any(|(name, _)| forced.as_deref() == Some(name)) {
        candidates.retain(|(name, _)| forced.as_deref() == Some(name));
    } else if choice != EncoderChoice::Auto {
        // 設定で選んだ方法(GPU / OS 標準 / CPU)のものだけを使う
        candidates.retain(|(name, _)| encoder_group(name) == choice);
    } else {
        // 自動のときは、開けなかったエンコーダーを飛ばす
        SKIPPED_ENCODERS.with(|skipped| candidates.retain(|(name, _)| !skipped.borrow().contains(name)));
    }
    for (name, description) in candidates {
        if gst::ElementFactory::find(name).is_some() {
            return Ok(description);
        }
    }
    let codec_name = match codec {
        Codec::H264 => "H.264",
        Codec::H265 => "H.265",
    };
    Err(match (choice, codec) {
        (EncoderChoice::Gpu, _) => format!(
            "GPU で {codec_name} に圧縮できません(対応するグラフィックボードか、そのドライバーが見つかりません)。設定の「圧縮に使うもの」を「自動」にしてください"
        ),
        (EncoderChoice::Os, _) => format!(
            "OS 標準の仕組みで {codec_name} に圧縮できません。設定の「圧縮に使うもの」を「自動」にしてください"
        ),
        (EncoderChoice::Cpu, Codec::H265) => {
            "CPU では H.265 に圧縮できません。H.264 を選ぶか、設定の「圧縮に使うもの」を「自動」か「GPU」にしてください".into()
        }
        (_, Codec::H264) => "H.264 エンコーダーが見つかりません。".into(),
        (_, Codec::H265) => "この PC では H.265 で録画できません(対応する GPU がありません)。H.264 を選んでください".into(),
    })
}

/// 使える AAC エンコーダーを探す。
pub(crate) fn audio_encoder() -> Result<&'static str, String> {
    let candidates = [
        ("fdkaacenc", "fdkaacenc"),
        ("avenc_aac", "avenc_aac"),
        ("mfaacenc", "mfaacenc"),
        ("voaacenc", "voaacenc"),
    ];
    for (name, description) in candidates {
        if gst::ElementFactory::find(name).is_some() {
            return Ok(description);
        }
    }
    Err("AAC エンコーダーが見つかりません。GStreamer を完全インストールしてください。".into())
}

/// パイプラインの記述(文字列)を組み立てる。
/// `screen` は画面の取り込み方(OS ごとに違う。platform.rs を参照)。
/// リプレイ用の出口。sync=false は「再生速度に合わせて待たない」、
/// async=false は「この出口の準備を待たずに全体を動かす」という設定。
const REPLAY_SINK: &str = "appsink sync=false async=false";

/// 音源 1 つの取り込み方を作る。
/// 戻り値は (先頭に置く記述, 末尾に足す記述)。アプリを複数まとめるときは、
/// 先頭が「混ぜる部品」になり、各アプリの取り込みは末尾に足す。
///
/// `app_pids` は、ほかの音源で個別に録っているアプリのプロセス ID。
/// 「PC の音すべて」からは、それらのアプリの音を除く
/// (例: ゲーム音 = PC の音すべて、チャット音 = Discord のとき、ゲーム音に Discord の声が入らない)。
/// - 1 つなら、Windows の「除いて録る」機能を使う
/// - 2 つ以上なら、除くもの以外のアプリを 1 つずつ録って sys{index} という部品で混ぜる。
///   録画中にあとから鳴り始めたアプリは、SystemWatch が足していく
fn audio_source_description(
    source: &AudioSource,
    index: usize,
    app_pids: &[u32],
) -> Result<(String, String), String> {
    match source.kind.as_str() {
        "system" => {
            if app_pids.len() >= 2 {
                if let Some(mixed) = system_without_many(index, app_pids) {
                    return Ok(mixed);
                }
            }
            let without = match app_pids {
                [pid] => platform::system_audio_source_without(*pid),
                _ => None,
            };
            let head = without
                .or_else(|| platform::system_audio_source().map(str::to_string))
                .ok_or("この OS では「PC の音」の録音にまだ対応していません")?;
            Ok((head, String::new()))
        }
        "mic" => Ok((platform::microphone_source(source.device.as_deref()), String::new())),
        "app" => {
            let unsupported = "この OS ではアプリごとの録音にまだ対応していません";
            match source.pids.as_slice() {
                [] => Err(format!("「{}」に使うアプリを選んでください", source.label)),
                [pid] => Ok((platform::app_audio_source(*pid).ok_or(unsupported)?, String::new())),
                pids => {
                    // 複数のアプリを g{index} という部品で 1 本に混ぜる
                    let mut feeders = String::new();
                    for pid in pids {
                        let app = platform::app_audio_source(*pid).ok_or(unsupported)?;
                        feeders.push_str(&format!(
                            " {app} ! queue ! audioconvert ! audioresample ! g{index}."
                        ));
                    }
                    Ok((format!("audiomixer name=g{index}"), feeders))
                }
            }
        }
        other => Err(format!("音源の種類が不正です: {other}")),
    }
}

/// エンコーダーの部品名から、エラーの文に出てくる型の名前(GstNvH264Enc など)の Gst の後ろを作る。
fn element_type_name(name: &str) -> &'static str {
    match name {
        "nvh264enc" => "NvH264Enc",
        "nvh265enc" => "NvH265Enc",
        "qsvh264enc" => "QsvH264Enc",
        "qsvh265enc" => "QsvH265Enc",
        "amfh264enc" => "AmfH264Enc",
        _ => "AmfH265Enc",
    }
}

/// 「PC の音すべて」から 2 つ以上のアプリを除いた音の取り込み方。(先頭に置く記述, 末尾に足す記述)
/// アプリごとの録音ができない OS では None。
fn system_without_many(index: usize, excluded: &[u32]) -> Option<(String, String)> {
    platform::app_audio_source(0)?;
    // 鳴っているアプリが 1 つもなくても音が途切れないよう、無音を混ぜておく
    let mut feeders = format!(
        " audiotestsrc is-live=true wave=silence ! queue ! audioconvert ! audioresample ! sys{index}."
    );
    for pid in platform::system_audio_pids_except(excluded, &[]) {
        let app = platform::app_audio_source(pid)?;
        feeders.push_str(&format!(" {app} ! queue ! audioconvert ! audioresample ! sys{index}."));
    }
    Some((format!("audiomixer name=sys{index}"), feeders))
}

/// 録画中に、あとから鳴り始めたアプリを「PC の音すべて」に足していく見張り役。
/// 2 秒おきに音量ミキサーのアプリを調べ、まだ録っていないものがあれば、取り込みの部品を足す。
/// 録画を止めるとき(この値が捨てられるとき)に見張りも止まる。
struct SystemWatch {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl SystemWatch {
    fn start(pipeline: &gst::Pipeline, mixer: String, excluded: Vec<u32>, mut captured: Vec<u32>) -> SystemWatch {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        // パイプラインは弱い参照で持つ(録画が終わったら、見張りが残っていても解放されるように)
        let pipeline = pipeline.downgrade();
        std::thread::spawn(move || loop {
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(100));
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
            }
            let Some(pipeline) = pipeline.upgrade() else { return };
            let Some(mixer) = pipeline.by_name(&mixer) else { return };
            for pid in platform::system_audio_pids_except(&excluded, &captured) {
                captured.push(pid);
                let Some(app) = platform::app_audio_source(pid) else { continue };
                let _ = add_audio_feeder(&pipeline, &mixer, &app);
            }
        });
        SystemWatch { stop }
    }
}

impl Drop for SystemWatch {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 動いているパイプラインに音の取り込みを 1 つ足し、混ぜる部品(mixer)につなぐ。
fn add_audio_feeder(pipeline: &gst::Pipeline, mixer: &gst::Element, source: &str) -> Result<(), String> {
    let bin = gst::parse::bin_from_description(&format!("{source} ! queue ! audioconvert ! audioresample"), true)
        .map_err(|e| e.to_string())?;
    pipeline.add(&bin).map_err(|e| e.to_string())?;
    let pad = mixer.request_pad_simple("sink_%u").ok_or("混ぜる部品に入り口を作れません")?;
    let linked = bin
        .static_pad("src")
        .ok_or("出口がありません".to_string())
        .and_then(|src| src.link(&pad).map(|_| ()).map_err(|e| e.to_string()));
    if let Err(error) = linked {
        let _ = pipeline.remove(&bin);
        mixer.release_request_pad(&pad);
        return Err(error);
    }
    bin.sync_state_with_parent().map_err(|e| e.to_string())?;
    Ok(())
}

/// 個別に録るアプリのプロセス ID(「PC の音すべて」から除くもの)。
fn app_pids_of(sources: &[AudioSource]) -> Vec<u32> {
    sources
        .iter()
        .filter(|source| source.kind == "app")
        .flat_map(|source| source.pids.iter().copied())
        .collect()
}

/// 戻り値は (パイプラインの記述, MP4 に入る音声トラックの呼び名の一覧)。
fn build_description(options: &Options, screen: &str) -> Result<(String, Vec<String>), String> {
    let fps = options.video.capture.fps;
    // 出力の大きさが決まっていれば、その大きさに拡大縮小する
    let scale = match options.video.out_size {
        Some((width, height)) => format!(" ! videoscale ! video/x-raw,width={width},height={height},pixel-aspect-ratio=1/1"),
        None => String::new(),
    };
    let screen = format!("{screen} ! queue ! videoconvert{scale}");

    let saving = options.file.is_some();
    let replay = options.replay_seconds.is_some();
    let streaming = options.rtmp_url.is_some();

    // 配信(RTMP)は H.264 だけに対応している
    let codec = options.video.codec;
    if streaming && codec != Codec::H264 {
        return Err("配信するときは H.264 を選んでください".into());
    }
    let parser = codec.parser();

    // 圧縮する部分。出口を tee(分岐)にして、保存と配信の両方へ流せるようにする
    let encode = format!(
        "videoconvert ! {encoder} ! tee name=vt",
        encoder = video_encoder_for(codec, options.video.kbps, fps)?
    );

    // カメラの取り込み
    let camera = match &options.camera {
        Camera::Off => None,
        Camera::TestPattern => Some(
            "videotestsrc is-live=true pattern=ball \
             ! video/x-raw,width=640,height=480,framerate=30/1 ! videoconvert",
        ),
        // 実カメラの部品は OS ごとに違うので、start() の中で作って camera_in につなぐ。
        // ここでは受け口だけ用意しておく
        Camera::Device(_) => Some("videoconvert name=camera_in"),
    };

    // compositor は、映像を重ねて決まったコマ数で出す部品。
    // ウィンドウ単位の録画は、ウィンドウの中身が変わらない間は映像が届かないが、
    // compositor を通すと、その間は直前の絵を繰り返してくれるので映像が途切れない
    let window = matches!(options.video.capture.target, platform::Target::Window { .. });
    // 後ろの videorate は、コマの時刻を等間隔に整える部品(同じ時刻のコマが続くと圧縮で失敗するため)
    // 出力の大きさも指定しておく。指定しないと、最初の絵が届く前に小さな仮の大きさで始まってしまい、
    // 途中で大きさが変わる(一部のプレイヤーで再生できない)動画になる
    let frame_size = match options.video.out_size {
        Some((width, height)) => format!(",width={width},height={height}"),
        None => String::new(),
    };
    let compose = format!(
        "compositor name=comp background=black ! video/x-raw,framerate={fps}/1{frame_size} ! videorate ! video/x-raw,framerate={fps}/1"
    );
    let mut description = match camera {
        // カメラなし: 画面 → 圧縮(ウィンドウ単位のときだけ compositor を通す)
        None if window => format!("{screen} ! comp.sink_0 {compose} ! {encode}"),
        None => format!("{screen} ! {encode}"),
        // カメラあり: 画面(sink_0)とカメラ(sink_1)を compositor で重ねてから圧縮
        Some(camera) => {
            format!("{screen} ! comp.sink_0 {compose} ! {encode} {camera} ! queue ! comp.sink_1")
        }
    };

    // 映像の出力先。分岐 vt から、保存(MP4 か MKV)と配信(FLV 形式にして RTMP で送る)へ
    if saving {
        description.push_str(&format!(
            " vt. ! queue ! {parser} ! mux. {muxer} name=mux ! filesink name=sink",
            muxer = options.video.container.muxer()
        ));
    }
    if replay {
        // config-interval=-1 は「キーフレームごとに再生に必要な設定情報を付ける」。
        // どのキーフレームからでも再生を始められるようにするため
        description.push_str(&format!(
            " vt. ! queue ! {parser} config-interval=-1 ! {caps},stream-format=byte-stream,alignment=au ! {REPLAY_SINK} name=rv",
            caps = codec.caps_name()
        ));
    }
    if streaming {
        description.push_str(
            " vt. ! queue ! h264parse ! flv. \
             flvmux name=flv streamable=true ! rtmp2sink name=rtmp",
        );
    }

    // 音声: 選ばれた音源を audiomixer で 1 本に混ぜてから AAC にする。
    // 配信サイトは音声が必須のことが多いので、配信時は必ず音声を付ける
    let sources = &options.audio;

    // 音源ごとのトラックを作るのは、保存するときで、音源が 2 つ以上あるときだけ
    let separate = options.separate_tracks && (saving || replay) && sources.len() >= 2;
    let mut tracks = Vec::new();

    if !sources.is_empty() || streaming {
        let encoder = audio_encoder()?;
        description.push_str(&format!(
            " audiomixer name=mix ! audioconvert ! audioresample \
             ! audio/x-raw,rate=48000,channels=2 \
             ! {encoder} ! tee name=at"
        ));
        tracks.push(if separate { "ミックス".to_string() } else { "音声".to_string() });
        if replay {
            description.push_str(&format!(" at. ! queue ! aacparse ! {REPLAY_SINK} name=ra0"));
        }
        if saving {
            description.push_str(" at. ! queue ! aacparse ! mux.");
        }
        if streaming {
            description.push_str(" at. ! queue ! aacparse ! flv.");
            // 音源が何も選ばれていなくても音声が途切れないよう、無音を混ぜておく
            description.push_str(
                " audiotestsrc is-live=true wave=silence \
                 ! queue ! audioconvert ! audioresample ! mix.",
            );
        }
        // 個別に録るアプリのプロセス ID を集めておく(「PC の音すべて」から除くため)
        let app_pids = app_pids_of(sources);
        for (index, source) in sources.iter().enumerate() {
            let (head, feeders) = audio_source_description(source, index, &app_pids)?;
            if separate {
                // 音源を tee で 2 つに分け、片方は混ぜる側へ、
                // もう片方はそのまま圧縮して専用のトラックとして MP4 へ
                description.push_str(&format!(
                    " {head} ! queue ! audioconvert ! audioresample \
                     ! audio/x-raw,rate=48000,channels=2 ! tee name=s{index} \
                     s{index}. ! queue ! mix. \
                     s{index}. ! queue ! audioconvert ! {encoder} ! aacparse ! tee name=e{index}"
                ));
                // 圧縮した音源ごとの音を、保存用とリプレイ用に配る
                if saving {
                    description.push_str(&format!(" e{index}. ! queue ! mux."));
                }
                if replay {
                    let number = index + 1; // ra0 はミックスなので 1 から
                    description
                        .push_str(&format!(" e{index}. ! queue ! {REPLAY_SINK} name=ra{number}"));
                }
                tracks.push(source.label.clone());
            } else {
                description.push_str(&format!(
                    " {head} ! queue ! audioconvert ! audioresample ! mix."
                ));
            }
            description.push_str(&feeders);
        }
    }
    Ok((description, tracks))
}

/// 音声だけの録音で、音源ごとに分けて保存するファイルの一覧。(音源の番号, ファイル)
/// 例: recording-20260101-120000.mp3 なら recording-20260101-120000-マイク.mp3
fn separate_files(options: &Options) -> Vec<(usize, PathBuf)> {
    let (Some(format), Some(file)) = (options.audio_only, &options.file) else {
        return Vec::new();
    };
    if !options.separate_tracks || options.audio.len() < 2 {
        return Vec::new();
    }
    let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    options
        .audio
        .iter()
        .enumerate()
        .map(|(index, source)| {
            // ファイル名に使えない文字は _ に置き換える
            let label: String = source
                .label
                .chars()
                .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
                .collect();
            (index, file.with_file_name(format!("{stem}-{label}.{}", format.extension())))
        })
        .collect()
}

/// 音声だけを録るパイプラインの記述を組み立てる。
/// 全部を混ぜた音を `sink` に、音源ごとの音を `sink0`, `sink1`, … に書く。
/// 戻り値は (パイプラインの記述, 音源の呼び名の一覧)。
fn build_audio_only_description(options: &Options, format: AudioFormat) -> Result<(String, Vec<String>), String> {
    let sources = &options.audio;
    if sources.is_empty() {
        return Err("音声だけを録るときは、撮る音を 1 つ以上オンにしてください".into());
    }
    let encoder = format.encoder()?;
    let separate = !separate_files(options).is_empty();
    let raw = "audio/x-raw,rate=48000,channels=2";
    let mut description = format!(
        "audiomixer name=mix ! audioconvert ! audioresample ! {raw} ! audioconvert ! {encoder} ! filesink name=sink"
    );
    let mut tracks = vec![if separate { "ミックス".to_string() } else { "音声".to_string() }];
    let app_pids = app_pids_of(sources);
    for (index, source) in sources.iter().enumerate() {
        let (head, feeders) = audio_source_description(source, index, &app_pids)?;
        if separate {
            // 音源を tee で 2 つに分け、片方は混ぜる側へ、もう片方はそのまま自分のファイルへ
            description.push_str(&format!(
                " {head} ! queue ! audioconvert ! audioresample ! {raw} ! tee name=s{index} \
                 s{index}. ! queue ! mix. \
                 s{index}. ! queue ! audioconvert ! {encoder} ! filesink name=sink{index}"
            ));
            tracks.push(source.label.clone());
        } else {
            description.push_str(&format!(" {head} ! queue ! audioconvert ! audioresample ! mix."));
        }
        description.push_str(&feeders);
    }
    Ok((description, tracks))
}

impl Recorder {
    /// 録画(と配信)を始める。
    pub fn start(options: &Options) -> Result<Recorder, String> {
        let mut result = Self::start_inner(options);
        // GPU の圧縮回路を開けなかったとき(ほかのアプリが使っていて、同時に使える数の上限に達したときなど)は、
        // 「自動」なら次の候補(Windows 標準など)で始め直す
        while let Err(error) = &result {
            let failed = ["nvh264enc", "nvh265enc", "qsvh264enc", "qsvh265enc", "amfh264enc", "amfh265enc"]
                .into_iter()
                .find(|name| error.contains(&format!("Gst{}", element_type_name(name))));
            let Some(failed) = failed else { break };
            if encoder_choice() != EncoderChoice::Auto || std::env::var("RUCODER_ENCODER").is_ok() {
                break;
            }
            SKIPPED_ENCODERS.with(|skipped| skipped.borrow_mut().push(failed));
            result = Self::start_inner(options);
        }
        SKIPPED_ENCODERS.with(|skipped| skipped.borrow_mut().clear());
        if result.is_err() {
            // 始められなかったときは、作りかけの音源ごとのファイルを残さない
            for (_, path) in separate_files(options) {
                let _ = std::fs::remove_file(path);
            }
        }
        result
    }

    fn start_inner(options: &Options) -> Result<Recorder, String> {
        if options.file.is_none() && options.rtmp_url.is_none() && options.replay_seconds.is_none() {
            return Err("保存・配信・リプレイのどれも選ばれていません".into());
        }
        let (description, tracks, screen_guard) = match options.audio_only {
            Some(format) => {
                if options.file.is_none() {
                    return Err("音声だけを録るときは「ファイルに保存」をオンにしてください".into());
                }
                let (description, tracks) = build_audio_only_description(options, format)?;
                (description, tracks, None)
            }
            None => {
                // 画面の取り込み方を決める。Linux(Wayland)ではここで許可ダイアログが出る
                let screen = platform::screen_source(&options.video.capture)?;
                let (description, tracks) = build_description(options, &screen.description)?;
                (description, tracks, screen.guard)
            }
        };

        // 文字列からパイプラインを作る
        let pipeline = gst::parse::launch(&description)
            .map_err(|e| format!("パイプラインを作れません: {e}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "パイプラインの型が想定と違います".to_string())?;

        // 保存先は文字列に埋め込まず、プロパティで渡す(Windows の \ 対策)
        if let Some(file) = &options.file {
            let sink = pipeline.by_name("sink").ok_or("filesink が見つかりません")?;
            sink.set_property("location", file.to_string_lossy().as_ref());
        }
        let separate = separate_files(options);
        for (index, path) in &separate {
            let sink = pipeline.by_name(&format!("sink{index}")).ok_or("filesink が見つかりません")?;
            sink.set_property("location", path.to_string_lossy().as_ref());
        }

        // 時刻の基準には OS の時計を使う。指定しないと音声デバイスの時計が使われることがあり、
        // その時計が動き出すまで映像が止まってしまう環境がある
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));

        // リプレイを使うなら、直前の映像を覚える入れ物を出口につなぐ
        let replay = match options.replay_seconds {
            Some(seconds) => Some(ReplayBuffer::attach(&pipeline, seconds)?),
            None => None,
        };

        // 配信先も同じくプロパティで渡す
        let rtmp_url = options.rtmp_url.as_deref();
        if let Some(url) = rtmp_url {
            let rtmp = pipeline.by_name("rtmp").ok_or("配信部品が見つかりません")?;
            rtmp.set_property("location", url);
        }

        // 実カメラなら、その OS に合った取り込み部品を作ってパイプラインにつなぐ
        if let Camera::Device(name) = &options.camera {
            let device =
                find_camera(name).ok_or_else(|| format!("カメラが見つかりません: {name}"))?;
            let source = device
                .create_element(Some("camera"))
                .map_err(|e| format!("カメラを開けません: {e}"))?;
            let camera_in = pipeline.by_name("camera_in").ok_or("カメラの受け口がありません")?;
            pipeline.add(&source).map_err(|e| e.to_string())?;
            source.link(&camera_in).map_err(|e| format!("カメラをつなげません: {e}"))?;
        }

        // カメラありなら、合成部品の入り口(pad)を取り出しておく。
        // 映像の大きさが分かるまでは、透明で小さくして隠す。
        // (カメラなしで compositor を使うこともあるので、カメラの入り口がなければ何もしない)
        let pads = pipeline
            .by_name("comp")
            .and_then(|comp| Some((comp.static_pad("sink_0")?, comp.static_pad("sink_1")?)));
        let pads = match pads {
            Some((screen_pad, camera_pad)) => {
                camera_pad.set_property("alpha", 0.0f64);
                camera_pad.set_property("width", 16i32);
                camera_pad.set_property("height", 16i32);
                Some((screen_pad, camera_pad))
            }
            None => None,
        };

        // ここから先で失敗したら、パイプラインを片付けてからエラーを返す
        let fail = |reason: String| -> String {
            let _ = pipeline.set_state(gst::State::Null);
            redact(&format!("開始できません: {reason}"), rtmp_url)
        };

        // 再生状態にすると録画が始まる
        if pipeline.set_state(gst::State::Playing).is_err() {
            return Err(fail(first_error(&pipeline).unwrap_or_else(|| "原因不明".into())));
        }

        // 起動直後のエラー(画面を取り込めない等)を少しだけ待って確認する
        let bus = pipeline.bus().ok_or("bus を取得できません")?;
        if let Some(message) =
            bus.timed_pop_filtered(gst::ClockTime::from_mseconds(500), &[gst::MessageType::Error])
        {
            return Err(fail(describe_error(&message)));
        }

        // 画面とカメラの大きさが分かったら、ワイプを指定の位置に出す
        let overlay = match pads {
            Some((screen_pad, camera_pad)) => {
                let Some(screen_size) = wait_for_size(&screen_pad) else {
                    return Err(fail("画面の映像が届きません".into()));
                };
                let Some(camera_size) = wait_for_size(&camera_pad) else {
                    let reason = first_error(&pipeline)
                        .unwrap_or_else(|| "カメラの映像が届きません".into());
                    return Err(fail(reason));
                };
                let overlay = CameraOverlay {
                    pad: camera_pad,
                    screen_size,
                    camera_size,
                };
                overlay.apply(options.layout);
                overlay.pad.set_property("alpha", 1.0f64);
                Some(overlay)
            }
            None => None,
        };

        // 「PC の音すべて」から 2 つ以上のアプリを除いているなら、あとから鳴り始めたアプリを足していく
        let app_pids = app_pids_of(&options.audio);
        let system_watch = options
            .audio
            .iter()
            .enumerate()
            .filter(|(index, source)| source.kind == "system" && pipeline.by_name(&format!("sys{index}")).is_some())
            .map(|(index, _)| {
                let captured = platform::system_audio_pids_except(&app_pids, &[]);
                SystemWatch::start(&pipeline, format!("sys{index}"), app_pids.clone(), captured)
            })
            .collect();

        Ok(Recorder {
            _system_watch: system_watch,
            pipeline,
            file: options.file.clone(),
            rtmp_url: options.rtmp_url.clone(),
            overlay,
            tracks,
            _screen_guard: screen_guard,
            replay,
            container: options.video.container,
            separate_files: separate.into_iter().map(|(_, path)| path).collect(),
        })
    }

    /// クリップ(リプレイ)を保存するファイルの拡張子。録画と同じ形式にする。
    pub fn clip_extension(&self) -> &'static str {
        self.container.extension()
    }

    /// 音声だけの録音で、音源ごとに分けて保存しているファイル。
    pub fn separate_files(&self) -> &[PathBuf] {
        &self.separate_files
    }

    /// 直前の数十秒を `output` に保存する。録画は止まらない。
    pub fn save_replay(&self, output: &std::path::Path) -> Result<(), String> {
        let replay = self.replay.as_ref().ok_or("リプレイを使う設定になっていません")?;
        replay.save(output, self.container.muxer())
    }

    /// 録画中に起きたエラーがあれば取り出す(配信が切れた等)。なければ None。
    pub fn take_error(&self) -> Option<String> {
        let reason = first_error(&self.pipeline)?;
        Some(redact(&reason, self.rtmp_url.as_deref()))
    }

    /// エラー後の片付け。終了の合図を待たずに止める。
    pub fn abort(self) {
        drop(self._system_watch);
        let _ = self.pipeline.set_state(gst::State::Null);
    }

    /// MP4 に入る音声トラックの呼び名。
    pub fn tracks(&self) -> &[String] {
        &self.tracks
    }

    /// 録画中にワイプの位置と大きさを変える。カメラなしなら何もしない。
    pub fn set_camera_layout(&self, layout: CameraLayout) {
        if let Some(overlay) = &self.overlay {
            overlay.apply(layout);
        }
    }

    /// 録画を止めて、保存したファイルのパスを返す(保存していなければ None)。
    pub fn stop(self) -> Result<Option<PathBuf>, String> {
        // 終わりの処理の間に音の取り込みが増えないよう、見張りを先に止める
        drop(self._system_watch);
        // いきなり止めると MP4 が壊れるので、まず「終わり(EOS)」の合図を流す
        self.pipeline.send_event(gst::event::Eos::new());

        // 合図が最後の部品まで届く(=ファイルが書き終わる)のを待つ
        let bus = self.pipeline.bus().ok_or("bus を取得できません")?;
        let message = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let _ = self.pipeline.set_state(gst::State::Null);

        match message {
            Some(m) if m.type_() == gst::MessageType::Error => Err(redact(
                &format!("録画中にエラーが起きました: {}", describe_error(&m)),
                self.rtmp_url.as_deref(),
            )),
            Some(_) => Ok(self.file),
            None => Err("録画の終了処理が時間切れになりました".into()),
        }
    }
}

impl CameraOverlay {
    /// 位置と大きさを計算して、合成部品に設定する。
    fn apply(&self, layout: CameraLayout) {
        let (screen_w, screen_h) = self.screen_size;
        let (camera_w, camera_h) = self.camera_size;

        // 横幅は映像の幅に対する割合。縦はカメラの縦横比を保つ。`& !1` は偶数に丸める書き方
        let width = ((screen_w as f64 * layout.width.clamp(0.05, 1.0)) as i32).max(16) & !1;
        let height = (width * camera_h / camera_w.max(1)).max(16) & !1;

        // はみ出さないよう、映像の中に収める
        let x = ((screen_w as f64 * layout.x) as i32).clamp(0, (screen_w - width).max(0));
        let y = ((screen_h as f64 * layout.y) as i32).clamp(0, (screen_h - height).max(0));

        self.pad.set_property("xpos", x);
        self.pad.set_property("ypos", y);
        self.pad.set_property("width", width);
        self.pad.set_property("height", height);
    }
}

/// 入り口(pad)に映像が流れ始めるのを最大 5 秒待ち、その大きさ(幅, 高さ)を返す。
fn wait_for_size(pad: &gst::Pad) -> Option<(i32, i32)> {
    for _ in 0..100 {
        if let Some(caps) = pad.current_caps() {
            if let Some(structure) = caps.structure(0) {
                let width = structure.get::<i32>("width").ok()?;
                let height = structure.get::<i32>("height").ok()?;
                return Some((width, height));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// エラー文に配信 URL やストリームキー(秘密の合言葉)が混ざらないように伏せ字にする。
fn redact(text: &str, rtmp_url: Option<&str>) -> String {
    let Some(url) = rtmp_url else {
        return text.to_string();
    };
    let mut text = text.replace(url, "rtmp://***");
    // URL の最後の「/」より後ろがストリームキー
    if let Some((_, key)) = url.rsplit_once('/') {
        if key.len() >= 4 {
            text = text.replace(key, "***");
        }
    }
    text
}

/// bus に溜まっている最初のエラーを文字列にする。
fn first_error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus()?;
    let message = bus.pop_filtered(&[gst::MessageType::Error])?;
    Some(describe_error(&message))
}

/// エラーメッセージを人が読める文字列にする。
fn describe_error(message: &gst::Message) -> String {
    match message.view() {
        gst::MessageView::Error(e) => match e.debug() {
            Some(debug) => format!("{} ({debug})", e.error()),
            None => e.error().to_string(),
        },
        _ => "不明なエラー".into(),
    }
}

// 実際に録画して確かめるテスト。画面と音声デバイスを使うので、
// 明示的に指定したときだけ動く:  cargo test -- --ignored --test-threads=1
#[cfg(test)]
mod tests {
    use super::*;

    fn source(label: &str, kind: &str) -> AudioSource {
        AudioSource { label: label.into(), kind: kind.into(), pids: Vec::new(), device: None }
    }

    fn options(name: &str) -> Options {
        let file = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&file);
        Options {
            audio: vec![source("PC の音", "system")],
            separate_tracks: false,
            camera: Camera::Off,
            layout: CameraLayout { x: 0.76, y: 0.70, width: 0.22 },
            video: Video {
                capture: platform::Capture {
                    target: platform::Target::Screen { monitor: None },
                    fps: 30,
                    show_cursor: true,
                },
                kbps: 8000,
                out_size: None,
                codec: Codec::H264,
                container: Container::Mp4,
            },
            file: Some(file),
            rtmp_url: None,
            replay_seconds: None,
            audio_only: None,
        }
    }

    /// H.265 と MKV の組み合わせで録画し、リプレイも同じ形式で保存できること。
    #[test]
    #[ignore]
    fn records_h265_into_mkv_with_replay() {
        gst::init().unwrap();
        if !codec_available(Codec::H265) {
            println!("この PC には H.265 のエンコーダーがないので飛ばします");
            return;
        }
        let mut options = options("screen-recorder-h265-test.mkv");
        options.video.codec = Codec::H265;
        options.video.container = Container::Mkv;
        options.audio.push(source("マイク", "mic"));
        options.separate_tracks = true;
        options.replay_seconds = Some(3);
        let file = options.file.clone().unwrap();
        let clip = std::env::temp_dir().join("screen-recorder-h265-clip.mkv");
        let _ = std::fs::remove_file(&clip);
        gst::init().unwrap();
        let recorder = Recorder::start(&options).unwrap();
        std::thread::sleep(Duration::from_secs(5));
        recorder.save_replay(&clip).unwrap();
        assert_eq!(recorder.clip_extension(), "mkv");
        recorder.stop().unwrap();
        // 編集画面と同じ書き出し(MP4・H.264 になる)が、MKV・H.265 の動画からもできること
        let cut = std::env::temp_dir().join("screen-recorder-h265-cut.mp4");
        let export = crate::editor::ExportOptions { start_ms: 1000, end_ms: 3000, tracks: Vec::new(), target_bytes: Some(2_000_000) };
        crate::editor::export(&file, &cut, &export, &std::sync::atomic::AtomicBool::new(false), |_| {}).unwrap();
        let info = crate::editor::probe(&cut).unwrap();
        println!("書き出し: {} ms, {} バイト", info.duration_ms, std::fs::metadata(&cut).unwrap().len());
        assert!((1800..=2300).contains(&info.duration_ms));
        let _ = std::fs::remove_file(&cut);
        for path in [&file, &clip] {
            let info = crate::editor::probe(path).unwrap();
            println!("{path:?}: {} ms, {}x{}, 音声 {} 本", info.duration_ms, info.width, info.height, info.audio_tracks);
            assert_eq!(info.audio_tracks, 3);
            let _ = std::fs::remove_file(path);
        }
    }

    /// 形式と圧縮方式の組み合わせごとに、録画した動画の一部を書き出せること。
    #[test]
    #[ignore]
    fn exports_from_every_format() {
        gst::init().unwrap();
        for (codec, container) in [
            (Codec::H264, Container::Mkv),
            (Codec::H265, Container::Mp4),
            (Codec::H265, Container::Mkv),
        ] {
            let name = format!("screen-recorder-export-{codec:?}.{}", container.extension());
            let mut options = options(&name);
            options.video.codec = codec;
            options.video.container = container;
            let file = options.file.clone().unwrap();
            record(options, |_| std::thread::sleep(Duration::from_secs(4)));
            let cut = std::env::temp_dir().join("screen-recorder-export-cut.mp4");
            let export = crate::editor::ExportOptions { start_ms: 1000, end_ms: 3000, tracks: Vec::new(), target_bytes: None };
            let result = crate::editor::export(&file, &cut, &export, &std::sync::atomic::AtomicBool::new(false), |_| {});
            println!("{codec:?} / {container:?}: {:?}", result.as_ref().map(|r| r.bytes));
            let _ = std::fs::remove_file(&cut);
            let _ = std::fs::remove_file(&file);
            result.unwrap();
        }
    }

    /// 音声だけを、すべての形式で録れること。音源ごとのファイルも分けて作られること。
    #[test]
    #[ignore]
    fn records_audio_only_in_every_format() {
        gst::init().unwrap();
        for format in [AudioFormat::Mp3, AudioFormat::M4a, AudioFormat::Wav, AudioFormat::Flac, AudioFormat::Opus] {
            let name = format!("screen-recorder-audio-test.{}", format.extension());
            let mut options = options(&name);
            options.audio_only = Some(format);
            options.audio.push(source("マイク", "mic"));
            options.separate_tracks = true;
            let file = options.file.clone().unwrap();
            let recorder = Recorder::start(&options).unwrap();
            assert_eq!(recorder.tracks(), ["ミックス", "PC の音", "マイク"]);
            let separate = recorder.separate_files().to_vec();
            assert_eq!(separate.len(), 2);
            std::thread::sleep(Duration::from_secs(2));
            recorder.stop().unwrap();
            for path in std::iter::once(&file).chain(separate.iter()) {
                let bytes = std::fs::metadata(path).unwrap().len();
                // ファイルの中身を GStreamer に調べてもらい、長さが 1.5 秒以上あることを確かめる
                let uri = gst::glib::filename_to_uri(path, None).unwrap();
                let discoverer = gstreamer_pbutils::Discoverer::new(gst::ClockTime::from_seconds(10)).unwrap();
                let info = discoverer.discover_uri(&uri).unwrap();
                let ms = info.duration().map(|d| d.mseconds()).unwrap_or(0);
                println!("{:?}: {bytes} バイト, {ms} ms, 音声 {} 本", path.file_name().unwrap(), info.audio_streams().len());
                assert!(ms >= 1500, "{path:?} が短すぎます: {ms} ms");
                assert_eq!(info.video_streams().len(), 0);
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// 2 台目のモニターを指定して録画できること(モニターが 2 台以上あるときだけ)。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn records_second_monitor() {
        // 2 台目は、メインの右か左にあることが多い。両方の位置を試して、見つかったものを使う
        let primary = platform::monitor_handle_at(10, 10);
        let other = [-10, 1930, 2570, 3850]
            .into_iter()
            .filter_map(|x| platform::monitor_handle_at(x, 10))
            .find(|handle| Some(*handle) != primary);
        let Some(handle) = other else {
            println!("モニターが 1 台なので飛ばします");
            return;
        };
        let mut options = options("screen-recorder-monitor-test.mp4");
        options.video.capture.target = platform::Target::Screen { monitor: Some(handle) };
        let file = options.file.clone().unwrap();
        record(options, |_| std::thread::sleep(Duration::from_secs(2)));
        let info = crate::editor::probe(&file).unwrap();
        println!("2 台目: {}x{}", info.width, info.height);
        let _ = std::fs::remove_file(&file);
    }

    /// 「圧縮に使うもの」を GPU / OS 標準 / CPU に切り替えて、それぞれで実際に録画できるか。
    #[test]
    #[ignore]
    fn records_with_each_encoder_choice() {
        gst::init().unwrap();
        for choice in [EncoderChoice::Gpu, EncoderChoice::Os, EncoderChoice::Cpu] {
            set_encoder_choice(choice);
            let h264 = encoder_name(Codec::H264, choice);
            let h265 = encoder_name(Codec::H265, choice);
            println!("{choice:?}: H.264 = {h264:?}, H.265 = {h265:?}");
            let Some(name) = h264 else { continue };
            assert_eq!(encoder_group(name), choice, "選んだ方法以外の部品が選ばれています");

            let mut options = options(&format!("screen-recorder-encoder-{choice:?}.mp4"));
            options.replay_seconds = None;
            let file = options.file.clone().unwrap();
            record(options, |_| std::thread::sleep(Duration::from_secs(2)));
            let info = crate::editor::probe(&file).unwrap();
            println!("  録画できました: {}x{}, {} ms", info.width, info.height, info.duration_ms);
            let _ = std::fs::remove_file(&file);

            // CPU では H.265 を使えないので、分かりやすいエラーになること
            if h265.is_none() {
                let error = video_encoder_for(Codec::H265, 4000, 30).unwrap_err();
                println!("  H.265: {error}");
            }
        }
        set_encoder_choice(EncoderChoice::Auto);
        assert_eq!(encoder_name(Codec::H264, EncoderChoice::Auto), encoder_name(Codec::H264, EncoderChoice::Gpu).or(encoder_name(Codec::H264, EncoderChoice::Os)).or(encoder_name(Codec::H264, EncoderChoice::Cpu)));
    }

    fn record(options: Options, during: impl FnOnce(&Recorder)) {
        gst::init().unwrap();
        let recorder = Recorder::start(&options).unwrap();
        during(&recorder);
        assert_eq!(recorder.take_error(), None);
        let saved = recorder.stop().unwrap();

        if let Some(saved) = saved {
            let size = std::fs::metadata(&saved).unwrap().len();
            assert!(size > 10_000, "ファイルが小さすぎます: {size} バイト");
        }
    }

    #[test]
    #[ignore]
    fn records_three_seconds() {
        let mut options = options("screen-recorder-test.mp4");
        options.audio.push(source("マイク", "mic"));
        record(options, |_| std::thread::sleep(Duration::from_secs(3)));
    }

    /// テスト映像を右下に重ね、2 秒後に左上・大に変える。
    #[test]
    #[ignore]
    fn records_with_camera_overlay() {
        let mut options = options("screen-recorder-camera-test.mp4");
        options.camera = Camera::TestPattern;
        record(options, |recorder| {
            std::thread::sleep(Duration::from_secs(2));
            recorder.set_camera_layout(CameraLayout { x: 0.02, y: 0.03, width: 0.30 });
            std::thread::sleep(Duration::from_secs(2));
        });
    }

    /// 保存しながら配信する。先に RTMP サーバーを動かし、その URL を
    /// 環境変数 TEST_RTMP_URL に入れてから実行する。
    #[test]
    #[ignore]
    fn streams_and_saves() {
        let Ok(url) = std::env::var("TEST_RTMP_URL") else {
            eprintln!("TEST_RTMP_URL が未設定なので配信テストを飛ばします");
            return;
        };
        let mut options = options("screen-recorder-stream-test.mp4");
        options.rtmp_url = Some(url);
        record(options, |_| std::thread::sleep(Duration::from_secs(5)));
    }

    /// 配信だけ(保存なし・音源なし)でも動くこと。
    #[test]
    #[ignore]
    fn streams_without_saving() {
        let Ok(url) = std::env::var("TEST_RTMP_URL") else {
            return;
        };
        let mut options = options("unused.mp4");
        options.file = None;
        options.audio.clear();
        options.rtmp_url = Some(url);
        record(options, |_| std::thread::sleep(Duration::from_secs(4)));
    }

    /// つながらない配信先を指定したら、エラーが報告され、キーは伏せられること。
    #[test]
    #[ignore]
    fn reports_stream_failure() {
        gst::init().unwrap();
        let mut options = options("screen-recorder-fail-test.mp4");
        options.rtmp_url = Some("rtmp://127.0.0.1:9/live/secret-key-123".into());
        let error = match Recorder::start(&options) {
            Err(error) => error,
            Ok(recorder) => {
                std::thread::sleep(Duration::from_secs(5));
                let error = recorder.take_error().expect("エラーが報告されるはず");
                recorder.abort();
                error
            }
        };
        println!("報告されたエラー: {error}");
        assert!(!error.contains("secret-key-123"));
    }

    /// PC の音とマイクを別トラックで保存すると、音声トラックが 3 本(ミックス + 2)になること。
    #[test]
    #[ignore]
    fn records_separate_audio_tracks() {
        let mut options = options("screen-recorder-tracks-test.mp4");
        options.audio.push(source("マイク", "mic"));
        options.separate_tracks = true;
        let file = options.file.clone().unwrap();
        gst::init().unwrap();
        let recorder = Recorder::start(&options).unwrap();
        assert_eq!(recorder.tracks(), ["ミックス", "PC の音", "マイク"]);
        std::thread::sleep(Duration::from_secs(3));
        recorder.stop().unwrap();
        assert_eq!(crate::editor::probe(&file).unwrap().audio_tracks, 3);
    }

    /// H.265 の動画から、画面で再生できるプレビュー用の H.264 動画とサムネイルを作れること。
    #[test]
    #[ignore]
    fn makes_preview_of_h265_video() {
        gst::init().unwrap();
        if !codec_available(Codec::H265) {
            println!("H.265 を使えないので飛ばします");
            return;
        }
        let mut options = options("screen-recorder-h265-preview.mkv");
        options.video.codec = Codec::H265;
        options.video.container = Container::Mkv;
        let file = options.file.clone().unwrap();
        record(options, |_| std::thread::sleep(Duration::from_secs(3)));
        let source = crate::editor::probe(&file).unwrap();

        let folder = std::env::temp_dir().join("screen-recorder-preview-test");
        let started = std::time::Instant::now();
        let preview = crate::editor::preview_video(&file, &folder).unwrap();
        let info = crate::editor::probe(&preview).unwrap();
        println!(
            "プレビュー: {}x{}, {} ms(元は {} ms)、作るのに {} ms",
            info.width, info.height, info.duration_ms, source.duration_ms, started.elapsed().as_millis()
        );
        assert_eq!(info.height, 720);
        assert!(info.duration_ms.abs_diff(source.duration_ms) < 300);
        // 2 回目は作り直さずに同じものを返す
        assert_eq!(crate::editor::preview_video(&file, &folder).unwrap(), preview);

        let thumb = crate::editor::video_thumbnail(&file, &folder).unwrap();
        let bytes = std::fs::read(&thumb).unwrap();
        println!("サムネイル: {} バイト", bytes.len());
        assert!(bytes.starts_with(&[0xFF, 0xD8]), "JPEG ではありません");
        let _ = std::fs::remove_dir_all(&folder);
        let _ = std::fs::remove_file(&file);
    }

    /// 「PC の音すべて」から 2 つのアプリを除いて録れること(Windows のみ)。
    /// 録画中に音を鳴らし始めたアプリが、「PC の音すべて」にあとから足されることも確かめる。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn records_system_audio_without_two_apps() {
        let mut options = options("screen-recorder-system-without-test.mp4");
        let spawn = || {
            std::process::Command::new("ping")
                .args(["-n", "12", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut chat, mut music) = (spawn(), spawn());
        let app = |label: &str, pid: u32| AudioSource { label: label.into(), kind: "app".into(), pids: vec![pid], device: None };
        options.audio = vec![source("ゲーム音", "system"), app("チャット", chat.id()), app("音楽", music.id())];
        options.separate_tracks = true;
        let file = options.file.clone().unwrap();
        gst::init().unwrap();
        let recorder = Recorder::start(&options).unwrap();
        let mixer = recorder.pipeline.by_name("sys0").expect("除くアプリが 2 つなので、混ぜる部品で録っているはず");
        let before = mixer.sink_pads().len();
        println!("録画開始時に録っているもの: 無音 + アプリ {} 個", before - 1);

        // 録画中に音を鳴らすプロセスを起動する(Windows の効果音を 1 回鳴らす)。
        // このテスト自身の子プロセスだと「自分の音」として除かれるので、cmd の start で切り離して起動する
        let mut player = std::process::Command::new("cmd")
            .args(["/C", "start", "", "/MIN", "powershell", "-NoProfile", "-Command", "(New-Object Media.SoundPlayer 'C:\\Windows\\Media\\Windows Notify System Generic.wav').PlaySync(); Start-Sleep 4"])
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_secs(5));
        let after = mixer.sink_pads().len();
        println!("5 秒後に録っているもの: 無音 + アプリ {} 個", after - 1);
        assert!(after > before, "あとから鳴り始めたアプリが足されていません");

        assert_eq!(recorder.take_error(), None);
        recorder.stop().unwrap();
        let info = crate::editor::probe(&file).unwrap();
        println!("{} ms, 音声 {} 本", info.duration_ms, info.audio_tracks);
        assert_eq!(info.audio_tracks, 4);
        assert!(info.duration_ms > 4500);
        for child in [&mut chat, &mut music, &mut player] {
            let _ = child.kill();
        }
        let _ = std::fs::remove_file(&file);
    }

    /// 除いたアプリの音が、「PC の音すべて」に本当に入らないこと(Windows のみ)。
    /// 音を鳴らし続けるアプリを個別に録り、同時に「PC の音すべて」も録って、音の大きさを比べる。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn excluded_app_is_silent_in_system_audio() {
        // 効果音を鳴らし続けるプロセスを、このテストから切り離して起動し、その番号を受け取る
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "(Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList '-NoProfile','-Command',\"(New-Object Media.SoundPlayer 'C:\\Windows\\Media\\Alarm01.wav').PlayLooping(); Start-Sleep 12\").Id"])
            .output()
            .unwrap();
        let player: u32 = String::from_utf8_lossy(&output.stdout).trim().parse().unwrap();
        let mut ping = std::process::Command::new("ping")
            .args(["-n", "12", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_secs(2)); // 鳴り始めるのを待つ
        let app = |label: &str, pid: u32| AudioSource { label: label.into(), kind: "app".into(), pids: vec![pid], device: None };
        let mut options = options("screen-recorder-excluded-test.mp4");
        options.audio = vec![source("PC の音", "system"), app("鳴らすアプリ", player), app("静かなアプリ", ping.id())];
        options.separate_tracks = true;
        let file = options.file.clone().unwrap();
        record(options, |_| std::thread::sleep(Duration::from_secs(4)));
        let _ = std::process::Command::new("taskkill").args(["/PID", &player.to_string(), "/T", "/F"]).output();
        let _ = ping.kill();

        let peaks = crate::editor::peaks(&file, 40).unwrap();
        let loudest = |track: &Vec<f32>| track.iter().copied().fold(0.0f32, f32::max);
        let (system, played) = (loudest(&peaks[0]), loudest(&peaks[1]));
        println!("いちばん大きい音: PC の音 = {system:.3}、鳴らすアプリ = {played:.3}");
        let _ = std::fs::remove_file(&file);
        assert!(played > 0.05, "鳴らすアプリの音が録れていません");
        assert!(system < played / 4.0, "除いたアプリの音が「PC の音」に入っています");
    }

    /// アプリを選んで録音できること(Windows のみ)。
    /// 対象には、何も音を出さない別プロセスを 2 つ起動して使う。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn records_app_audio_tracks() {
        let mut options = options("screen-recorder-apps-test.mp4");
        let spawn = || {
            std::process::Command::new("ping")
                .args(["-n", "8", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut game, mut chat) = (spawn(), spawn());
        let app = |label: &str, pid: u32| AudioSource {
            label: label.into(),
            kind: "app".into(),
            pids: vec![pid],
            device: None,
        };
        options.audio = vec![app("ゲーム", game.id()), app("チャット", chat.id())];
        options.audio.push(source("マイク", "mic"));
        options.separate_tracks = true;
        let file = options.file.clone().unwrap();
        gst::init().unwrap();
        let recorder = Recorder::start(&options).unwrap();
        assert_eq!(recorder.tracks(), ["ミックス", "ゲーム", "チャット", "マイク"]);
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(recorder.take_error(), None);
        recorder.stop().unwrap();
        assert_eq!(crate::editor::probe(&file).unwrap().audio_tracks, 4);
        let _ = game.kill();
        let _ = chat.kill();
    }

    /// リプレイだけ(ファイル保存なし)で動かし、直前 3 秒を 2 回保存できること。
    /// キーフレームが 2 秒おきなので、長さは 3〜5 秒になる。音声は 3 本(ミックス + 2)。
    #[test]
    #[ignore]
    fn saves_replay_of_last_seconds() {
        let mut options = options("unused.mp4");
        options.file = None;
        options.audio.push(source("マイク", "mic"));
        options.separate_tracks = true;
        options.replay_seconds = Some(3);
        gst::init().unwrap();
        let recorder = Recorder::start(&options).unwrap();
        assert_eq!(recorder.tracks(), ["ミックス", "PC の音", "マイク"]);
        std::thread::sleep(Duration::from_secs(7));

        for name in ["screen-recorder-replay-1.mp4", "screen-recorder-replay-2.mp4"] {
            let output = std::env::temp_dir().join(name);
            let _ = std::fs::remove_file(&output);
            recorder.save_replay(&output).unwrap();
            let info = crate::editor::probe(&output).unwrap();
            assert!(
                (2_900..=5_300).contains(&info.duration_ms),
                "長さが {} ms
{}",
                info.duration_ms,
                recorder.replay.as_ref().unwrap().describe()
            );
            assert_eq!(info.audio_tracks, 3);
            std::thread::sleep(Duration::from_secs(1));
        }
        assert_eq!(recorder.take_error(), None);
        recorder.stop().unwrap();
    }

    /// 範囲を指定し、60 コマ・720p 相当に縮小して録画できること(Windows のみ)。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn records_region_scaled() {
        let mut options = options("screen-recorder-region-test.mp4");
        options.video.capture.target =
            platform::Target::Region { x: 100, y: 100, width: 1248, height: 724, monitor: None };
        options.video.capture.fps = 60;
        // 縦横比が少し違う大きさに縮める(マウスで決めた範囲は、きれいな比率にならないため)
        options.video.out_size = Some((640, 360));
        let file = options.file.clone().unwrap();
        record(options, |_| std::thread::sleep(Duration::from_secs(3)));
        let info = crate::editor::probe(&file).unwrap();
        assert_eq!((info.width, info.height), (640, 360));
    }

    /// 既定以外のマイクを機器 ID で指定できること(Windows のみ。マイクが 1 つもなければ飛ばす)。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn records_named_microphone() {
        gst::init().unwrap();
        let Some(microphone) = platform::list_microphones().into_iter().next() else {
            eprintln!("マイクが見つからないので飛ばします");
            return;
        };
        println!("使うマイク: {}", microphone.name);
        let mut options = options("screen-recorder-mic-test.mp4");
        options.audio = vec![AudioSource {
            label: "マイク".into(),
            kind: "mic".into(),
            pids: Vec::new(),
            device: Some(microphone.id),
        }];
        record(options, |_| std::thread::sleep(Duration::from_secs(2)));
    }

    /// ウィンドウ単位で録画できること(Windows のみ)。
    /// 中身が変わらないウィンドウでも、映像が途切れず指定の長さになること。
    /// 対象には、メモ帳を起動して使う。
    #[test]
    #[ignore]
    #[cfg(target_os = "windows")]
    fn records_static_window() {
        gst::init().unwrap();
        let mut notepad = std::process::Command::new("notepad.exe").spawn().unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let window = platform::list_windows()
            .into_iter()
            .find(|window| window.name.eq_ignore_ascii_case("notepad.exe"));
        let Some(window) = window else {
            let _ = notepad.kill();
            panic!("メモ帳のウィンドウが一覧に出ません");
        };
        println!("ウィンドウ: {} {} × {}", window.title, window.width, window.height);

        let mut options = options("screen-recorder-window-test.mp4");
        options.video.capture.target = platform::Target::Window { hwnd: window.hwnd };
        options.video.out_size = Some(crate::editor::fit_height((window.width, window.height), None));
        let file = options.file.clone().unwrap();
        record(options, |_| std::thread::sleep(Duration::from_secs(4)));
        let _ = notepad.kill();

        let info = crate::editor::probe(&file).unwrap();
        assert!((3_500..=5_500).contains(&info.duration_ms), "長さが {} ms", info.duration_ms);
        assert_eq!((info.width, info.height), crate::editor::fit_height((window.width, window.height), None));
    }

    #[test]
    fn redact_hides_stream_key() {
        let url = "rtmp://example.com/live/secret-key-123";
        assert_eq!(
            redact(&format!("failed: {url} / stream secret-key-123"), Some(url)),
            "failed: rtmp://*** / stream ***"
        );
    }
}
