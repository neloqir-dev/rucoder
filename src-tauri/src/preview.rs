//! 録画前のプレビュー: 画面全体を小さな画像(JPEG)にして、1 秒に数枚ずつ渡す。
//!
//! 録画用のパイプラインとは別に動く、軽いパイプライン。
//! 録画する範囲やワイプの位置を、画面を見ながら決められるようにするためのもの。

use crate::platform;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

/// 動いているプレビュー。捨てる(drop する)と止まる。
pub struct Preview {
    pipeline: gst::Pipeline,
    /// Linux の画面共有の許可など、動いている間ずっと持っておくもの
    _guard: Option<Box<dyn std::any::Any + Send>>,
}

impl Preview {
    /// プレビューを始める。画像が 1 枚できるたびに `on_frame` が JPEG のデータ付きで呼ばれる。
    /// `monitor` は映すモニターの番号。None ならメインのモニター。
    pub fn start(monitor: Option<u64>, on_frame: impl Fn(&[u8]) + Send + 'static) -> Result<Preview, String> {
        let screen = platform::screen_source(&platform::Capture {
            target: platform::Target::Screen { monitor },
            fps: 5,
            show_cursor: true,
        })?;
        // leaky=downstream は「処理が追いつかなければ古いものを捨てる」。プレビューは遅れないことが大事
        let description = format!(
            "{} ! queue leaky=downstream max-size-buffers=1 ! videoconvert ! videoscale \
             ! video/x-raw,width=640,pixel-aspect-ratio=1/1 ! jpegenc quality=60 \
             ! appsink name=frames sync=false max-buffers=1 drop=true",
            screen.description
        );
        let pipeline = gst::parse::launch(&description)
            .map_err(|e| format!("プレビューを作れません: {e}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
        let sink = pipeline
            .by_name("frames")
            .and_then(|element| element.downcast::<gst_app::AppSink>().ok())
            .ok_or("プレビューの出口が見つかりません")?;

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(buffer) = sample.buffer() {
                        // map_readable で、データの中身を読める形にする
                        if let Ok(map) = buffer.map_readable() {
                            on_frame(map.as_slice());
                        }
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        if pipeline.set_state(gst::State::Playing).is_err() {
            let _ = pipeline.set_state(gst::State::Null);
            return Err("プレビューを開始できません".into());
        }
        Ok(Preview { pipeline, _guard: screen.guard })
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// 2 秒動かして、JPEG の画像が何枚か届くこと。
    #[test]
    #[ignore]
    fn delivers_jpeg_frames() {
        gst::init().unwrap();
        let frames = Arc::new(Mutex::new(Vec::<usize>::new()));
        let shared = frames.clone();
        let preview = Preview::start(None, move |jpeg| {
            // JPEG は必ず FF D8 という 2 バイトで始まる
            assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
            shared.lock().unwrap().push(jpeg.len());
        })
        .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        drop(preview);
        let sizes = frames.lock().unwrap();
        assert!(sizes.len() >= 3, "届いた枚数が {}", sizes.len());
    }
}
