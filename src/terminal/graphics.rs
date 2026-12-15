//! 在 raw mode 和备用屏幕中、唯一输入源 EventStream 创建前探测一次。
//! DA1 放在 Kitty 查询之后，DSR 是整批回复的结束标记。绝对期限之后不再读 stdin；
//! 超时的半截回复不当作按键，迟到的字节仍可能进入 EventStream。普通文本、Alt、
//! CSI/SS3 键和 SGR 鼠标按到达顺序回放，不尝试协商扩展键盘协议。

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "../../windows/graphics.rs"]
mod platform;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Capabilities {
    /// 纯控制台（强制 Off），不是泛指 PTY。
    pub(crate) tty: bool,
    pub(crate) kitty: bool,
    pub(crate) iterm2: bool,
    pub(crate) sixel: bool,
    /// 字符格像素宽、高。
    pub(crate) cell: (u16, u16),
    pub(crate) tmux: bool,
}

const TIMEOUT: Duration = Duration::from_millis(150);
const QUERY: &str = concat!(
    "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
    "\x1b[>q\x1b]1337;Capabilities\x1b\\",
    "\x1b[16t\x1b[c\x1b[5n",
);
// Pre-0.50 Kitty logs a malformed command for e=T. Query it only when the
// transmission worked but we cannot establish support from the host/version.
const PLACEHOLDER_QUERY: &str = "\x1b_Ga=q,i=32,e=T,U=1\x1b\\\x1b[5n";

pub(crate) fn detect() -> (Capabilities, Vec<Event>) {
    let mut probe = Probe::environment(|name| std::env::var(name).ok());
    let mut events = Vec::new();
    #[cfg(windows)]
    if !platform::supports_vt() {
        probe.caps.tty = true;
    }
    if probe.caps.tty || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        let caps = Capabilities {
            tty: probe.caps.tty,
            cell: probe.caps.cell,
            ..Capabilities::default()
        };
        return (caps, events);
    }
    probe.caps.refresh_size();
    if !probe.blocked
        && let Err(err) = exchange(&mut probe, &mut events)
    {
        log::debug!("terminal graphics query: {err}");
    }
    (probe.finish(), events)
}

impl Capabilities {
    pub(crate) fn refresh_size(&mut self) {
        if let Ok(size) = crossterm::terminal::window_size()
            && let (Some(w), Some(h)) = (
                size.width.checked_div(size.columns),
                size.height.checked_div(size.rows),
            )
            && (1..=512).contains(&w)
            && (1..=512).contains(&h)
        {
            self.cell = (w, h);
        }
    }
}

#[derive(Default)]
struct Probe {
    caps: Capabilities,
    blocked: bool,
    no_color: bool,
    transmission: Option<bool>,
    placeholders: Option<bool>,
    legacy_kitty: bool,
    da1: Option<bool>,
    file: Option<bool>,
}

impl Probe {
    fn environment(env: impl Fn(&str) -> Option<String>) -> Self {
        let get = |name| env(name).filter(|value| !value.trim().is_empty());
        let mut probe = Self::default();
        probe.caps.cell = (8, 16);
        let term = get("TERM").unwrap_or_default().to_ascii_lowercase();
        if matches!(term.as_str(), "linux" | "dumb" | "cons25") {
            probe.caps.tty = true;
            return probe;
        }
        // Kitty placeholder IDs use the foreground RGB. Crossterm suppresses
        // that channel for any nonempty NO_COLOR, including whitespace.
        probe.no_color = env("NO_COLOR").is_some_and(|value| !value.is_empty());
        let program = get("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
        probe.caps.tmux = get("TMUX").is_some() || term.starts_with("tmux") || program == "tmux";
        // screen 不支持我们的 tmux 包装；SSH 和 tmux 的环境可能来自另一次连接。
        probe.blocked = !probe.caps.tmux && (term.starts_with("screen") || get("STY").is_some());
        if probe.blocked
            || probe.caps.tmux
            || ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "ZELLIJ"]
                .iter()
                .any(|name| get(name).is_some())
        {
            return probe;
        }
        let (sixel, file) = features(&get("TERM_FEATURES").unwrap_or_default());
        let wezterm = program == "wezterm" || get("WEZTERM_PANE").is_some();
        probe.caps.sixel =
            sixel || term.split('-').any(|s| s == "sixel") || wezterm || program == "mlterm";
        probe.caps.iterm2 = file
            || wezterm
            || matches!(program.as_str(), "iterm.app" | "iterm2" | "mintty")
            || get("LC_TERMINAL").is_some_and(|s| s.eq_ignore_ascii_case("iterm2"));
        // WezTerm、Konsole 的传统 a=q 也会成功，但不代表能绘制占位符。
        probe.legacy_kitty = !wezterm
            && get("KONSOLE_VERSION").is_none()
            && (matches!(term.as_str(), "xterm-kitty" | "xterm-ghostty")
                || matches!(program.as_str(), "kitty" | "ghostty")
                || get("KITTY_WINDOW_ID").is_some());
        probe.caps.kitty = probe.legacy_kitty;
        probe
    }

