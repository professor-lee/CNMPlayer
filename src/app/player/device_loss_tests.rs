use super::OutputEvents;
use super::error_cb;
use crate::render::wake::WakeSignal;
use rodio::cpal::Error;
use rodio::cpal::ErrorKind;
use rodio::cpal::traits::HostTrait;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[test]
fn invalidation_is_sticky_until_a_new_stream_takes_over() {
    for kind in [ErrorKind::StreamInvalidated, ErrorKind::DeviceNotAvailable] {
        let output = Arc::new(OutputEvents::new(WakeSignal::default()));
        let callback = error_cb(output.clone(), rodio::cpal::default_host().id());
        callback(Error::new(kind));
        assert!(output.loss.is_lost());
        assert!(output.pause_requested.swap(false, Ordering::AcqRel));
        assert!(output.failure.lock().is_none());
        callback(Error::new(ErrorKind::DeviceChanged));
        assert!(output.loss.is_lost());
        assert!(output.pause_requested.load(Ordering::Acquire));
        let replacement = Arc::new(OutputEvents::new(output.wake.clone()));
        callback(Error::new(kind));
        assert!(!replacement.loss.is_lost());
        assert!(!replacement.pause_requested.load(Ordering::Acquire));
        assert!(replacement.failure.lock().is_none());
    }
}

#[cfg(target_os = "windows")]
#[test]
fn wasapi_backend_exit_requires_rebuild_but_priority_warning_does_not() {
    let output = Arc::new(OutputEvents::new(WakeSignal::default()));
    let callback = error_cb(output.clone(), rodio::cpal::default_host().id());
    callback(Error::with_message(
        ErrorKind::BackendError,
        "Failed to promote audio thread to real-time priority: access denied",
    ));
    assert!(output.failure.lock().is_none());
    let fatal = Error::with_message(
        ErrorKind::BackendError,
        "IAudioClock::GetFrequency returned zero",
    );
    callback(fatal.clone());
    assert_eq!(*output.failure.lock(), Some(fatal));
    assert!(output.wake.take());
}
