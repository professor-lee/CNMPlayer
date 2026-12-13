use rodio::cpal::Error;

/// CPAL 0.18.2 keeps the WASAPI output loop alive only for the priority warning.
pub(super) fn backend_is_fatal(error: &Error) -> bool {
    !error.message().is_some_and(|message| {
        message.starts_with("Failed to promote audio thread to real-time priority: ")
    })
}

#[cfg(test)]
#[path = "wasapi/tests.rs"]
mod tests;
