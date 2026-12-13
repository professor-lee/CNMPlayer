use super::AudioPlayerState;
use parking_lot::Mutex;
use rodio::Player;
use rodio::Source;
use rodio::mixer::Mixer;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
struct Motion {
    paused: bool,
    stopped: bool,
    position: Duration,
    queued: Option<Duration>,
    in_flight: Option<Duration>,
}

/// 每首歌独占这对队列和控制状态。控制端只写意图，不等音频回调确认。
/// rodio 的外层 Player 始终运转，暂停放在可跳转的源上，暂停时仍能消费意图。
pub(super) struct Track {
    player: Player,
    motion: Arc<Mutex<Motion>>,
}

impl Track {
    pub(super) fn new(mixer: &Mixer) -> Self {
        Self {
            player: Player::connect_new(mixer),
            motion: Arc::new(Mutex::new(Motion::default())),
        }
    }

    pub(super) fn append(
        &self,
        source: impl Source + Send + 'static,
        paused: bool,
        output_paused: impl Fn() -> bool + Send + 'static,
    ) {
        self.motion.lock().paused = paused;
        let motion = self.motion.clone();
        let source = source.track_position().pausable(paused).periodic_access(
            Duration::from_millis(5),
            move |source| {
                let mut state = motion.lock();
                while !state.stopped {
                    // 下一次跳转也可能阻塞；先发布当前实际位置，显示仍以最新意图为准。
                    state.position = source.inner().get_pos();
                    let Some(target) = state.queued.take() else {
                        break;
                    };
                    state.in_flight = Some(target);
                    drop(state);
                    // 这里可能等待 StreamingReader。不能在 I/O 期间持有控制锁。
                    // TrackPosition 仅在跳转成功后更改真实播放位置。
                    let _ = source.try_seek(target);
                    state = motion.lock();
                    state.in_flight = None;
                }
                source.set_paused(state.stopped || state.paused || output_paused());
            },
        );
        self.player.append(source);
    }

    pub(super) fn state(&self) -> AudioPlayerState {
        let state = self.motion.lock();
        if state.stopped || self.player.empty() {
            AudioPlayerState::Stopped
        } else if state.paused {
            AudioPlayerState::Paused
        } else {
            AudioPlayerState::Playing
        }
    }

    pub(super) fn pause(&self) {
        self.motion.lock().paused = true;
    }

    pub(super) fn play(&self) {
        self.motion.lock().paused = false;
    }

    pub(super) fn stop(&self) {
        {
            let mut state = self.motion.lock();
            state.stopped = true;
            state.queued = None;
            state.in_flight = None;
            state.position = Duration::ZERO;
        }
        self.player.stop();
    }

    pub(super) fn seek(&self, target: Duration) {
        let mut state = self.motion.lock();
        if !state.stopped && !self.player.empty() {
            state.queued = Some(target);
        }
    }

    pub(super) fn pending_target(&self) -> Option<Duration> {
        let state = self.motion.lock();
        if state.stopped || self.player.empty() {
            None
        } else {
            state.queued.or(state.in_flight)
        }
    }

    pub(super) fn display_position(&self) -> Duration {
        let state = self.motion.lock();
        if state.stopped || self.player.empty() {
            state.position
        } else {
            state.queued.or(state.in_flight).unwrap_or(state.position)
        }
    }

    pub(super) fn position(&self) -> Duration {
        self.motion.lock().position
    }

    pub(super) fn volume(&self) -> f32 {
        self.player.volume()
    }

    pub(super) fn set_volume(&self, volume: f32) {
        self.player.set_volume(volume);
    }
}

#[cfg(test)]
mod tests;
