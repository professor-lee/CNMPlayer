//! Undo each attempted terminal transition, even when initialization or another
//! cleanup command fails. A failed flush can already have changed the terminal.
pub(crate) mod graphics;

use crossterm::cursor::Show;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use std::io::{self, Write};

pub(crate) struct TerminalGuard {
    active: bool,
    mouse: bool,
}

impl TerminalGuard {
    pub(crate) fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut guard = Self {
            active: true,
            mouse: false,
        };
        execute!(io::stdout(), EnterAlternateScreen)?;
        guard.mouse = true;
        execute!(io::stdout(), EnableMouseCapture)?;
        Ok(guard)
    }

    pub(crate) fn restore(mut self) -> io::Result<()> {
        self.active = false;
        restore(self.mouse)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = restore(self.mouse);
        }
    }
}

pub(crate) fn restore_after_panic() {
    let _ = restore(true);
}

fn restore(mouse: bool) -> io::Result<()> {
    // Result::and evaluates its argument even on error and retains the first failure.
    disable_raw_mode().and(restore_screen(&mut io::stdout(), mouse))
}

fn restore_screen(out: &mut impl Write, mouse: bool) -> io::Result<()> {
    let capture = if mouse {
        execute!(out, DisableMouseCapture)
    } else {
        Ok(())
    };
    capture
        .and(execute!(out, LeaveAlternateScreen))
        .and(execute!(out, Show))
}

#[cfg(all(test, unix))]
mod tests;
