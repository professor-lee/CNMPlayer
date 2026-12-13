use super::FRAMES_PER_PULL;
use super::IdlePump;
use super::OutputLoss;
use super::SharedSource;
use parking_lot::Mutex;
use rodio::Source;
use rodio::buffer::SamplesBuffer;
use rodio::mixer::Mixer;
use rodio::mixer::MixerSource;
use rodio::mixer::mixer;
use std::num::NonZero;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

fn shared_mixer() -> (Mixer, Arc<Mutex<MixerSource>>) {
    let (input, source) = mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
    (input, Arc::new(Mutex::new(source)))
}

#[test]
fn empty_mixer_yields_silence_instead_of_ending() {
    let (_mixer, source) = shared_mixer();
    let mut shared = SharedSource::new(source, OutputLoss::default());
    assert!((0..FRAMES_PER_PULL * 4).all(|_| shared.next() == Some(0.0)));
}

#[test]
fn reattached_stream_keeps_channel_order() {
    let (input, source) = shared_mixer();
    let frames = FRAMES_PER_PULL * 4;
    let samples: Vec<f32> = (0..frames).flat_map(|_| [1.0, -1.0]).collect();
    input.add(SamplesBuffer::new(
        NonZero::new(2).unwrap(),
        NonZero::new(48_000).unwrap(),
        samples,
    ));
    let mut old = SharedSource::new(source.clone(), OutputLoss::default());
    for _ in 0..3 {
        let _ = old.next();
    }
    drop(old);
    let mut new = SharedSource::new(source, OutputLoss::default());
    for _ in 0..FRAMES_PER_PULL {
        assert_eq!(new.next(), Some(1.0));
        assert_eq!(new.next(), Some(-1.0));
    }
}

#[test]
fn lost_device_cannot_consume_a_live_source() {
    let (input, source) = shared_mixer();
    input.add(SamplesBuffer::new(
        NonZero::new(2).unwrap(),
        NonZero::new(48_000).unwrap(),
        vec![0.75; FRAMES_PER_PULL * 2],
    ));
    let loss = OutputLoss::default();
    let mut old = SharedSource::new(source.clone(), loss.clone());
    loss.mark_lost();
    assert_eq!(old.next(), Some(0.0));
    let mut new = SharedSource::new(source, OutputLoss::default());
    assert_eq!(new.next(), Some(0.75));
}

#[test]
fn reattach_does_not_wait_for_a_blocked_idle_pull_even_when_rate_changes() {
    let channels = NonZero::new(2).unwrap();
    let rate = NonZero::new(48_000).unwrap();
    for new_rate in [48_000, 44_100] {
        let (input, source) = mixer(channels, rate);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut first = true;
        input.add(
            SamplesBuffer::new(channels, rate, vec![0.5; 48_000]).periodic_access(
                Duration::from_millis(5),
                move |_| {
                    if first {
                        first = false;
                        entered_tx.send(()).unwrap();
                        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                },
            ),
        );
        let pump = Arc::new(IdlePump::spawn(source).unwrap());
        let loss = OutputLoss::default();
        let (old, _old_output) = mixer(channels, rate);
        pump.attach(old, loss.clone(), None).unwrap();
        loss.mark_lost();
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let (new, mut new_output) = mixer(channels, NonZero::new(new_rate).unwrap());
        let (done_tx, done_rx) = mpsc::channel();
        let attaching = pump.clone();
        let handoff = std::thread::spawn(move || {
            let result = attaching.attach(new, OutputLoss::default(), None);
            done_tx.send(result).unwrap();
        });
        let result = done_rx.recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        handoff.join().unwrap();
        result.expect("handoff waited for decoder I/O").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if new_output.next().is_some_and(|sample| sample > 0.0) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "new output never attached"
            );
            std::thread::yield_now();
        }
        drop(pump);
    }
}
