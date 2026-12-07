//! リプレイバッファ: 直前の数十秒をメモリに持ち続け、頼まれたときにファイルへ保存する。
//!
//! 録画パイプラインの「圧縮済みの映像と音声」を appsink(アプリ側で受け取る出口)で
//! 受け取り、新しい順に一定時間ぶんだけ覚えておく。古いものは捨てる。
//! 保存するときは、覚えているデータを別の小さなパイプラインに流して MP4 にする。
//! 圧縮済みのデータをそのまま詰めるだけなので、保存は一瞬で終わる。

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// 映像は「キーフレーム」(単独で絵になるコマ)からしか再生を始められない。
/// キーフレームは 2 秒おきなので、指定の秒数より少し余分に覚えておく。
const EXTRA: gst::ClockTime = gst::ClockTime::from_seconds(4);

/// 映像 1 本、または音声 1 本ぶんの記憶。
#[derive(Default)]
struct Track {
    /// データの形式(H.264 か AAC か、など)
    caps: Option<gst::Caps>,
    /// 圧縮済みのデータ。古い順に並ぶ
    buffers: VecDeque<gst::Buffer>,
}

pub struct ReplayBuffer {
    /// 先頭が映像、2 番目以降が音声トラック
    tracks: Vec<Arc<Mutex<Track>>>,
    window: gst::ClockTime,
}

impl ReplayBuffer {
    /// パイプラインの中の appsink(映像は rv、音声は ra0, ra1, …)につなぐ。
    /// `seconds` は覚えておく長さ。
    pub fn attach(pipeline: &gst::Pipeline, seconds: u64) -> Result<ReplayBuffer, String> {
        let window = gst::ClockTime::from_seconds(seconds);
        let mut names = vec!["rv".to_string()];
        names.extend((0..).map(|i| format!("ra{i}")).take_while(|name| pipeline.by_name(name).is_some()));

        let mut tracks = Vec::new();
        for name in names {
            let sink = pipeline
                .by_name(&name)
                .and_then(|element| element.downcast::<gst_app::AppSink>().ok())
                .ok_or("リプレイ用の出口が見つかりません")?;
            let track = Arc::new(Mutex::new(Track::default()));
            let shared = track.clone();

            // データが 1 つ届くたびに呼ばれる
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        let Some(mut buffer) = sample.buffer_owned() else {
                            return Ok(gst::FlowSuccess::Ok);
                        };
                        // 映像と音声では時刻の数え始めが違うことがある。
                        // 「録画開始からの経過時間」に直して、全トラックで揃える
                        let segment = sample.segment().and_then(|s| s.downcast_ref::<gst::format::Time>());
                        if let Some(segment) = segment {
                            let pts = segment.to_running_time(buffer.pts());
                            let dts = segment.to_running_time(buffer.dts());
                            let buffer = buffer.make_mut();
                            buffer.set_pts(pts);
                            buffer.set_dts(dts);
                        }
                        let mut track = shared.lock().map_err(|_| gst::FlowError::Error)?;
                        if track.caps.is_none() {
                            track.caps = sample.caps_owned();
                        }
                        // 新しいデータを足して、古すぎるものを先頭から捨てる
                        let newest = buffer.pts();
                        track.buffers.push_back(buffer);
                        while let (Some(newest), Some(oldest)) =
                            (newest, track.buffers.front().and_then(|b| b.pts()))
                        {
                            if oldest + window + EXTRA >= newest {
                                break;
                            }
                            track.buffers.pop_front();
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            tracks.push(track);
        }
        Ok(ReplayBuffer { tracks, window })
    }

    /// いま覚えている内容を文字にする(調査用)。トラックごとの個数と時刻の範囲。
    #[cfg(test)]
    pub fn describe(&self) -> String {
        let mut lines = Vec::new();
        for (index, track) in self.tracks.iter().enumerate() {
            let track = track.lock().unwrap();
            let keyframes = track
                .buffers
                .iter()
                .filter(|b| !b.flags().contains(gst::BufferFlags::DELTA_UNIT))
                .count();
            lines.push(format!(
                "track {index}: {} 個 (キーフレーム {keyframes}), {:?} 〜 {:?}",
                track.buffers.len(),
                track.buffers.front().and_then(|b| b.pts()),
                track.buffers.back().and_then(|b| b.pts()),
            ));
        }
        lines.join("\n")
    }

    /// 直前の映像と音声を `output` に保存する。録画は止めない。
    /// `muxer` はファイルに詰める部品の名前(MP4 なら mp4mux、MKV なら matroskamux)。
    pub fn save(&self, output: &Path, muxer: &str) -> Result<(), String> {
        // いま覚えているデータの写しを取る(中身は共有されるので軽い)
        let mut snapshots: Vec<(gst::Caps, Vec<gst::Buffer>)> = Vec::new();
        for track in &self.tracks {
            let track = track.lock().map_err(|e| e.to_string())?;
            let caps = track.caps.clone().ok_or("まだ保存できるデータがありません")?;
            snapshots.push((caps, track.buffers.iter().cloned().collect()));
        }

        // 映像の始まりを決める: 「最新 − 指定秒数」より前で、いちばん近いキーフレーム
        let video = &snapshots[0].1;
        let newest = video.last().and_then(|b| b.pts()).ok_or("まだ保存できる映像がありません")?;
        let target = newest.saturating_sub(self.window);
        let is_keyframe = |buffer: &gst::Buffer| !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        let keyframes = || video.iter().filter(|b| is_keyframe(b)).filter_map(|b| b.pts());
        let start = keyframes()
            .filter(|pts| *pts <= target)
            .last()
            .or_else(|| keyframes().next())
            .ok_or("まだ保存できる映像がありません(数秒待ってください)")?;

        // 書き出し用のパイプライン: appsrc(アプリ側からデータを入れる入口)→ MP4
        let mut description = format!("{muxer} name=mux ! filesink name=sink");
        for (index, (caps, _)) in snapshots.iter().enumerate() {
            // データの種類に合った「整える部品」を選ぶ
            let kind = caps.structure(0).map(|s| s.name().to_string()).unwrap_or_default();
            let parser = match kind.as_str() {
                "video/x-h265" => "h265parse",
                "video/x-h264" => "h264parse",
                _ => "aacparse",
            };
            description.push_str(&format!(
                " appsrc name=src{index} format=time ! {parser} ! queue ! mux."
            ));
        }
        let pipeline = gst::parse::launch(&description)
            .map_err(|e| format!("パイプラインを作れません: {e}"))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "パイプラインの型が想定と違います".to_string())?;
        let sink = pipeline.by_name("sink").ok_or("filesink が見つかりません")?;
        sink.set_property("location", output.to_string_lossy().as_ref());

        let result = write(&pipeline, &snapshots, start, newest);
        let _ = pipeline.set_state(gst::State::Null);
        if result.is_err() {
            let _ = std::fs::remove_file(output);
        }
        result
    }
}

