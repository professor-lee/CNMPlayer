use super::*;

fn resolve(vars: &[(&str, &str)], bytes: &[u8]) -> (Capabilities, Vec<Event>) {
    let mut probe = Probe::environment(|key| {
        vars.iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
    });
    let mut events = Vec::new();
    probe.parse(bytes, &mut events);
    (probe.finish(), events)
}

#[test]
fn mixed_feature_codes_are_exact_and_stop_at_extensions() {
    let (caps, _) = resolve(&[("TERM_FEATURES", "T3CwUw12SxFNo")], b"");
    assert!(caps.sixel && caps.iterm2 && !caps.kitty);
    for value in ["SxxFooF1Sx2", "Cw:SxF", "Gs+FSx", "SixelFile"] {
        let (caps, _) = resolve(&[("TERM_FEATURES", value)], b"");
        assert!(!caps.sixel && !caps.iterm2, "{value}");
    }
}

#[test]
fn stale_emulator_markers_never_override_a_console() {
    for term in ["linux", "dumb", "cons25"] {
        let (caps, _) = resolve(
            &[
                ("TERM", term),
                ("KITTY_WINDOW_ID", "1"),
                ("TERM_FEATURES", "FSx"),
            ],
            b"",
        );
        assert!(caps.tty && !caps.iterm2 && !caps.kitty && !caps.sixel);
        assert!(caps.cell.0 > 0 && caps.cell.1 > 0);
    }
    let (caps, _) = resolve(&[("WT_SESSION", "session")], b"");
    assert!(!caps.tty && !caps.sixel);
    let (caps, _) = resolve(&[("WT_SESSION", "session")], b"\x1b[?61;4;6;22c");
    assert!(caps.sixel && !caps.tty);
}

#[test]
fn da1_device_class_is_not_a_sixel_feature() {
    for (reply, supported) in [
        ("\x1b[?4c", false),
        ("\x1b[?4;1;14c", false),
        ("\x1b[?4;4c", true),
        ("\x1b[?62;1;4c", true),
    ] {
        let (caps, events) = resolve(&[("TERM_FEATURES", "Sx")], reply.as_bytes());
        assert_eq!(caps.sixel, supported, "{reply:?}");
        assert!(events.is_empty());
    }
}

#[test]
fn remote_and_multiplexed_sessions_require_live_evidence() {
    for context in [
        ("TMUX", "session"),
        ("SSH_TTY", "pts"),
        ("SSH_CONNECTION", "remote"),
        ("ZELLIJ", "0"),
    ] {
        let vars = [context, ("TERM", "xterm-kitty"), ("TERM_FEATURES", "SxF")];
        let (silent, _) = resolve(&vars, b"");
        assert_eq!(silent.tmux, context.0 == "TMUX");
        assert!(!silent.tty && !silent.kitty && !silent.sixel && !silent.iterm2);
        let (live, events) = resolve(&vars, b"\x1b]1337;Capabilities=T3F\x1b\\\x1b[?62;4c\x1b[0n");
        assert!(live.iterm2 && live.sixel && !live.kitty);
        assert!(events.is_empty());
    }
    let (screen, _) = resolve(
        &[("TERM", "screen-256color"), ("TERM_FEATURES", "SxF")],
        b"",
    );
    assert!(!screen.tmux && !screen.iterm2 && !screen.sixel);
}

#[test]
fn feature_probe_is_needed_only_for_unidentified_graphics_terminals() {
    for (name, expected) in [
        ("kitty(0.49.2)", false),
        ("kitty(0.27.0)", false),
        ("WezTerm 20240203", false),
        ("other", true),
    ] {
        let mut probe = Probe::environment(|_| None);
        let reply = format!("\x1b_Gi=31;OK\x1b\\\x1bP>|{name}\x1b\\\x1b[?62c");
        probe.parse(reply.as_bytes(), &mut Vec::new());
        assert_eq!(probe.needs_placeholder_query(), expected, "{name}");
        if expected {
            probe.parse(b"\x1b_Gi=32,e=T,U=1;OK\x1b\\", &mut Vec::new());
            assert!(probe.finish().kitty);
        }
    }
}