    fn needs_placeholder_query(&self) -> bool {
        !self.no_color
            && self.transmission == Some(true)
            && !self.legacy_kitty
            && self.placeholders.is_none()
    }

    fn finish(mut self) -> Capabilities {
        // Kitty 规定 a=q 必须先于 DA1 回答。收到 DA1 而没有传输回复，即为不支持。
        let transmitted = self
            .transmission
            .unwrap_or(self.da1.is_none() && self.caps.kitty);
        self.caps.kitty =
            !self.no_color && transmitted && self.placeholders.unwrap_or(self.legacy_kitty);
        if let Some(sixel) = self.da1 {
            self.caps.sixel = sixel;
        }
        if let Some(file) = self.file {
            self.caps.iterm2 = file;
        }
        self.caps
    }

    fn set_cell(&mut self, width: u16, height: u16) {
        if (1..=512).contains(&width) && (1..=512).contains(&height) {
            self.caps.cell = (width, height);
        }
    }

    fn parse(&mut self, bytes: &[u8], events: &mut Vec<Event>) {
        let text = String::from_utf8_lossy(bytes);
        let mut rest = text.as_ref();
        while let Some(ch) = rest.chars().next() {
            rest = &rest[ch.len_utf8()..];
            if ch != '\x1b' {
                events.push(text_key(ch, KeyModifiers::NONE));
                continue;
            }
            if let Some(body) = rest.strip_prefix('[') {
                let Some(end) = body.find(|c: char| !(' '..='?').contains(&c)) else {
                    break;
                };
                let (params, tail) = body.split_at(end);
                let final_byte = tail.as_bytes()[0];
                if !(0x40..=0x7e).contains(&final_byte) {
                    rest = tail;
                    continue;
                }
                rest = &tail[1..];
                match final_byte {
                    b'c' if params.starts_with('?') => {
                        // DA1 的首项是设备类型，后续参数才是功能码。
                        self.da1 = Some(params[1..].split(';').skip(1).any(|p| p == "4"));
                    }
                    b't' => {
                        if let Some((h, w)) =
                            params.strip_prefix("6;").and_then(|p| p.split_once(';'))
                            && let (Ok(w), Ok(h)) = (w.parse(), h.parse())
                        {
                            self.set_cell(w, h);
                        }
                    }
                    b'n' => {}
                    _ => events.extend(control_key(params, final_byte)),
                }
            } else if rest.starts_with("_G")
                || rest.starts_with("]1337;")
                || rest.starts_with("P>|")
            {
                let Some(end) = rest.find(['\x07', '\x1b']) else {
                    break;
                };
                let (body, tail) = rest.split_at(end);
                if let Some(next) = tail
                    .strip_prefix("\x1b\\")
                    .or_else(|| tail.strip_prefix('\x07'))
                {
                    self.report(body);
                    rest = next;
                } else {
                    // 中断的回复后面仍可能有完整按键。
                    rest = tail;
                }
            } else if rest.starts_with('O')
                && let Some(&code) = rest.as_bytes().get(1)
                && let Some(event) = control_key("", code)
            {
                events.push(event);
                rest = &rest[2..];
            } else if let Some(alt) = rest.chars().next().filter(|&c| c != '\x1b') {
                events.push(text_key(alt, KeyModifiers::ALT));
                rest = &rest[alt.len_utf8()..];
            } else {
                events.push(Event::Key(KeyCode::Esc.into()));
            }
        }
    }

