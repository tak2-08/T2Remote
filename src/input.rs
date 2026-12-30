//! Turns messages from the phone into Windows input, and tells the phone
//! whether a point on screen is a text field (so it can open its keyboard).

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;
use crate::{display, stats};
use windows::{
    core::Interface,
    Win32::{
        Foundation::POINT,
        System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
        UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Message {
    // Coordinates are fractions (0..1) of the streamed monitor.
    Move { x: f64, y: f64 },
    Tap { x: f64, y: f64 },
    Right { x: f64, y: f64 },
    Down { x: f64, y: f64 },
    Up,
    /// Wheel units (120 = one notch); positive is up / right.
    Scroll { x: f64, y: f64, dx: i32, dy: i32 },
    Text { s: String },
    Key {
        k: String,
        #[serde(default)]
        mods: Vec<String>,
        #[serde(default)]
        n: Option<u32>,
    },
    /// "Is there a text field here?" asked while the finger is still down.
    Probe {
        id: u32,
        /// Absent: at the cursor (trackpad).
        x: Option<f64>,
        y: Option<f64>,
    },
    Cursor,
    // Trackpad: everything happens at the PC's own cursor. `dx`/`dy` are
    // fractions of the streamed monitor.
    Rel { dx: f64, dy: f64 },
    Click {
        #[serde(default)]
        right: bool,
    },
    Press,
    Wheel { dx: i32, dy: i32 },
    /// Which monitors are there, and switch to one of them.
    Displays,
    Display {
        id: String,
        #[serde(default)]
        w: u32,
        #[serde(default)]
        h: u32,
    },
    Stats { on: bool },
}

type Reply = UnboundedSender<String>;

/// True while the phone holds the left button, so a lost connection can release it.
static HELD: AtomicBool = AtomicBool::new(false);
/// The session whose input is accepted.
static CURRENT: AtomicU64 = AtomicU64::new(0);

pub fn set_session(session: u64) {
    // Whatever the last viewer was dragging ends with it.
    if CURRENT.swap(session, Ordering::SeqCst) != session {
        release();
    }
}

pub fn session() -> u64 {
    CURRENT.load(Ordering::SeqCst)
}

#[derive(Clone, Copy)]
struct Monitor {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

/// The streamed monitor. Cached briefly: pointer messages arrive every frame.
fn monitor() -> Option<Monitor> {
    static CACHE: Mutex<Option<(u64, Instant, Monitor)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    let version = display::version();
    if let Some((v, at, m)) = *cache {
        if v == version && at.elapsed() < Duration::from_millis(500) {
            return Some(m);
        }
    }
    let target = display::target()?;
    let m = Monitor {
        left: f64::from(target.left),
        top: f64::from(target.top),
        width: f64::from((target.width - 1).max(1)),
        height: f64::from((target.height - 1).max(1)),
    };
    *cache = Some((version, Instant::now(), m));
    Some(m)
}

/// Moves the cursor by a fraction of the streamed monitor and stays on it.
fn move_by(dx: f64, dy: f64) -> Option<INPUT> {
    let m = monitor()?;
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok()?;
    let x = (f64::from(p.x) - m.left) / m.width;
    let y = (f64::from(p.y) - m.top) / m.height;
    move_to(x + dx, y + dy)
}

fn click(right: bool) -> [INPUT; 2] {
    let (down, up) = if right {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };
    [mouse(0, 0, 0, down), mouse(0, 0, 0, up)]
}

fn wheel(dx: i32, dy: i32, events: &mut Vec<INPUT>) {
    if dy != 0 {
        events.push(mouse(0, 0, dy.clamp(-2400, 2400), MOUSEEVENTF_WHEEL));
    }
    if dx != 0 {
        events.push(mouse(0, 0, dx.clamp(-2400, 2400), MOUSEEVENTF_HWHEEL));
    }
}

fn send_displays(reply: &Reply) {
    let current = display::target().map(|m| m.name);
    let all = display::monitors();
    let only_virtual = !all.iter().any(|m| m.attached && !m.virtual_screen);
    let list: Vec<_> = all
        .into_iter()
        .filter(|m| m.attached && (only_virtual || !m.virtual_screen))
        .map(|m| {
            json!({
                "id": m.name, "width": m.width, "height": m.height,
                "primary": m.primary, "current": Some(&m.name) == current.as_ref(),
            })
        })
        .collect();
    let virtual_screen = display::monitors().into_iter().find(|m| m.virtual_screen);
    let extended = display::is_extended();
    let message = json!({
        "t": "displays", "list": list,
        "virtual": virtual_screen.is_some(), "extended": extended,
    });
    let _ = reply.send(message.to_string());
}

fn pixel(x: f64, y: f64) -> Option<POINT> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let m = monitor()?;
    Some(POINT {
        x: (m.left + x.clamp(0.0, 1.0) * m.width).round() as i32,
        y: (m.top + y.clamp(0.0, 1.0) * m.height).round() as i32,
    })
}

pub fn send(events: &[INPUT]) {
    if !events.is_empty() {
        unsafe {
            SendInput(events, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

pub fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Moves to a point; SendInput absolute coordinates span the virtual desktop.
fn move_to(x: f64, y: f64) -> Option<INPUT> {
    let p = pixel(x, y)?;
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let scale = |v: i32, origin: i32, size: i32| {
        (f64::from(v - origin) * 65535.0 / f64::from((size - 1).max(1))).round() as i32
    };
    Some(mouse(
        scale(p.x, left, width),
        scale(p.y, top, height),
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    ))
}

pub fn keyboard(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Types text as Unicode, independent of the PC's keyboard layout and IME.
fn text(s: &str) {
    let mut events = Vec::new();
    for unit in s.encode_utf16() {
        if unit == u16::from(b'\n') {
            events.push(keyboard(VK_RETURN, 0, KEYBD_EVENT_FLAGS(0)));
            events.push(keyboard(VK_RETURN, 0, KEYEVENTF_KEYUP));
        } else {
            events.push(keyboard(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE));
            events.push(keyboard(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
    }
    send(&events);
}

/// Virtual key and whether it is an "extended" key.
fn virtual_key(name: &str) -> Option<(VIRTUAL_KEY, bool)> {
    Some(match name {
        "enter" => (VK_RETURN, false),
        "backspace" => (VK_BACK, false),
        "tab" => (VK_TAB, false),
        "esc" => (VK_ESCAPE, false),
        "space" => (VK_SPACE, false),
        "delete" => (VK_DELETE, true),
        "left" => (VK_LEFT, true),
        "right" => (VK_RIGHT, true),
        "up" => (VK_UP, true),
        "down" => (VK_DOWN, true),
        "home" => (VK_HOME, true),
        "end" => (VK_END, true),
        "pageup" => (VK_PRIOR, true),
        "pagedown" => (VK_NEXT, true),
        "win" => (VK_LWIN, true),
        "hangul" => (VK_HANGUL, false),
        "playpause" => (VK_MEDIA_PLAY_PAUSE, true),
        "next" => (VK_MEDIA_NEXT_TRACK, true),
        "prev" => (VK_MEDIA_PREV_TRACK, true),
        "volup" => (VK_VOLUME_UP, true),
        "voldown" => (VK_VOLUME_DOWN, true),
        "mute" => (VK_VOLUME_MUTE, true),
        other => {
            let mut chars = other.chars();
            let c = chars.next()?;
            if chars.next().is_some() || !c.is_ascii() {
                return None;
            }
            let scan = unsafe { VkKeyScanW(c.to_ascii_lowercase() as u16) };
            if scan == -1 {
                return None;
            }
            (VIRTUAL_KEY((scan & 0xff) as u16), false)
        }
    })
}

/// Presses a key with modifiers and releases everything at once, so no
/// modifier can stay stuck if the connection drops.
fn key(name: &str, mods: &[String], times: u32) {
    let Some((vk, extended)) = virtual_key(name) else {
        return;
    };
    let mods: Vec<VIRTUAL_KEY> = mods
        .iter()
        .filter_map(|m| match m.as_str() {
            "ctrl" => Some(VK_CONTROL),
            "alt" => Some(VK_MENU),
            "shift" => Some(VK_SHIFT),
            "win" => Some(VK_LWIN),
            _ => None,
        })
        .collect();
    let flags = if extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let mut events: Vec<INPUT> = mods
        .iter()
        .map(|&m| keyboard(m, 0, KEYBD_EVENT_FLAGS(0)))
        .collect();
    for _ in 0..times.clamp(1, 500) {
        events.push(keyboard(vk, 0, flags));
        events.push(keyboard(vk, 0, flags | KEYEVENTF_KEYUP));
    }
    events.extend(mods.iter().rev().map(|&m| keyboard(m, 0, KEYEVENTF_KEYUP)));
    send(&events);
}

/// Releases the mouse button if the phone was dragging.
pub fn release() {
    if HELD.swap(false, Ordering::SeqCst) {
        send(&[mouse(0, 0, 0, MOUSEEVENTF_LEFTUP)]);
    }
}

fn apply(message: Message, reply: &Reply, session: u64) {
    match message {
        Message::Move { x, y } => send(&move_to(x, y).into_iter().collect::<Vec<_>>()),
        Message::Tap { x, y } => {
            if let Some(m) = move_to(x, y) {
                send(&[
                    m,
                    mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN),
                    mouse(0, 0, 0, MOUSEEVENTF_LEFTUP),
                ]);
                HELD.store(false, Ordering::SeqCst);
                ask(Query::Focus, reply);
            }
        }
        Message::Right { x, y } => {
            if let Some(m) = move_to(x, y) {
                send(&[
                    m,
                    mouse(0, 0, 0, MOUSEEVENTF_RIGHTDOWN),
                    mouse(0, 0, 0, MOUSEEVENTF_RIGHTUP),
                ]);
            }
        }
        Message::Down { x, y } => {
            if let Some(m) = move_to(x, y) {
                HELD.store(true, Ordering::SeqCst);
                send(&[m, mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN)]);
            }
        }
        Message::Up => release(),
        Message::Scroll { x, y, dx, dy } => {
            let mut events: Vec<INPUT> = move_to(x, y).into_iter().collect();
            wheel(dx, dy, &mut events);
            send(&events);
        }
        Message::Rel { dx, dy } => send(&move_by(dx, dy).into_iter().collect::<Vec<_>>()),
        Message::Click { right } => {
            send(&click(right));
            if !right {
                HELD.store(false, Ordering::SeqCst);
                ask(Query::Focus, reply);
            }
        }
        Message::Press => {
            HELD.store(true, Ordering::SeqCst);
            send(&[mouse(0, 0, 0, MOUSEEVENTF_LEFTDOWN)]);
        }
        Message::Wheel { dx, dy } => {
            let mut events = Vec::new();
            wheel(dx, dy, &mut events);
            send(&events);
        }
        Message::Displays => send_displays(reply),
        Message::Display { id, w, h } => {
            release();
            let ok = match id.as_str() {
                "main" => {
                    display::show(None);
                    true
                }
                "extend" => display::extend(session, w, h),
                _ => {
                    display::show(Some(id.clone()));
                    true
                }
            };
            let _ = reply.send(json!({"t": "display", "id": id, "ok": ok}).to_string());
            send_displays(reply);
        }
        Message::Stats { on } => stats::subscribe(session, reply, on),
        Message::Text { s } => text(&s),
        Message::Key { k, mods, n } => key(&k, &mods, n.unwrap_or(1)),
        Message::Probe { id, x, y } => {
            let point = match (x, y) {
                (Some(x), Some(y)) => pixel(x, y),
                _ => {
                    let mut p = POINT::default();
                    unsafe { GetCursorPos(&mut p) }.ok().map(|()| p)
                }
            };
            if let Some(p) = point {
                ask(Query::Point(id, p), reply);
            }
        }
        Message::Cursor => {
            let mut p = POINT::default();
            if let (Ok(()), Some(m)) = (unsafe { GetCursorPos(&mut p) }, monitor()) {
                let x = ((f64::from(p.x) - m.left) / m.width).clamp(0.0, 1.0);
                let y = ((f64::from(p.y) - m.top) / m.height).clamp(0.0, 1.0);
                let _ = reply.send(json!({"t": "cursor", "x": x, "y": y}).to_string());
            }
        }
    }
}

/// Queues a message from the phone. One thread applies them in order.
pub fn handle(message: &[u8], reply: &Reply, session: u64) {
    static QUEUE: OnceLock<mpsc::Sender<(Message, Reply, u64)>> = OnceLock::new();
    let Ok(message) = serde_json::from_slice::<Message>(message) else {
        return;
    };
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(Message, Reply, u64)>();
        thread::spawn(move || {
            for (message, reply, session) in rx {
                // Still queued when the viewer was disconnected or replaced.
                if session != CURRENT.load(Ordering::SeqCst) {
                    release();
                    continue;
                }
                apply(message, &reply, session);
            }
        });
        tx
    });
    let _ = queue.send((message, reply.clone(), session));
}

// ---- Text field detection (UI Automation) -------------------------------

enum Query {
    Point(u32, POINT),
    Focus,
}

/// UI Automation can be slow, so it runs apart from the input thread.
fn ask(query: Query, reply: &Reply) {
    static QUEUE: OnceLock<mpsc::Sender<(Query, Reply)>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(Query, Reply)>();
        thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let automation: Option<IUIAutomation> =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
            for (query, reply) in rx {
                let Some(automation) = &automation else { continue };
                let answer = match query {
                    Query::Point(id, point) => {
                        let element = unsafe { automation.ElementFromPoint(point) };
                        let text = element.is_ok_and(|e| is_text_field(automation, e));
                        json!({"t": "probe", "id": id, "text": text})
                    }
                    Query::Focus => {
                        // Give the clicked application time to move focus.
                        thread::sleep(Duration::from_millis(150));
                        let element = unsafe { automation.GetFocusedElement() };
                        let text = element.is_ok_and(|e| is_text_field(automation, e));
                        json!({"t": "focus", "text": text})
                    }
                };
                let _ = reply.send(answer.to_string());
            }
        });
        tx
    });
    let _ = queue.send((query, reply.clone()));
}

/// Looks at the element and a few ancestors, because the point often lands on
/// a piece of text inside the editable control.
fn is_text_field(automation: &IUIAutomation, mut element: IUIAutomationElement) -> bool {
    let walker = unsafe { automation.ControlViewWalker() };
    for _ in 0..4 {
        if let Some(editable) = unsafe { editable(&element) } {
            return editable;
        }
        let Ok(parent) = walker
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|w| unsafe { w.GetParentElement(&element) })
        else {
            break;
        };
        element = parent;
    }
    false
}

/// `None` means "cannot tell from this element, ask its parent".
unsafe fn editable(element: &IUIAutomationElement) -> Option<bool> {
    let class = element
        .CurrentClassName()
        .map(|s| s.to_string())
        .unwrap_or_default();
    // Terminals take typing but do not describe themselves as edit controls.
    if class == "TermControl" || class == "ConsoleWindowClass" {
        return Some(true);
    }
    let kind = element.CurrentControlType().ok()?;
    if kind != UIA_EditControlTypeId && kind != UIA_DocumentControlTypeId {
        return None;
    }
    let read_only = element
        .GetCurrentPattern(UIA_ValuePatternId)
        .ok()
        .and_then(|p| p.cast::<IUIAutomationValuePattern>().ok())
        .and_then(|v| v.CurrentIsReadOnly().ok())
        .map(|b| b.as_bool());
    Some(match read_only {
        // Web pages are read-only documents; inputs and editors are not.
        Some(read_only) => !read_only,
        // Word-like editors expose no value: trust keyboard focusability.
        None => element
            .CurrentIsKeyboardFocusable()
            .is_ok_and(|b| b.as_bool()),
    })
}
