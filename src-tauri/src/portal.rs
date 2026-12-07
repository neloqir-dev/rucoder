//! Linux(Wayland)専用: 画面共有の許可をもらう。
//!
//! Wayland ではアプリが勝手に画面を読めない。「XDG ポータル」という窓口に頼むと、
//! OS が「どの画面を共有しますか?」というダイアログを出し、利用者が選んだ画面の映像を
//! PipeWire 経由で受け取れるようになる。

use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use std::os::fd::{AsRawFd, OwnedFd};

/// 許可された画面共有。これを捨てる(drop する)と共有が終わる。
pub struct ScreenCast {
    session: Session<Screencast>,
    fd: OwnedFd,
    node_id: u32,
}

impl ScreenCast {
    /// 許可ダイアログを出し、利用者が画面を選ぶまで待つ。
    pub fn request() -> Result<ScreenCast, String> {
        // ashpd は async(非同期)の作りなので、block_on で終わるまで待つ
        pollster::block_on(Self::request_async())
            .map_err(|e| format!("画面共有の許可を得られませんでした: {e}"))
    }

    async fn request_async() -> ashpd::Result<ScreenCast> {
        let proxy = Screencast::new().await?;
        let session = proxy.create_session(Default::default()).await?;
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::EMBEDDED) // マウスカーソルも映像に含める
                    .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::DoNot),
            )
            .await?;
        let response = proxy
            .start(&session, None, Default::default())
            .await?
            .response()?;
        let node_id = response
            .streams()
            .first()
            .ok_or_else(|| ashpd::Error::NoResponse)?
            .pipe_wire_node_id();
        let fd = proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await?;
        Ok(ScreenCast {
            session,
            fd,
            node_id,
        })
    }

    /// PipeWire につなぐための番号(ファイルディスクリプタ)。
    pub fn fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// 共有された画面を指す PipeWire 上の番号。
    pub fn node_id(&self) -> u32 {
        self.node_id
    }
}

impl Drop for ScreenCast {
    fn drop(&mut self) {
        // 共有を終える(画面右上などに出る「共有中」の表示も消える)
        let _ = pollster::block_on(self.session.close());
    }
}
