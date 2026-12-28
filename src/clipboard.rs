//! Text copied on the PC is offered to the connected tablet (one direction).
//!
//! Only new copies made while a viewer is connected are sent, and content that
//! password managers mark as private is skipped.

use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use tokio::sync::broadcast;
use windows::{
    core::w,
    Win32::{
        Foundation::{HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW,
            },
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Ole::CF_UNICODETEXT,
        },
        UI::WindowsAndMessaging::{KillTimer, SetTimer},
    },
};

/// Longest text that is forwarded, in UTF-16 units.
const LIMIT: usize = 100_000;

fn channel() -> &'static broadcast::Sender<String> {
    static CHANNEL: OnceLock<broadcast::Sender<String>> = OnceLock::new();
    CHANNEL.get_or_init(|| broadcast::channel(4).0)
}

pub fn subscribe() -> broadcast::Receiver<String> {
    channel().subscribe()
}

fn read(window: HWND) -> Option<String> {
    unsafe {
        // Another program may still hold the clipboard for a moment.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(Some(window)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if !opened {
            return None;
        }
        let private = [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("Clipboard Viewer Ignore"),
        ]
        .into_iter()
        .any(|name| {
            let format = RegisterClipboardFormatW(name);
            format != 0 && IsClipboardFormatAvailable(format).is_ok()
        });
        let text = if private {
            None
        } else {
            GetClipboardData(u32::from(CF_UNICODETEXT.0))
                .ok()
                .and_then(|handle| {
                    let memory = HGLOBAL(handle.0);
                    let data = GlobalLock(memory) as *const u16;
                    if data.is_null() {
                        return None;
                    }
                    let available = (GlobalSize(memory) / 2).min(LIMIT);
                    let units = std::slice::from_raw_parts(data, available);
                    let end = units.iter().position(|&u| u == 0).unwrap_or(available);
                    let text = String::from_utf16_lossy(&units[..end]);
                    let _ = GlobalUnlock(memory);
                    Some(text)
                })
        };
        let _ = CloseClipboard();
        text.filter(|t| !t.is_empty())
    }
}

/// Timer id on the tray window.
pub const TIMER: usize = 1;

/// Called by the tray window on WM_CLIPBOARDUPDATE. Reading right away would
/// get in the way of the program that is still writing, so wait a moment.
pub fn changed(window: HWND) {
    // Without a viewer the clipboard is not even read.
    if channel().receiver_count() > 0 {
        // Setting the same timer again restarts it: several updates, one read.
        unsafe { SetTimer(Some(window), TIMER, 400, None) };
    }
}

/// The wait is over.
pub fn forward(window: HWND) {
    unsafe {
        let _ = KillTimer(Some(window), TIMER);
    }
    let Some(text) = read(window) else { return };
    // Some programs announce one copy several times.
    static LAST: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if last
        .as_ref()
        .is_some_and(|(t, at)| *t == text && at.elapsed() < Duration::from_secs(1))
    {
        return;
    }
    *last = Some((text.clone(), Instant::now()));
    let _ = channel().send(text);
}
