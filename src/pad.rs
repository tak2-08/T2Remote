//! The on-screen game pad: an Xbox controller, or held keys and a real relative
//! mouse for games that only take those.
//!
//! The tablet sends whole snapshots ("these are down right now") on a channel
//! that may lose or reorder them. A lost packet is repaired by the next one,
//! and nothing waits for a retransmission.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

use crate::{input, logfile};

type Reply = UnboundedSender<String>;

/// While anything is held the tablet repeats itself every 16 ms. Silence for
/// this long means the link is gone: let go of everything.
const SILENCE: Duration = Duration::from_millis(400);
/// The controller stays plugged in this long after the tablet leaves, because
/// games pause or forget a controller that disappears.
const LINGER: Duration = Duration::from_secs(30);
/// Most keys one snapshot may hold.
const MAX_KEYS: usize = 16;

#[derive(Debug, PartialEq, Clone)]
enum Snapshot {
    Pad(XGamepad),
    Keys {
        /// Running totals, so a lost packet loses no motion.
        look: (i32, i32),
        wheel: i32,
        /// Bit 0 left, 1 right, 2 middle.
        mouse: u8,
        /// Scan codes; bit 7 marks an "extended" key.
        keys: BTreeSet<u8>,
    },
}

/// Little endian: kind, sequence number (u16), then the state.
fn parse(data: &[u8]) -> Option<(u16, Snapshot)> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(data.get(i..i + 2)?.try_into().ok()?));
    let i16_at = |i: usize| u16_at(i).map(|v| v as i16);
    let i32_at = |i: usize| Some(i32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
    let sequence = u16_at(1)?;
    let snapshot = match data[0] {
        1 if data.len() == 15 => Snapshot::Pad(XGamepad {
            buttons: XButtons(u16_at(3)?),
            left_trigger: data[5],
            right_trigger: data[6],
            thumb_lx: i16_at(7)?,
            thumb_ly: i16_at(9)?,
            thumb_rx: i16_at(11)?,
            thumb_ry: i16_at(13)?,
        }),
        2 if data.len() >= 16 && data.len() <= 16 + MAX_KEYS => Snapshot::Keys {
            look: (i32_at(3)?, i32_at(7)?),
            wheel: i32_at(11)?,
            mouse: data[15] & 7,
            keys: data[16..].iter().copied().filter(|&k| allowed(k)).collect(),
        },
        _ => return None,
    };
    Some((sequence, snapshot))
}

/// Everything on a normal keyboard except the Windows keys, which would throw
/// the player out of the game.
fn allowed(key: u8) -> bool {
    !matches!(key, 0 | 0x80 | 0xdb | 0xdc | 0xdd)
}

/// `a` was sent after `b`, allowing for the number wrapping around.
fn newer(a: u16, b: u16) -> bool {
    (a.wrapping_sub(b) as i16) > 0
}

enum Command {
    Snapshot(u64, u16, Snapshot),
    /// A viewer wants the controller plugged in.
    Plug(u64, Reply),
    /// The controller is ready, or why it is not.
    Plugged(Result<Xbox360Wired<Client>, vigem_client::Error>, Reply),
    /// Let go of everything now (channel closed, session replaced).
    Release,
    /// The session is over; unplug after a while unless somebody returns.
    Ended(u64),
    Quit(mpsc::Sender<()>),
}

fn queue() -> &'static mpsc::Sender<Command> {
    static QUEUE: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("pad".into())
            .spawn(move || {
                crate::perf::thread(windows::core::w!("Games"));
                run(rx);
            })
            .expect("spawn pad thread");
        tx
    })
}

/// A snapshot from the tablet.
pub fn handle(data: &[u8], session: u64) {
    if let Some((sequence, snapshot)) = parse(data) {
        let _ = queue().send(Command::Snapshot(session, sequence, snapshot));
    }
}

pub fn plug(session: u64, reply: &Reply) {
    let _ = queue().send(Command::Plug(session, reply.clone()));
}

pub fn release() {
    let _ = queue().send(Command::Release);
}

pub fn session_ended(session: u64) {
    let _ = queue().send(Command::Ended(session));
}

/// Unplugs before the process exits, so nothing stays pressed.
pub fn quit() {
    let (tx, rx) = mpsc::channel();
    let _ = queue().send(Command::Quit(tx));
    let _ = rx.recv_timeout(Duration::from_secs(2));
}

/// Whether the ViGEmBus driver answers. The PC page asks every second.
pub fn driver_installed() -> bool {
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if let Some((at, found)) = *cache {
        if at.elapsed() < Duration::from_secs(3) {
            return found;
        }
    }
    let found = Client::connect().is_ok();
    *cache = Some((Instant::now(), found));
    found
}

