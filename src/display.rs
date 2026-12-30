//! Which monitor is streamed, and the virtual monitor used as a second screen.
//!
//! The virtual monitor comes from the separately installed Virtual Display
//! Driver. It is only part of the desktop while a tablet is using it: attaching
//! and detaching needs no administrator rights.

use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};

use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{POINT, POINTL},
        Graphics::Gdi::*,
    },
};

/// How long the virtual monitor survives a dropped connection, so switching
/// apps on the tablet does not shuffle every window on the PC.
const GRACE: Duration = Duration::from_secs(20);

#[derive(Clone, Debug)]
pub struct Monitor {
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub name: String,
    pub primary: bool,
    pub virtual_screen: bool,
    /// Part of the desktop right now.
    pub attached: bool,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

struct State {
    /// Device name being streamed; `None` means the primary monitor.
    target: Option<String>,
    /// Session that attached the virtual monitor.
    owner: Option<u64>,
}

static STATE: Mutex<State> = Mutex::new(State {
    target: None,
    owner: None,
});
/// Bumped whenever the streamed monitor or its mode changes.
static VERSION: AtomicU64 = AtomicU64::new(0);

pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

fn text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// All monitors that are on the desktop, plus the virtual one even when detached.
pub fn monitors() -> Vec<Monitor> {
    let mut found = Vec::new();
    for index in 0.. {
        let mut adapter = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut adapter, 0) }.as_bool() {
            break;
        }
        let virtual_screen = text(&adapter.DeviceID).to_ascii_lowercase().contains("mttvdd")
            || text(&adapter.DeviceString).contains("Virtual Display Driver");
        let attached = adapter.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 != 0;
        if !attached && !virtual_screen {
            continue;
        }
        let name = text(&adapter.DeviceName);
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let device = wide(&name);
        let have_mode = attached
            && unsafe {
                EnumDisplaySettingsW(PCWSTR(device.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode)
            }
            .as_bool();
        let position = if have_mode {
            unsafe { mode.Anonymous1.Anonymous2.dmPosition }
        } else {
            POINTL::default()
        };
        found.push(Monitor {
            name,
            primary: adapter.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0 != 0,
            virtual_screen,
            attached,
            left: position.x,
            top: position.y,
            width: mode.dmPelsWidth as i32,
            height: mode.dmPelsHeight as i32,
        });
    }
    found
}

/// The monitor being streamed. Falls back to the primary one.
pub fn target() -> Option<Monitor> {
    let wanted = STATE.lock().unwrap().target.clone();
    let list = monitors();
    list.iter()
        .find(|m| m.attached && Some(&m.name) == wanted.as_ref())
        .or_else(|| list.iter().find(|m| m.primary))
        .cloned()
}

pub fn handle_of(monitor: &Monitor) -> HMONITOR {
    let point = POINT {
        x: monitor.left + monitor.width / 2,
        y: monitor.top + monitor.height / 2,
    };
    unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTOPRIMARY) }
}

/// The mode of `device` whose shape, then size, is closest to what was asked.
fn best_mode(device: &[u16], width: u32, height: u32) -> Option<DEVMODEW> {
    let wanted_aspect = f64::from(width) / f64::from(height.max(1));
    let wanted_area = f64::from(width) * f64::from(height);
    let mut best: Option<(f64, DEVMODEW)> = None;
    for index in 0.. {
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe {
            EnumDisplaySettingsW(
                PCWSTR(device.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(index),
                &mut mode,
            )
        }
        .as_bool()
        {
            break;
        }
        let (w, h) = (f64::from(mode.dmPelsWidth), f64::from(mode.dmPelsHeight));
        if mode.dmBitsPerPel != 32 || w < 800.0 || h < 600.0 {
            continue;
        }
        let shape = (w / h / wanted_aspect).ln().abs();
        let size = (w * h / wanted_area).ln().abs();
        let score = shape * 4.0 + size;
        // Prefer 60 Hz among equal sizes: that is what is streamed.
        let score = score + if mode.dmDisplayFrequency == 60 { 0.0 } else { 0.01 };
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, mode));
        }
    }
    best.map(|(_, mode)| mode)
}

fn change(device: &[u16], mode: &DEVMODEW) -> bool {
    unsafe {
        let staged = ChangeDisplaySettingsExW(
            PCWSTR(device.as_ptr()),
            Some(mode),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        );
        let applied = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
        staged == DISP_CHANGE_SUCCESSFUL && applied == DISP_CHANGE_SUCCESSFUL
    }
}