    fn report(&mut self, body: &str) {
        if let Some((params, status)) = body.strip_prefix("_G").and_then(|s| s.split_once(';')) {
            let has = |field: &str| params.split(',').any(|p| p == field);
            if has("i=31") {
                self.transmission = Some(status == "OK");
            } else if has("i=32") && has("e=T") {
                self.placeholders = Some(status == "OK" && has("U=1"));
            }
        } else if let Some(value) = body.strip_prefix("]1337;Capabilities=") {
            let (sixel, file) = features(value);
            self.caps.sixel = sixel;
            self.file = Some(file);
        } else if let Some(name) = body.strip_prefix("P>|") {
            let name = name.to_ascii_lowercase();
            // Kitty 0.28 引入占位符，0.50 才引入 e=T 查询。
            let version = name
                .trim_start_matches("kitty")
                .trim_start_matches(['(', ' ']);
            self.caps.kitty = false;
            self.legacy_kitty = name.starts_with("ghostty")
                || (name.starts_with("kitty")
                    && version.split_once('.').is_some_and(|(major, rest)| {
                        let minor = rest.split('.').next().and_then(|s| s.parse::<u16>().ok());
                        major.parse::<u16>().is_ok_and(|n| n > 0) || minor.is_some_and(|n| n >= 28)
                    }));
            if name.starts_with("kitty")
                || name.starts_with("wezterm")
                || name.starts_with("konsole")
            {
                self.placeholders.get_or_insert(self.legacy_kitty);
            }
            self.caps.iterm2 = ["iterm2", "wezterm", "mintty"]
                .iter()
                .any(|prefix| name.starts_with(*prefix));
        }
    }
}

/// Feature Reporting：连续的大写开头的码，整数值属于前一个码；非字母数字结束整串。
fn features(value: &str) -> (bool, bool) {
    let mut bytes = value.as_bytes();
    let (mut sixel, mut file) = (false, false);
    while bytes.first().is_some_and(u8::is_ascii_uppercase) {
        let n = 1 + bytes[1..]
            .iter()
            .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            .count();
        match &bytes[..n] {
            b"Sx" => sixel = true,
            b"F" => file = true,
            _ => {}
        }
        bytes = &bytes[n..];
    }
    (sixel, file)
}

fn exchange(probe: &mut Probe, events: &mut Vec<Event>) -> io::Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    #[cfg(unix)]
    let _input = platform::Nonblocking::new(libc::STDIN_FILENO)?;
    #[cfg(unix)]
    let _output = platform::Nonblocking::new(libc::STDOUT_FILENO)?;
    let mut ask = |probe: &mut Probe, query: &str| -> io::Result<()> {
        let mut buffer = [0; 2048];
        if probe.caps.tmux {
            // 只探测经透传能到达的外层终端，不读取/修改 tmux 配置。
            let mut wrapped = String::with_capacity(2 * query.len() + 10);
            wrapped.push_str("\x1bPtmux;");
            for ch in query.chars() {
                if ch == '\x1b' {
                    wrapped.push(ch);
                }
                wrapped.push(ch);
            }
            wrapped.push_str("\x1b\\");
            platform::send(wrapped.as_bytes())?;
        } else {
            platform::send(query.as_bytes())?;
        }
        let n = collect(&mut buffer, deadline, Instant::now, |out, wait| {
            platform::read(out, wait, events)
        });
        probe.parse(&buffer[..n], events);
        Ok(())
    };
    ask(probe, QUERY)?;
    if probe.needs_placeholder_query() && Instant::now() < deadline {
        ask(probe, PLACEHOLDER_QUERY)?;
    }
    Ok(())
}

