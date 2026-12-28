//! Notification-area icon, its menu, and the app window.

use std::{
    ffi::c_void,
    sync::{
        atomic::{AtomicIsize, AtomicU32, Ordering},
        Arc, OnceLock,
    },
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::*,
            SystemInformation::GetSystemDirectoryW,
            Threading::{WaitForSingleObject, INFINITE},
        },
        UI::{
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

use crate::{display, input, server::App};

const WM_ICON: u32 = WM_APP;
const WM_ACTION: u32 = WM_APP + 1;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

#[derive(Clone, Copy)]
pub enum Action {
    Open = 1,
    Disconnect,
    Restart,
    Autostart,
    Quit,
    /// Install or remove the virtual monitor driver (asks for administrator).
    InstallScreen,
    RemoveScreen,
}

impl Action {
    fn from(n: usize) -> Option<Action> {
        [
            Action::Open,
            Action::Disconnect,
            Action::Restart,
            Action::Autostart,
            Action::Quit,
            Action::InstallScreen,
            Action::RemoveScreen,
        ]
        .into_iter()
        .find(|&a| a as usize == n)
    }
}

struct Tray {
    app: Arc<App>,
    url: String,
    /// Arguments to start again with.
    args: Vec<String>,
}

static TRAY: OnceLock<Tray> = OnceLock::new();
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn error_box(message: &str) {
    let text = wide(message);
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), w!("T2Remote"), MB_ICONERROR | MB_OK);
    }
}

/// The default browser's program, if it can show a page as an app window.
fn app_capable_browser() -> Option<std::path::PathBuf> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            w!("http"),
            w!("open"),
            Some(windows::core::PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )
        .ok()
        .ok()?;
    }
    let end = buffer.iter().position(|&c| c == 0)?;
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..end]));
    let name = path.file_stem()?.to_str()?.to_ascii_lowercase();
    ["chrome", "whale", "msedge", "brave", "vivaldi"]
        .contains(&name.as_str())
        .then_some(path)
}

/// Opens the PC page as its own window, without browser chrome when possible.
pub fn open_window(url: &str) {
    unsafe {
        if let Ok(window) = FindWindowW(w!("Chrome_WidgetWin_1"), w!("T2Remote")) {
            let _ = ShowWindow(window, SW_RESTORE);
            let _ = SetForegroundWindow(window);
            return;
        }
    }
    let opened = app_capable_browser().is_some_and(|browser| {
        std::process::Command::new(browser)
            .arg(format!("--app={url}"))
            .arg("--window-size=560,900")
            .spawn()
            .is_ok()
    });
    if !opened {
        let url = wide(url);
        unsafe {
            ShellExecuteW(None, w!("open"), PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL);
        }
    }
}
pub fn autostart() -> bool {
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            w!("T2Remote"),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
        .is_ok()
    }
}