/// 覚えていたデータを書き出し用パイプラインに流し込み、書き終わるまで待つ。
fn write(
    pipeline: &gst::Pipeline,
    snapshots: &[(gst::Caps, Vec<gst::Buffer>)],
    start: gst::ClockTime,
    end: gst::ClockTime,
) -> Result<(), String> {
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| "リプレイの保存を開始できません".to_string())?;

    for (index, (caps, buffers)) in snapshots.iter().enumerate() {
        let source = pipeline
            .by_name(&format!("src{index}"))
            .and_then(|element| element.downcast::<gst_app::AppSrc>().ok())
            .ok_or("入口が見つかりません")?;
        source.set_caps(Some(caps));

        for buffer in buffers {
            // 範囲の外のデータは飛ばす
            let Some(pts) = buffer.pts() else { continue };
            if pts < start || pts > end {
                continue;
            }
            // 時刻を「保存する動画の先頭 = 0」に付け替える。
            // copy は時刻などの情報だけを写し、中身のデータは共有する
            let mut copy = buffer.copy();
            if let Some(copy) = copy.get_mut() {
                copy.set_pts(pts - start);
                copy.set_dts(buffer.dts().map(|dts| dts.saturating_sub(start)));
            }
            source
                .push_buffer(copy)
                .map_err(|e| format!("データを渡せません: {e}"))?;
        }
        source
            .end_of_stream()
            .map_err(|e| format!("終わりの合図を出せません: {e}"))?;
    }

    let bus = pipeline.bus().ok_or("bus を取得できません")?;
    let message = bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(30),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    );
    match message {
        Some(m) => match m.view() {
            gst::MessageView::Error(e) => Err(format!("リプレイの保存に失敗しました: {}", e.error())),
            _ => Ok(()),
        },
        None => Err("リプレイの保存が時間切れになりました".into()),
    }
}
