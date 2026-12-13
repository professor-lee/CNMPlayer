use crate::app::mpris_bridge::{MetadataUpdate, MprisSyncPayload};
use crate::app::playback_controller::{PlaybackRuntimeState, PlaybackTrack};
use std::time::Duration;

/// 宿主按签名只发送一次显式变更。已清空和首次 Set 尚未成功时，系统状态都可能是 Closed。
#[derive(Default)]
enum DisplayState {
    #[default]
    Closed,
    Set(PlaybackTrack),
    Active {
        duration_ticks: i64,
    },
    Clear,
    ResetTimeline,
}

#[derive(Default)]
pub(super) struct SyncState {
    status: Option<PlaybackRuntimeState>,
    display: DisplayState,
}

impl SyncState {
    pub(super) fn apply<E>(
        &mut self,
        payload: MprisSyncPayload,
        commit_status: impl FnOnce(Option<PlaybackRuntimeState>) -> Result<(), E>,
        commit_display: impl FnOnce(Option<&PlaybackTrack>) -> Result<(), E>,
        commit_timeline: impl FnOnce(Duration, i64) -> Result<(), E>,
    ) -> Result<(), E> {
        // 在任何可能失败的系统调用之前接管最新变更，不复制曲目或封面。
        match payload.metadata {
            MetadataUpdate::Set(track) => self.display = DisplayState::Set(track),
            MetadataUpdate::Clear => self.display = DisplayState::Clear,
            MetadataUpdate::Unchanged => {}
        }
        let status = match self.display {
            DisplayState::Closed => return Ok(()),
            DisplayState::Clear | DisplayState::ResetTimeline => None,
            DisplayState::Set(_) | DisplayState::Active { .. } => Some(payload.playback),
        };
        if self.status != status {
            commit_status(status)?;
            self.status = status;
        }

        // 每一步成功才推进。时间轴失败不重传已经提交的文本和封面。
        match &self.display {
            DisplayState::Set(track) => {
                commit_display(Some(track))?;
                self.display = DisplayState::Active {
                    duration_ticks: track.duration_ms.max(0).saturating_mul(10_000),
                };
            }
            DisplayState::Clear => {
                commit_display(None)?;
                self.display = DisplayState::ResetTimeline;
            }
            _ => {}
        }
        if let DisplayState::Active { duration_ticks } = self.display {
            commit_timeline(payload.position, duration_ticks)
        } else {
            commit_timeline(Duration::ZERO, 0)?;
            self.display = DisplayState::Closed;
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "sync/tests.rs"]
mod tests;
