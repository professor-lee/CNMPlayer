use super::restore_screen;
use std::io::{self, Write};

#[derive(Default)]
struct BrokenFirstFlush {
    writes: Vec<u8>,
    flushes: usize,
}

impl Write for BrokenFirstFlush {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.flushes == 1 {
            return Err(io::Error::other("first flush"));
        }
        Ok(())
    }
}

#[test]
fn failed_mouse_cleanup_still_exits_alternate_screen_and_shows_cursor() {
    let mut out = BrokenFirstFlush::default();
    let error = restore_screen(&mut out, true).unwrap_err();
    assert_eq!(error.to_string(), "first flush");
    assert!(out.writes.ends_with(b"\x1b[?1049l\x1b[?25h"));
}

#[test]
fn failed_screen_entry_does_not_touch_mouse_capture() {
    let mut out = Vec::new();
    restore_screen(&mut out, false).unwrap();
    assert_eq!(out, b"\x1b[?1049l\x1b[?25h");
}