/// Puts the virtual monitor to the right of the primary one.
fn attach(width: u32, height: u32) -> Option<Monitor> {
    let list = monitors();
    let screen = list.iter().find(|m| m.virtual_screen)?;
    let right = list
        .iter()
        .filter(|m| m.attached && !m.virtual_screen)
        .map(|m| m.left + m.width)
        .max()
        .unwrap_or(0);
    let device = wide(&screen.name);
    let mut mode = best_mode(&device, width, height)?;
    mode.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
    mode.Anonymous1.Anonymous2.dmPosition = POINTL { x: right, y: 0 };
    if !change(&device, &mode) {
        crate::logfile::line("could not attach the virtual monitor");
        return None;
    }
    // Windows needs a moment before the new monitor can be captured.
    for _ in 0..40 {
        thread::sleep(Duration::from_millis(100));
        if let Some(m) = monitors()
            .into_iter()
            .find(|m| m.virtual_screen && m.attached && m.width > 0)
        {
            return Some(m);
        }
    }
    None
}

/// Removes the virtual monitor from the desktop.
fn detach() {
    let list = monitors();
    // With the real monitor off or unplugged this is the only screen: keep it.
    if !list.iter().any(|m| m.attached && !m.virtual_screen) {
        return;
    }
    for screen in list.iter().filter(|m| m.virtual_screen && m.attached) {
        let device = wide(&screen.name);
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // A zero-sized mode detaches a monitor.
        mode.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT;
        if !change(&device, &mode) {
            crate::logfile::line("could not detach the virtual monitor");
        }
    }
}

/// Streams the virtual monitor, attaching it at roughly the tablet's size.
pub fn extend(session: u64, width: u32, height: u32) -> bool {
    let mut state = STATE.lock().unwrap();
    let Some(monitor) = attach(width.clamp(800, 3840), height.clamp(600, 3840)) else {
        return false;
    };
    crate::logfile::line(&format!(
        "second monitor {}x{} (asked {width}x{height})",
        monitor.width, monitor.height
    ));
    state.target = Some(monitor.name);
    state.owner = Some(session);
    VERSION.fetch_add(1, Ordering::SeqCst);
    true
}

/// Streams an existing monitor, dropping the virtual one if it was in use.
pub fn show(name: Option<String>) {
    let mut state = STATE.lock().unwrap();
    let virtual_in_use = state.owner.take().is_some();
    let target = name.filter(|n| monitors().iter().any(|m| m.attached && !m.virtual_screen && &m.name == n));
    // Choosing what is already shown must not restart the picture.
    if virtual_in_use || state.target != target {
        VERSION.fetch_add(1, Ordering::SeqCst);
    }
    state.target = target;
    if virtual_in_use {
        detach();
    }
}

/// Called when a session ends; a tablet that comes back soon keeps the monitor.
pub fn session_ended(session: u64) {
    if STATE.lock().unwrap().owner != Some(session) {
        return;
    }
    thread::spawn(move || {
        thread::sleep(GRACE);
        let mut state = STATE.lock().unwrap();
        // Unchanged owner: nobody asked for the monitor again.
        if state.owner == Some(session) {
            state.owner = None;
            state.target = None;
            VERSION.fetch_add(1, Ordering::SeqCst);
            detach();
        }
    });
}

/// A new viewer starts on the primary monitor without touching the virtual one:
/// it is either reclaimed by the same tablet or removed after the grace period.
pub fn session_started() {
    if STATE.lock().unwrap().target.take().is_some() {
        VERSION.fetch_add(1, Ordering::SeqCst);
    }
}

/// Whether a viewer asked for the virtual monitor. It can also be the primary
/// monitor on its own (real monitor off), which is not "second monitor" use.
pub fn is_extended() -> bool {
    let state = STATE.lock().unwrap();
    state.owner.is_some() && state.target.is_some()
}

/// Runs for the life of the app: a virtual monitor nobody is using must not
/// stay beside a real one (for example after the real one was switched on again).
pub fn tidy_forever() {
    thread::spawn(|| loop {
        thread::sleep(Duration::from_secs(10));
        let state = STATE.lock().unwrap();
        if state.owner.is_none() {
            detach();
        }
        drop(state);
    });
}

/// Start-up and exit: never leave an invisible monitor on the desktop.
pub fn reset() {
    let mut state = STATE.lock().unwrap();
    state.owner = None;
    state.target = None;
    VERSION.fetch_add(1, Ordering::SeqCst);
    detach();
}
