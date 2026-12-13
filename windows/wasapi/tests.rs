use super::backend_is_fatal;
use rodio::cpal::{Error, ErrorKind};

#[test]
fn wasapi_priority_warning_is_not_a_dead_output_loop() {
    assert!(!backend_is_fatal(&Error::with_message(
        ErrorKind::BackendError,
        "Failed to promote audio thread to real-time priority: access denied",
    )));
    for message in [
        "IAudioClock::GetFrequency returned zero",
        "Failed to get current padding: device error",
        "Failed to get clock position: device error",
    ] {
        assert!(backend_is_fatal(&Error::with_message(
            ErrorKind::BackendError,
            message
        )));
    }
}