#[test]
fn kitty_requires_transmission_and_placeholder_support() {
    let rgb = b"\x1b_Gi=31;OK\x1b\\";
    assert!(!resolve(&[("TERM_PROGRAM", "WezTerm")], rgb).0.kitty);
    assert!(!resolve(&[], rgb).0.kitty);
    let bytes = b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32,e=T,U=1;OK\x1b\\\x1b[?62;4c";
    let (caps, events) = resolve(&[("TERM", "tmux-256color")], bytes);
    assert!(caps.kitty && caps.sixel && caps.tmux);
    assert!(events.is_empty());
    for (name, expected) in [
        ("kitty(0.27.1)", false),
        ("kitty(0.28.0)", true),
        ("WezTerm 20240203", false),
        ("Konsole 24.08", false),
    ] {
        let reply = format!("\x1b_Gi=31;OK\x1b\\\x1bP>|{name}\x1b\\\x1b[?62c");
        assert_eq!(resolve(&[], reply.as_bytes()).0.kitty, expected, "{name}");
    }
}

#[test]
fn no_color_disables_only_kitty_even_after_positive_live_replies() {
    use crate::data::config::{Config, GraphicsProtocol};
    let replies =
        b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32,e=T,U=1;OK\x1b\\\x1b]1337;Capabilities=F\x07\x1b[?62;4c";
    for value in ["1", "0", " "] {
        let vars = [("TERM", "xterm-kitty"), ("NO_COLOR", value)];
        assert!(!resolve(&vars, b"").0.kitty);
        let (caps, _) = resolve(&[("SSH_TTY", "pts"), ("NO_COLOR", value)], replies);
        assert!(caps.iterm2 && caps.sixel && !caps.kitty);
        let mut config = Config {
            terminal: caps,
            graphics_protocol: GraphicsProtocol::Kitty,
            ..Config::default()
        };
        assert_eq!(config.cover_protocol(), GraphicsProtocol::Halfblocks);
        assert_eq!(config.graphics_protocol, GraphicsProtocol::Kitty);
        config.cycle_graphics(1);
        assert_eq!(config.cover_protocol(), GraphicsProtocol::Iterm2);
    }
    assert!(resolve(&[("NO_COLOR", "")], replies).0.kitty);
}

#[test]
fn explicit_negative_replies_win_over_environment() {
    let vars = [("TERM", "xterm-kitty"), ("TERM_FEATURES", "FSx")];
    let (caps, events) = resolve(
        &vars,
        b"\x1b_Gi=31;EINVAL:bad\x1b\\\x1b]1337;Capabilities=T3\x07\x1b[?64;14;42c",
    );
    assert!(!caps.kitty && !caps.iterm2 && !caps.sixel);
    assert!(events.is_empty());
    for response in [
        "\x1b_Gi=31;OK\x1b\\\x1b_Gi=32,e=T;OK\x1b\\",
        "\x1b_Gi=99;OK\x1b\\\x1b[?62c",
    ] {
        assert!(!resolve(&vars, response.as_bytes()).0.kitty);
    }
}

#[test]
fn truncated_replies_and_bad_geometry_do_not_invent_keys_or_zero_cells() {
    for reply in [
        "\x1b[?62;4",
        "\x1b_Gi=31;OK",
        "\x1b]1337;Capabilities=F",
        "\x1b[6;0;10t",
        "\x1b[6;65535;10t",
    ] {
        let (caps, events) = resolve(&[], reply.as_bytes());
        assert!(events.is_empty(), "{reply:?}");
        assert!(!caps.sixel && !caps.kitty && !caps.iterm2);
        assert!(caps.cell.0 > 0 && caps.cell.1 > 0);
    }
}

#[test]
fn split_responses_preserve_input_order_and_stop_at_status() {
    let mut chunks: &[&[u8]] = &[
        b"\x1b\x1b[",
        b"A\x1b[?62;",
        b"4c\x1b[6;19;9t\x1b\x03\x1b[1;5D",
        "中\x1bOP\x1b[<0;12;7M\x1b[0".as_bytes(),
        b"n",
        b"q",
    ];
    let start = Instant::now();
    let mut buffer = [0; 128];
    let n = collect(
        &mut buffer,
        start + TIMEOUT,
        || start,
        |out, _| {
            let chunk = chunks[0];
            chunks = &chunks[1..];
            out[..chunk.len()].copy_from_slice(chunk);
            Ok(chunk.len())
        },
    );
    let (caps, events) = resolve(&[], &buffer[..n]);
    assert!(caps.sixel);
    assert_eq!(caps.cell, (9, 19));
    assert_eq!(chunks, &[b"q".as_slice()]);
    assert_eq!(
        events,
        [
            Event::Key(KeyCode::Esc.into()),
            Event::Key(KeyCode::Up.into()),
            Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::ALT | KeyModifiers::CONTROL,
            )),
            Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)),
            Event::Key(KeyCode::Char('中').into()),
            Event::Key(KeyCode::F(1).into()),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 11,
                row: 6,
                modifiers: KeyModifiers::NONE,
            }),
        ]
    );
}

#[test]
fn early_extended_keys_keep_control_and_alt_modifiers() {
    let (_, events) = resolve(&[], b"\x1b[99;7u\x1b[0n");
    assert_eq!(
        events,
        [Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        ))]
    );
}

#[test]
fn continuous_input_cannot_extend_the_absolute_deadline() {
    let start = Instant::now();
    let step = Duration::from_millis(40);
    let mut now = start;
    let mut buffer = [0; 16];
    let n = collect(
        &mut buffer,
        start + step * 3,
        || {
            let current = now;
            now += step;
            current
        },
        |out, remaining| {
            assert!(!remaining.is_zero());
            out[0] = b'x';
            Ok(1)
        },
    );
    assert_eq!(&buffer[..n], b"xxx");
}