fn collect(
    buffer: &mut [u8],
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut read: impl FnMut(&mut [u8], Duration) -> io::Result<usize>,
) -> usize {
    let mut used: usize = 0;
    while used < buffer.len() {
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            break;
        }
        match read(&mut buffer[used..], remaining) {
            Ok(0) => break,
            Ok(count) => {
                let start = used.saturating_sub(3);
                used += count;
                if buffer[start..used].windows(4).any(|s| s == b"\x1b[0n") {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    used
}

#[cfg(unix)]
mod platform {
    use super::*;

    pub(super) struct Nonblocking(libc::c_int, libc::c_int);

    impl Nonblocking {
        pub(super) fn new(fd: libc::c_int) -> io::Result<Self> {
            // SAFETY: 只使用标准流借来的有效 fd；先确定可还原，再修改标志。
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(fd, flags))
        }
    }

    impl Drop for Nonblocking {
        fn drop(&mut self) {
            unsafe { libc::fcntl(self.0, libc::F_SETFL, self.1) };
        }
    }

    pub(super) fn send(request: &[u8]) -> io::Result<()> {
        // 直接写非阻塞 fd，背压失败时不能把查询留在 stdout 的全局行缓冲中。
        let n = unsafe { libc::write(libc::STDOUT_FILENO, request.as_ptr().cast(), request.len()) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize != request.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }

    pub(super) fn read(out: &mut [u8], wait: Duration, _: &mut Vec<Event>) -> io::Result<usize> {
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll 只借用一个 pollfd，read 的目标长度等于切片余量。
        let millis = wait.as_micros().div_ceil(1000) as libc::c_int;
        let ready = unsafe { libc::poll(&mut fd, 1, millis) };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        if fd.revents & libc::POLLIN == 0 {
            return Ok(0);
        }
        let n = unsafe { libc::read(fd.fd, out.as_mut_ptr().cast(), out.len()) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

fn text_key(ch: char, mut modifiers: KeyModifiers) -> Event {
    let code = match ch {
        '\r' => KeyCode::Enter,
        '\t' => KeyCode::Tab,
        '\x7f' => KeyCode::Backspace,
        '\0'..='\x1a' | '\x1c'..='\x1f' => {
            modifiers |= KeyModifiers::CONTROL;
            KeyCode::Char(match ch as u8 {
                0 => ' ',
                n @ 1..=26 => (b'a' + n - 1) as char,
                n => (b'4' + n - 28) as char,
            })
        }
        _ => {
            if ch.is_ascii_uppercase() {
                modifiers |= KeyModifiers::SHIFT;
            }
            KeyCode::Char(ch)
        }
    };
    Event::Key(KeyEvent::new(code, modifiers))
}

fn modifiers(bits: u8) -> KeyModifiers {
    // xterm: Shift, Alt, Ctrl, Super；crossterm 的 Alt 和 Ctrl 位相反。
    let mut result = KeyModifiers::NONE;
    for (bit, flag) in [
        (1, KeyModifiers::SHIFT),
        (2, KeyModifiers::ALT),
        (4, KeyModifiers::CONTROL),
        (8, KeyModifiers::SUPER),
    ] {
        if bits & bit != 0 {
            result |= flag;
        }
    }
    result
}

fn control_key(params: &str, code: u8) -> Option<Event> {
    if let Some(sgr) = params.strip_prefix('<') {
        let mut parts = sgr.split(';');
        let b = parts.next()?.parse::<u8>().ok()?;
        let button = match b & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            _ => MouseButton::Right,
        };
        let kind = match (code, b & 0x63) {
            (b'M', 64) => MouseEventKind::ScrollUp,
            (b'M', 65) => MouseEventKind::ScrollDown,
            (b'M', 35) => MouseEventKind::Moved,
            (b'M', 32..=34) => MouseEventKind::Drag(button),
            (b'M', 0..=2) => MouseEventKind::Down(button),
            (b'm', 0..=2) => MouseEventKind::Up(button),
            _ => return None,
        };
        return Some(Event::Mouse(MouseEvent {
            kind,
            column: parts.next()?.parse::<u16>().ok()?.checked_sub(1)?,
            row: parts.next()?.parse::<u16>().ok()?.checked_sub(1)?,
            modifiers: modifiers((b >> 2) & 7),
        }));
    }
    let (first, mods) = params.split_once(';').unwrap_or((params, "1"));
    let bits = mods.parse::<u8>().ok()?.checked_sub(1)?;
    let mut modifiers = modifiers(bits);
    let code = match code {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'P'..=b'S' => KeyCode::F(1 + code - b'P'),
        b'u' => match char::from_u32(first.parse().ok()?)? {
            '\r' => KeyCode::Enter,
            '\x1b' => KeyCode::Esc,
            '\t' => KeyCode::Tab,
            '\x7f' => KeyCode::Backspace,
            ch => KeyCode::Char(ch),
        },
        b'Z' => {
            modifiers |= KeyModifiers::SHIFT;
            KeyCode::BackTab
        }
        b'~' => match first.parse::<u8>().ok()? {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            n @ 11..=15 => KeyCode::F(n - 10),
            n @ 17..=21 => KeyCode::F(n - 11),
            n @ 23..=24 => KeyCode::F(n - 12),
            _ => return None,
        },
        _ => return None,
    };
    Some(Event::Key(KeyEvent::new(code, modifiers)))
}