// ---- The controller ------------------------------------------------------

/// Where rumble goes; the controller outlives a single viewer.
static LISTENER: Mutex<Option<Reply>> = Mutex::new(None);

fn connect() -> Result<Xbox360Wired<Client>, vigem_client::Error> {
    let mut target = Xbox360Wired::new(Client::connect()?, TargetId::XBOX360_WIRED);
    target.plugin()?;
    target.wait_ready()?;
    if let Ok(requests) = target.request_notification() {
        let mut last = (0, 0);
        // Ends by itself when the controller is unplugged.
        requests.spawn_thread(move |_, n| {
            let motors = (n.large_motor, n.small_motor);
            if motors != last {
                last = motors;
                if let Some(reply) = &*LISTENER.lock().unwrap() {
                    let _ = reply
                        .send(json!({"t": "rumble", "big": motors.0, "small": motors.1}).to_string());
                }
            }
        });
    }
    Ok(target)
}

// ---- Keys and mouse ------------------------------------------------------

/// What is held on the PC right now because of the tablet.
#[derive(Default)]
struct Held {
    keys: BTreeSet<u8>,
    mouse: u8,
    /// Totals already applied; `None` until the first snapshot sets the start.
    seen: Option<((i32, i32), i32)>,
    /// Let go recently. Windows silently drops our input while an administrator
    /// window or the lock screen is in front, so these are looked at again.
    released: BTreeMap<Release, Instant>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Release {
    Key(u8),
    Button(u8),
}

/// How long a released key is watched for having stayed down.
const WATCH: Duration = Duration::from_secs(60);

const BUTTONS: [(u8, MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS); 3] = [
    (1, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    (2, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    (4, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
];

/// Games read scan codes (DirectInput, raw input), not virtual keys.
fn scan(key: u8, down: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if key & 0x80 != 0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    input::keyboard(VIRTUAL_KEY(0), u16::from(key & 0x7f), flags)
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

fn key_is_down(key: u8) -> bool {
    let prefix = if key & 0x80 != 0 { 0xe000 } else { 0 };
    let vk = unsafe { MapVirtualKeyW(prefix | u32::from(key & 0x7f), MAPVK_VSC_TO_VK_EX) };
    vk != 0 && is_down(VIRTUAL_KEY(vk as u16))
}

impl Held {
    /// The events that turn what is held into what should be held.
    fn update(&mut self, look: (i32, i32), wheel: i32, mouse: u8, keys: BTreeSet<u8>) -> Vec<INPUT> {
        let mut events = Vec::new();
        if let Some(((x, y), w)) = self.seen {
            // A flick is a few hundred pixels; more than this is nonsense.
            let limit = |v: i32| v.clamp(-4000, 4000);
            let (dx, dy) = (limit(look.0.wrapping_sub(x)), limit(look.1.wrapping_sub(y)));
            if dx != 0 || dy != 0 {
                events.push(input::mouse(dx, dy, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE));
            }
            let turn = limit(wheel.wrapping_sub(w));
            if turn != 0 {
                events.push(input::mouse(0, 0, turn, MOUSEEVENTF_WHEEL));
            }
        }
        self.seen = Some((look, wheel));
        let now = Instant::now();
        self.released.extend(self.keys.difference(&keys).map(|&k| (Release::Key(k), now)));
        for (bit, _, _) in BUTTONS {
            if self.mouse & !mouse & bit != 0 {
                self.released.insert(Release::Button(bit), now);
            }
        }
        events.extend(self.keys.difference(&keys).map(|&k| scan(k, false)));
        events.extend(keys.difference(&self.keys).map(|&k| scan(k, true)));
        self.keys = keys;
        for (bit, down, up) in BUTTONS {
            if (mouse ^ self.mouse) & bit != 0 {
                events.push(input::mouse(0, 0, 0, if mouse & bit != 0 { down } else { up }));
            }
        }
        self.mouse = mouse;
        events
    }

    fn release(&mut self) -> Vec<INPUT> {
        match self.seen {
            Some((look, wheel)) => self.update(look, wheel, 0, BTreeSet::new()),
            None => Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.mouse == 0
    }

    /// Releases again what Windows still thinks is down although we let go.
    fn recheck(&mut self) -> Vec<INPUT> {
        self.released.retain(|_, at| at.elapsed() < WATCH);
        let mut events = Vec::new();
        for release in self.released.keys() {
            match *release {
                Release::Key(key) if !self.keys.contains(&key) && key_is_down(key) => {
                    events.push(scan(key, false));
                }
                Release::Button(bit) if self.mouse & bit == 0 => {
                    let (_, _, up) = BUTTONS[bit.trailing_zeros() as usize];
                    let vk = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON][bit.trailing_zeros() as usize];
                    if is_down(vk) {
                        events.push(input::mouse(0, 0, 0, up));
                    }
                }
                _ => {}
            }
        }
        events
    }
}

// ---- The thread ----------------------------------------------------------

/// True while a driver error has been reported, so it is reported once.
static BROKEN: AtomicBool = AtomicBool::new(false);

struct State {
    pad: Option<Xbox360Wired<Client>>,
    shown: XGamepad,
    held: Held,
    session: u64,
    /// Newest sequence number per kind of snapshot.
    sequence: [Option<u16>; 2],
    heard: [Instant; 2],
    /// A helper thread is plugging the controller in.
    connecting: bool,
    /// When released keys were last looked at.
    checked: Instant,
    /// When to unplug the controller.
    leave: Option<Instant>,
}

impl State {
    /// A new viewer counts from zero again.
    fn meet(&mut self, session: u64) {
        if self.session != session {
            self.let_go();
            self.session = session;
            self.sequence = [None, None];
            self.held.seen = None;
        }
    }

    fn show(&mut self, state: XGamepad) {
        if state == self.shown {
            return;
        }
        self.shown = state;
        if let Some(pad) = &mut self.pad {
            if let Err(e) = pad.update(&state) {
                if !BROKEN.swap(true, Ordering::SeqCst) {
                    logfile::line(&format!("game pad update failed: {e}"));
                }
                // Driver removed or restarted: plug in again when next asked.
                self.pad = None;
                // The tablet goes on with keys instead.
                if let Some(reply) = &*LISTENER.lock().unwrap() {
                    let _ = reply.send(json!({"t": "pad", "ok": false, "why": e.to_string()}).to_string());
                }
            }
        }
    }

    fn let_go(&mut self) {
        self.show(XGamepad::default());
        input::send(&self.held.release());
    }

    fn idle(&self) -> bool {
        self.shown == XGamepad::default() && self.held.is_empty()
    }

    fn plug(&mut self, session: u64, reply: Reply) {
        self.meet(session);
        self.leave = None;
        *LISTENER.lock().unwrap() = Some(reply.clone());
        if self.pad.is_some() {
            let _ = reply.send(json!({"t": "pad", "ok": true, "why": ""}).to_string());
        } else if !self.connecting {
            self.connecting = true;
            // The driver can take its time; keys must not wait for it.
            thread::spawn(move || {
                let _ = queue().send(Command::Plugged(connect(), reply));
            });
        }
    }

    fn plugged(&mut self, result: Result<Xbox360Wired<Client>, vigem_client::Error>, reply: Reply) {
        self.connecting = false;
        let why = match result {
            Ok(pad) => {
                logfile::line("game pad plugged in");
                BROKEN.store(false, Ordering::SeqCst);
                self.shown = XGamepad::default();
                self.pad = Some(pad);
                String::new()
            }
            Err(vigem_client::Error::BusNotFound) => "driver".into(),
            Err(e) => {
                logfile::line(&format!("game pad unavailable: {e}"));
                e.to_string()
            }
        };
        let message = json!({"t": "pad", "ok": self.pad.is_some(), "why": why}).to_string();
        // Another viewer may have arrived meanwhile: tell whoever is here now.
        let listener = LISTENER.lock().unwrap().clone().unwrap_or(reply);
        let _ = listener.send(message);
        if self.session != input::session() {
            self.leave = Some(Instant::now() + LINGER);
        }
    }
}

fn run(commands: mpsc::Receiver<Command>) {
    let mut state = State {
        pad: None,
        shown: XGamepad::default(),
        held: Held::default(),
        session: 0,
        sequence: [None, None],
        heard: [Instant::now(); 2],
        connecting: false,
        checked: Instant::now(),
        leave: None,
    };
    loop {
        // Only wait with a deadline while something could need one.
        let command = if state.idle() && state.leave.is_none() && state.held.released.is_empty() {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            commands.recv_timeout(Duration::from_millis(50))
        };
        match command {
            Ok(Command::Snapshot(session, sequence, snapshot)) => {
                // Still in flight when the viewer was disconnected or replaced.
                if session != input::session() {
                    continue;
                }
                state.meet(session);
                let kind = usize::from(matches!(snapshot, Snapshot::Keys { .. }));
                if state.sequence[kind].is_some_and(|last| !newer(sequence, last)) {
                    continue;
                }
                state.sequence[kind] = Some(sequence);
                state.heard[kind] = Instant::now();
                match snapshot {
                    Snapshot::Pad(pad) => state.show(pad),
                    Snapshot::Keys { look, wheel, mouse, keys } => {
                        input::send(&state.held.update(look, wheel, mouse, keys));
                    }
                }
            }
            Ok(Command::Plug(session, reply)) => {
                if session == input::session() {
                    state.plug(session, reply);
                }
            }
            Ok(Command::Plugged(result, reply)) => state.plugged(result, reply),
            Ok(Command::Release) => state.let_go(),
            Ok(Command::Ended(session)) => {
                if state.session == session {
                    state.let_go();
                    if state.pad.is_some() {
                        state.leave = Some(Instant::now() + LINGER);
                    }
                }
            }
            Ok(Command::Quit(done)) => {
                state.let_go();
                state.pad = None;
                let _ = done.send(());
                // Snapshots still arriving must not press anything again.
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if state.heard[0].elapsed() > SILENCE {
            state.show(XGamepad::default());
        }
        if !state.held.is_empty() && state.heard[1].elapsed() > SILENCE {
            input::send(&state.held.release());
        }
        if !state.held.released.is_empty() && state.checked.elapsed() > Duration::from_millis(500) {
            state.checked = Instant::now();
            input::send(&state.held.recheck());
        }
        if state.leave.is_some_and(|at| Instant::now() >= at) {
            state.leave = None;
            state.pad = None;
            *LISTENER.lock().unwrap() = None;
            logfile::line("game pad unplugged");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[u8]) -> BTreeSet<u8> {
        list.iter().copied().collect()
    }

    fn scans(events: &[INPUT]) -> Vec<(u16, bool)> {
        events
            .iter()
            .filter(|e| e.r#type == INPUT_KEYBOARD)
            .map(|e| unsafe { (e.Anonymous.ki.wScan, !e.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP)) })
            .collect()
    }

    #[test]
    fn a_pad_snapshot_is_read_as_the_tablet_writes_it() {
        let data = [1, 5, 0, 0x01, 0x10, 255, 7, 0xff, 0x7f, 0, 0x80, 1, 0, 0, 0];
        let (sequence, Snapshot::Pad(pad)) = parse(&data).unwrap() else { panic!() };
        assert_eq!(sequence, 5);
        assert_eq!(pad.buttons.raw, XButtons::A | XButtons::UP);
        assert_eq!((pad.left_trigger, pad.right_trigger), (255, 7));
        assert_eq!((pad.thumb_lx, pad.thumb_ly, pad.thumb_rx), (32767, -32768, 1));
    }

    #[test]
    fn malformed_packets_are_dropped() {
        for data in [&[][..], &[1], &[1, 0, 0], &[1; 14], &[2; 15], &[2; 40], &[3; 15], &[0; 15]] {
            assert!(parse(data).is_none(), "{data:?}");
        }
    }

    #[test]
    fn windows_keys_are_never_pressed() {
        let mut data = vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        data.extend([0x11, 0xdb, 0xdc]);
        let (_, Snapshot::Keys { keys: held, .. }) = parse(&data).unwrap() else { panic!() };
        assert_eq!(held, keys(&[0x11]));
    }

    #[test]
    fn sequence_numbers_wrap() {
        assert!(newer(1, 0));
        assert!(newer(0, u16::MAX));
        assert!(!newer(5, 5));
        assert!(!newer(u16::MAX, 3));
    }

    #[test]
    fn repeating_a_snapshot_changes_nothing() {
        let mut held = Held::default();
        assert_eq!(scans(&held.update((0, 0), 0, 0, keys(&[0x11]))), [(0x11, true)]);
        assert!(held.update((0, 0), 0, 0, keys(&[0x11])).is_empty());
        // W is swapped for the extended right arrow: one up, one down.
        assert_eq!(scans(&held.update((0, 0), 0, 0, keys(&[0xcd]))), [(0x11, false), (0x4d, true)]);
        assert_eq!(scans(&held.release()), [(0x4d, false)]);
        assert!(held.is_empty() && held.release().is_empty());
    }

    #[test]
    fn motion_survives_a_lost_packet() {
        let mut held = Held::default();
        // The first snapshot only sets the starting point.
        assert!(held.update((100, 100), 0, 0, keys(&[])).is_empty());
        // (110, 100) was lost; the next total still carries it.
        let events = held.update((125, 90), 0, 1, keys(&[]));
        let moved = unsafe { events[0].Anonymous.mi };
        assert_eq!((moved.dx, moved.dy), (25, -10));
        assert_eq!(unsafe { events[1].Anonymous.mi.dwFlags }, MOUSEEVENTF_LEFTDOWN);
    }
}
