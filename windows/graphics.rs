//! Windows Terminal 和 conhost 都可能没有 TERM。VT 输出可用时以 DA1 为准，
//! 不从 WT_SESSION 推断 SIXEL。只消费确认过的回复，原生用户事件交给 crossterm 解码。

use crossterm::event::{self, Event};
use std::io::{self, Write};
use std::time::Duration;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, INPUT_RECORD, KEY_EVENT,
    PeekConsoleInputW, ReadConsoleInputW, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

pub(super) fn supports_vt() -> bool {
    let mut mode = 0;
    (unsafe { GetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), &mut mode) != 0 })
        && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
}

pub(super) fn send(request: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(request)?;
    out.flush()
}

pub(super) fn read(out: &mut [u8], wait: Duration, events: &mut Vec<Event>) -> io::Result<usize> {
    // SAFETY: 控制台句柄由进程持有，不改变模式，不关闭句柄。
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    match unsafe { WaitForSingleObject(input, wait.as_micros().div_ceil(1000) as u32) } {
        WAIT_TIMEOUT => return Ok(0),
        WAIT_OBJECT_0 => {}
        _ => return Err(io::Error::last_os_error()),
    }
    let mut records = [INPUT_RECORD::default(); 256];
    let mut count = 0;
    let capacity = records.len() as u32;
    if unsafe { PeekConsoleInputW(input, records.as_mut_ptr(), capacity, &mut count) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut len = 0;
    let mut partial = false;
    for (i, record) in records[..count as usize].iter().enumerate() {
        partial = false;
        if u32::from(record.EventType) != KEY_EVENT || len == out.len() {
            break;
        }
        // SAFETY: EventType 已判定为 KEY_EVENT，W 版本的接口填充 UnicodeChar。
        let key = unsafe { record.Event.KeyEvent };
        let ch = unsafe { key.uChar.UnicodeChar };
        if key.bKeyDown == 0 || ch == 0 {
            if len == 0 {
                break;
            }
            partial = true;
            continue;
        }
        if ch > 127 || (len == 0 && ch != 27) {
            break;
        }
        out[len] = ch as u8;
        len += 1;
        match &out[..len] {
            [27] | [27, b'[' | b']' | b'_' | b'P'] => {
                partial = true;
                continue;
            }
            [27, b'[', .., last] if !matches!(*last, b'c' | b't' | b'n') => {
                if !last.is_ascii_digit() && !matches!(*last, b';' | b'?') {
                    break;
                }
                partial = true;
                continue;
            }
            [27, b']' | b'_' | b'P', ..] => {
                if !out[..len].ends_with(b"\x1b\\") && ch != 7 {
                    partial = true;
                    continue;
                }
            }
            [27, b'[', ..] => {}
            _ => break,
        }
        // 仅在 Peek 已看到完整回复且尚未创建 EventStream（唯一读者）时才移除。
        // 一些宿主会把同一字符拆成按下与释放两条记录，不把尾部释放事件回放为用户键。
        let mut n = (i + 1) as u32;
        if n < count && u32::from(records[n as usize].EventType) == KEY_EVENT {
            let next = unsafe { records[n as usize].Event.KeyEvent };
            if next.bKeyDown == 0 && next.wVirtualKeyCode == key.wVirtualKeyCode {
                n += 1;
            }
        }
        let mut taken = 0;
        if unsafe { ReadConsoleInputW(input, records.as_mut_ptr(), n, &mut taken) } == 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(len);
    }
    if partial && count < capacity {
        // 不取出半截前缀。队首仍可读，短暂让出线程后按同一绝对期限重试。
        std::thread::sleep(Duration::from_millis(1).min(wait));
        return Err(io::ErrorKind::Interrupted.into());
    }
    // 非回复保留原生修饰键、方向键和鼠标。poll 成功保证 read 不阻塞。
    if event::poll(Duration::ZERO)? {
        events.push(event::read()?);
    }
    Err(io::ErrorKind::Interrupted.into())
}
