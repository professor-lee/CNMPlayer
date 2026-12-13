use super::AudioPlayerState;
use super::track::Track;
use super::wasapi_backend_is_fatal;
use parking_lot::Condvar;
use parking_lot::Mutex;
use rodio::Source;
use rodio::buffer::SamplesBuffer;
use rodio::cpal::Error;
use rodio::cpal::ErrorKind;
use rodio::mixer::Mixer;
use rodio::mixer::MixerSource;
use rodio::mixer::mixer;
use rodio::source::SeekError;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::mpsc;
use std::sync::mpsc::Receiver as TestReceiver;
use std::sync::mpsc::Sender;
use std::time::Duration;

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    wake: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock();
        while !*open {
            assert!(
                !self
                    .wake
                    .wait_for(&mut open, Duration::from_secs(5))
                    .timed_out()
            );
        }
    }

    fn release(&self) {
        *self.open.lock() = true;
        self.wake.notify_all();
    }
}

struct ProbeSource {
    id: u8,
    seeks: Sender<(u8, Duration)>,
    gate: Arc<Gate>,
}

impl Iterator for ProbeSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        Some(0.0)
    }
}

impl Source for ProbeSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(1).unwrap()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(1000).unwrap()
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs(10))
    }

    fn try_seek(&mut self, target: Duration) -> std::result::Result<(), SeekError> {
        self.seeks.send((self.id, target)).unwrap();
        self.gate.wait();
        Ok(())
    }
}

struct Probe {
    mixer: Mixer,
    events: TestReceiver<(u8, Duration)>,
    sender: Sender<(u8, Duration)>,
    gate: Arc<Gate>,
}

impl Probe {
    fn new() -> (Self, MixerSource) {
        let (mixer, output) = mixer(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap());
        let (sender, events) = mpsc::channel();
        (
            Self {
                mixer,
                events,
                sender,
                gate: Arc::new(Gate::default()),
            },
            output,
        )
    }

    fn track(&self, id: u8) -> Track {
        let track = Track::new(&self.mixer);
        track.append(
            ProbeSource {
                id,
                seeks: self.sender.clone(),
                gate: self.gate.clone(),
            },
            true,
            || false,
        );
        track
    }

    fn event(&self) -> (u8, Duration) {
        self.events.recv_timeout(Duration::from_secs(2)).unwrap()
    }
}

fn pull(output: &mut MixerSource) {
    for _ in 0..4096 {
        let _ = output.next();
    }
}

#[test]
fn paused_seek_coalesces_drag_and_keeps_actual_position() {
    let (probe, mut output) = Probe::new();
    let track = probe.track(1);
    track.seek(Duration::from_secs(1));
    let render = std::thread::spawn(move || {
        pull(&mut output);
        output
    });
    assert_eq!(probe.event(), (1, Duration::from_secs(1)));
    for seconds in [2, 3, 4] {
        track.seek(Duration::from_secs(seconds));
    }
    assert_eq!(track.position(), Duration::ZERO);
    assert_eq!(track.display_position(), Duration::from_secs(4));
    probe.gate.release();
    let mut output = render.join().unwrap();
    assert_eq!(probe.event(), (1, Duration::from_secs(4)));
    assert!(probe.events.try_recv().is_err());
    assert_eq!(track.state(), AudioPlayerState::Paused);
    assert_eq!(track.position(), Duration::from_secs(4));
    assert_eq!(track.pending_target(), None);
    pull(&mut output);
    assert_eq!(track.position(), Duration::from_secs(4));
    track.play();
    pull(&mut output);
    assert!(track.position() > Duration::from_secs(4));
}

#[test]
fn cancelled_seek_cannot_overwrite_a_new_track_or_revive_a_stopped_one() {
    let (probe, mut output) = Probe::new();
    let old = probe.track(1);
    old.seek(Duration::from_secs(1));
    let render = std::thread::spawn(move || {
        pull(&mut output);
        output
    });
    assert_eq!(probe.event(), (1, Duration::from_secs(1)));
    old.seek(Duration::from_secs(2));
    old.stop();
    assert_eq!(old.state(), AudioPlayerState::Stopped);
    assert_eq!(old.pending_target(), None);
    let new = probe.track(2);
    new.seek(Duration::from_secs(3));
    probe.gate.release();
    let mut output = render.join().unwrap();
    pull(&mut output);
    assert_eq!(probe.event(), (2, Duration::from_secs(3)));
    assert!(probe.events.try_recv().is_err());
    assert_eq!(old.position(), Duration::ZERO);
    assert_eq!(old.state(), AudioPlayerState::Stopped);
    assert_eq!(new.position(), Duration::from_secs(3));
}

#[test]
fn disappearing_consumer_does_not_block_stop_or_new_track() {
    let (probe, output) = Probe::new();
    let old = probe.track(1);
    drop(output);
    old.seek(Duration::from_secs(7));
    old.stop();
    assert_eq!(old.state(), AudioPlayerState::Stopped);
    assert_eq!(old.display_position(), Duration::ZERO);
    drop(old);
    let (next, mut output) = Probe::new();
    next.gate.release();
    let track = next.track(2);
    track.seek(Duration::from_secs(2));
    pull(&mut output);
    assert_eq!(next.event(), (2, Duration::from_secs(2)));
    assert_eq!(track.position(), Duration::from_secs(2));
}

#[test]
fn seek_after_the_final_callback_is_not_left_pending() {
    let channels = NonZero::new(1).unwrap();
    let rate = NonZero::new(1000).unwrap();
    let (input, mut output) = mixer(channels, rate);
    let track = Track::new(&input);
    track.append(
        SamplesBuffer::new(channels, rate, vec![0.5; 10]),
        false,
        || false,
    );
    pull(&mut output);
    assert_eq!(track.state(), AudioPlayerState::Stopped);
    track.seek(Duration::from_secs(1));
    assert_eq!(track.pending_target(), None);
    assert_ne!(track.display_position(), Duration::from_secs(1));
}

#[test]
fn device_standby_consumes_seek_without_advancing_playback() {
    let (probe, mut output) = Probe::new();
    probe.gate.release();
    let track = Track::new(&probe.mixer);
    track.append(
        ProbeSource {
            id: 1,
            seeks: probe.sender.clone(),
            gate: probe.gate.clone(),
        },
        false,
        || true,
    );
    track.seek(Duration::from_secs(3));
    pull(&mut output);
    assert_eq!(probe.event(), (1, Duration::from_secs(3)));
    assert_eq!(track.position(), Duration::from_secs(3));
    pull(&mut output);
    assert_eq!(track.position(), Duration::from_secs(3));
}

#[test]
fn wasapi_priority_warning_is_not_a_dead_output_loop() {
    assert!(!wasapi_backend_is_fatal(&Error::with_message(
        ErrorKind::BackendError,
        "Failed to promote audio thread to real-time priority: access denied",
    )));
    for message in [
        "IAudioClock::GetFrequency returned zero",
        "Failed to get current padding: device error",
        "Failed to get clock position: device error",
    ] {
        assert!(wasapi_backend_is_fatal(&Error::with_message(
            ErrorKind::BackendError,
            message
        )));
    }
}