fn set_autostart(on: bool) {
    unsafe {
        let result = if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let command = wide(&format!("\"{}\" --background", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                w!("T2Remote"),
                REG_SZ.0,
                Some(command.as_ptr() as *const c_void),
                (command.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("T2Remote"))
        };
        if result.is_err() {
            crate::logfile::line(&format!("could not change autostart: {result:?}"));
        }
    }
}

/// The `driver` folder next to the .exe, if the scripts are there.
pub fn driver_folder() -> Option<std::path::PathBuf> {
    let folder = std::env::current_exe().ok()?.parent()?.join("driver");
    folder.join("install-vdd.ps1").is_file().then_some(folder)
}

/// Windows PowerShell by full path: a file planted next to the .exe must never
/// be the thing that gets administrator rights.
fn system_powershell() -> Option<String> {
    let mut buffer = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    (length > 0 && length < buffer.len()).then(|| {
        format!(
            "{}\\WindowsPowerShell\\v1.0\\powershell.exe",
            String::from_utf16_lossy(&buffer[..length])
        )
    })
}

/// Runs one of the driver scripts as administrator and tidies up afterwards.
fn driver(script: &'static str) {
    let Some(folder) = driver_folder() else {
        error_box("driver 폴더가 없어요. 배포 압축 파일의 폴더 구조를 그대로 두고 실행해 주세요.");
        return;
    };
    std::thread::spawn(move || {
        let mut parameters = format!(
            "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{}\"",
            folder.join(script).display()
        );
        if script.starts_with("install") {
            parameters.push_str(&format!(" -Driver \"{}\"", folder.join("files").display()));
        }
        let parameters = wide(&parameters);
        let Some(program) = system_powershell() else { return };
        let program = wide(&program);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(program.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        unsafe {
            // Fails when the administrator prompt is declined: nothing to do.
            if ShellExecuteExW(&mut info).is_err() {
                return;
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = CloseHandle(info.hProcess);
        }
        // A freshly installed virtual monitor is on the desktop right away.
        display::reset();
        crate::logfile::line(&format!("driver script {script} finished"));
    });
}

/// Lets the web server ask the tray thread to act.
pub fn post(action: Action) {
    let window = HWND(WINDOW.load(Ordering::SeqCst) as *mut c_void);
    unsafe {
        let _ = PostMessageW(Some(window), WM_ACTION, WPARAM(action as usize), LPARAM(0));
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_ICON,
        ..Default::default()
    };
    unsafe {
        if let Ok(module) = GetModuleHandleW(None) {
            // Resource 1 is the icon embedded by build.rs.
            if let Ok(icon) = LoadIconW(Some(module.into()), PCWSTR(1 as *const u16)) {
                data.hIcon = icon;
            }
        }
    }
    let tip = wide("T2Remote — 클릭하면 QR·PIN");
    data.szTip[..tip.len()].copy_from_slice(&tip);
    data
}

fn add_icon(window: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &icon_data(window));
    }
}

/// A passing notice instead of a window: nothing to click away.
fn balloon(window: HWND) {
    let mut data = icon_data(window);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_USER;
    let copy = |into: &mut [u16], text: &str| {
        let text = wide(text);
        let n = text.len().min(into.len());
        into[..n].copy_from_slice(&text[..n]);
    };
    copy(&mut data.szInfoTitle, "T2Remote가 켜졌어요");
    copy(&mut data.szInfo, "이 아이콘을 누르면 QR·PIN 창이 열려요.");
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

fn menu(window: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let item = |action: Action, text: PCWSTR, checked: bool| {
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, action as usize, text);
        };
        item(Action::Open, w!("열기 (QR·PIN)"), false);
        item(Action::Disconnect, w!("아이폰 연결 끊기"), false);
        item(Action::Restart, w!("다시 시작"), false);
        item(Action::Autostart, w!("Windows 시작할 때 자동 실행"), autostart());
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        item(Action::Quit, w!("종료"), false);
        let _ = SetMenuDefaultItem(menu, Action::Open as u32, 0);
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        // Required, or the menu stays open when clicking elsewhere.
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        if let Some(action) = Action::from(chosen.0 as usize) {
            perform(window, action);
        }
    }
}

fn perform(window: HWND, action: Action) {
    let Some(tray) = TRAY.get() else { return };
    match action {
        Action::Open => open_window(&tray.url),
        Action::Disconnect => {
            tray.app.generation.send_modify(|g| *g += 1);
            display::reset();
        }
        Action::Autostart => set_autostart(!autostart()),
        Action::Restart => {
            let started = std::env::current_exe().and_then(|exe| {
                std::process::Command::new(exe)
                    .args(&tray.args)
                    .args(["--background", "--restarted"])
                    .spawn()
            });
            match started {
                Ok(_) => quit(window),
                Err(e) => error_box(&format!("다시 시작하지 못했어요: {e}")),
            }
        }
        Action::Quit => quit(window),
        Action::InstallScreen => driver("install-vdd.ps1"),
        Action::RemoveScreen => driver("uninstall-vdd.ps1"),
    }
}

fn quit(window: HWND) {
    input::release();
    display::reset();
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(window));
        PostQuitMessage(0);
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ICON => {
            match lparam.0 as u32 {
                WM_LBUTTONUP => perform(window, Action::Open),
                WM_RBUTTONUP => menu(window),
                _ => {}
            }
            LRESULT(0)
        }
        WM_ACTION => {
            if let Some(action) = Action::from(wparam.0) {
                perform(window, action);
            }
            LRESULT(0)
        }
        // Explorer restarted: the icon has to be added again.
        m if m == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            add_icon(window);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

/// Shows the icon and runs the message loop until the app is told to quit.
pub fn run(
    app: Arc<App>,
    url: String,
    args: Vec<String>,
    announce: bool,
) -> windows::core::Result<()> {
    let _ = TRAY.set(Tray { app, url, args });
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: module.into(),
            lpszClassName: w!("T2RemoteTray"),
            ..Default::default()
        };
        RegisterClassW(&class);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("T2RemoteTray"),
            w!("T2Remote tray"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )?;
        WINDOW.store(window.0 as isize, Ordering::SeqCst);
        add_icon(window);
        if announce {
            balloon(window);
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}
