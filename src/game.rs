//! Notices when a game comes to the front, so the tablet can show its pad.
//!
//! Windows keeps a list of programs it treats as games (for Game Mode); that
//! list plus the folders game stores install into decides. Only the program's
//! path is read: other processes are never opened for more than their name.

use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;
use windows::{
    core::{w, PWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND},
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::{
            Registry::*,
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
                PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
        UI::WindowsAndMessaging::{
            GetCursorInfo, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
            CURSORINFO, CURSOR_SHOWING,
        },
    },
};

/// Often enough that a hidden cursor (camera control) is noticed at once.
const EVERY: Duration = Duration::from_millis(250);

/// Where stores put games, in lower case.
const FOLDERS: [&str; 12] = [
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\xboxgames\\",
    "\\riot games\\",
    "\\gog games\\",
    "\\gog galaxy\\games\\",
    "\\ubisoft game launcher\\games\\",
    "\\ea games\\",
    "\\origin games\\",
    "\\rockstar games\\",
    "\\nexon\\",
    "\\hoyoplay\\games\\",
];

/// Found in those folders (or on Windows' list) but not games.
const NOT_GAMES: [&str; 39] = [
    "leagueclient", "leagueclientux", "leagueclientuxrender", "unrealeditor", "unrealcefsubprocess",
    "godot", "rpg_rt_editor", "aseprite",
    "steam", "steamwebhelper", "gameoverlayui", "epicgameslauncher", "epicwebhelper", "launcher",
    "easyanticheat", "easyanticheat_setup", "unitycrashhandler64", "crashreportclient",
    "riotclientservices", "riotclientux", "riotclientuxrender", "riot client", "wallpaper32",
    "wallpaper64", "wallpaperengine", "ui32", "blender", "obs64", "vrmonitor", "vrserver",
    "vrdashboard", "chrome", "msedge", "firefox", "whale", "brave", "vlc", "explorer", "t2remote",
];

#[derive(Clone, Default, PartialEq, Debug)]
struct Front {
    /// Program name without path or extension, in lower case.
    id: String,
    title: String,
    game: bool,
    /// Process id: tells two runs of a game apart.
    run: u32,
    /// Runs as administrator: Windows blocks our keys and mouse there.
    elevated: bool,
    /// The mouse pointer is visible.
    cursor: bool,
}

fn stem(path: &str) -> &str {
    let file = path.rsplit('\\').next().unwrap_or(path);
    file.strip_suffix(".exe").unwrap_or(file)
}

/// `path` in lower case; `known` is Windows' own list.
fn is_game(path: &str, known: &HashSet<String>) -> bool {
    let name = stem(path);
    if NOT_GAMES.contains(&name) || name.ends_with("launcher") {
        return false;
    }
    // Unreal Engine itself lives beside the games.
    if path.contains("\\epic games\\ue_") {
        return false;
    }
    known.contains(path) || FOLDERS.iter().any(|f| path.contains(f))
}

fn registry_games() -> HashSet<String> {
    let mut found = HashSet::new();
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("System\\GameConfigStore\\Children"),
            None,
            KEY_READ,
            &mut root,
        )
        .is_err()
        {
            return found;
        }
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut length = name.len() as u32;
            if RegEnumKeyExW(root, index, Some(PWSTR(name.as_mut_ptr())), &mut length, None, None, None, None)
                .is_err()
            {
                break;
            }
            let mut value = [0u16; 1024];
            let mut size = std::mem::size_of_val(&value) as u32;
            let read = RegGetValueW(
                root,
                windows::core::PCWSTR(name.as_ptr()),
                w!("MatchedExeFullPath"),
                RRF_RT_REG_SZ,
                None,
                Some(value.as_mut_ptr().cast()),
                Some(&mut size),
            );
            if read.is_ok() {
                let end = value.iter().position(|&c| c == 0).unwrap_or(value.len());
                found.insert(String::from_utf16_lossy(&value[..end]).to_lowercase());
            }
        }
        let _ = RegCloseKey(root);
    }
    found
}

/// Closes the handle on every way out.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn elevated(process: HANDLE) -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            // An ordinary program of this account always lets us look.
            return true;
        }
        let token = Handle(token);
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok()
            && elevation.TokenIsElevated != 0
    }
}

fn cursor_visible() -> bool {
    let mut info = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // When in doubt, touching the picture points directly.
    unsafe { GetCursorInfo(&mut info) }.is_err() || info.flags.0 & CURSOR_SHOWING.0 != 0
}

/// Reads the program in front. Path and rights are only looked up again when
/// another window comes forward.
struct Watcher {
    window: HWND,
    process: u32,
    asked: Instant,
    front: Front,
    known: HashSet<String>,
    refreshed: Option<Instant>,
    /// We run as administrator ourselves, so nothing is blocked.
    powerful: bool,
}

impl Watcher {
    fn new() -> Watcher {
        Watcher {
            window: HWND::default(),
            process: 0,
            asked: Instant::now(),
            front: Front::default(),
            known: HashSet::new(),
            refreshed: None,
            powerful: elevated(unsafe { GetCurrentProcess() }),
        }
    }

    fn look(&mut self) -> Front {
        let window = unsafe { GetForegroundWindow() };
        let mut process = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        // Between two windows there is briefly none: keep the last answer.
        let other = window != self.window || process != self.process;
        // Windows adds a new game to its list a little after it has started.
        let again = !self.front.game && self.asked.elapsed() > Duration::from_secs(3);
        if process != 0 && (other || again) {
            self.asked = Instant::now();
            if let Some(front) = self.identify(window, process, again) {
                self.window = window;
                self.process = process;
                self.front = front;
            }
        }
        self.front.cursor = cursor_visible();
        self.front.clone()
    }

    fn identify(&mut self, window: HWND, process: u32, again: bool) -> Option<Front> {
        if again || self.refreshed.is_none_or(|at| at.elapsed() > Duration::from_secs(30)) {
            self.refreshed = Some(Instant::now());
            self.known = registry_games();
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
            let handle = Handle(handle);
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            QueryFullProcessImageNameW(
                handle.0,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
            .ok()?;
            let path = String::from_utf16_lossy(&buffer[..length as usize]).to_lowercase();
            let game = is_game(&path, &self.known);
            let mut title = [0u16; 128];
            let length = GetWindowTextW(window, &mut title) as usize;
            let title = String::from_utf16_lossy(&title[..length]).trim().to_string();
            Some(Front {
                id: stem(&path).to_string(),
                title: if title.is_empty() { stem(&path).to_string() } else { title },
                game,
                run: process,
                elevated: !self.powerful && elevated(handle.0),
                cursor: true,
            })
        }
    }
}

struct Subscriber {
    session: u64,
    reply: UnboundedSender<String>,
    told: Option<Front>,
}

static SUBSCRIBERS: Mutex<Vec<Subscriber>> = Mutex::new(Vec::new());

/// Tells this viewer about the program in front, now and whenever it changes.
pub fn subscribe(session: u64, reply: &UnboundedSender<String>) {
    static THREAD: OnceLock<thread::Thread> = OnceLock::new();
    {
        let mut list = SUBSCRIBERS.lock().unwrap();
        // One viewer at a time: whoever was here before is gone.
        list.clear();
        list.push(Subscriber { session, reply: reply.clone(), told: None });
    }
    THREAD
        .get_or_init(|| thread::spawn(run).thread().clone())
        .unpark();
}

pub fn unsubscribe(session: u64) {
    SUBSCRIBERS.lock().unwrap().retain(|s| s.session != session);
}

fn run() {
    let mut watcher = Watcher::new();
    loop {
        if SUBSCRIBERS.lock().unwrap().is_empty() {
            thread::park();
            continue;
        }
        let front = watcher.look();
        SUBSCRIBERS.lock().unwrap().retain_mut(|s| {
            if s.told.as_ref() == Some(&front) {
                return true;
            }
            s.told = Some(front.clone());
            let message = json!({
                "t": "front", "id": front.id, "title": front.title, "game": front.game, "run": front.run,
                "elevated": front.elevated, "cursor": front.cursor,
            });
            s.reply.send(message.to_string()).is_ok()
        });
        thread::sleep(EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_are_told_from_tools() {
        let known: HashSet<String> = ["e:\\gtav\\gta5.exe", "c:\\program files\\google\\chrome\\application\\chrome.exe"]
            .into_iter()
            .map(String::from)
            .collect();
        for (path, game) in [
            ("e:\\gtav\\gta5.exe", true),
            ("d:\\steam\\steamapps\\common\\hades\\x64\\hades.exe", true),
            ("d:\\steam\\steam.exe", false),
            ("d:\\steam\\steamapps\\common\\wallpaper_engine\\wallpaper64.exe", false),
            ("c:\\program files\\google\\chrome\\application\\chrome.exe", false),
            ("c:\\program files\\epic games\\launcher\\portal\\binaries\\win64\\epicgameslauncher.exe", false),
            ("c:\\riot games\\league of legends\\league of legends.exe", true),
            ("c:\\windows\\system32\\notepad.exe", false),
        ] {
            assert_eq!(is_game(path, &known), game, "{path}");
        }
    }
}
