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
            Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
            },
            DataExchange::AddClipboardFormatListener,
            LibraryLoader::GetModuleHandleW,
            Registry::*,
            SystemInformation::GetSystemDirectoryW,
            Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE},
        },
        UI::{
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

use crate::{clipboard, display, input, server::App};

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
    /// Install the virtual game controller driver (administrator too).
    InstallPad,
    /// Pick a folder to share with the tablet.
    ShareFolder,
    /// Notices for the PC user.
    Paired,
    Locked,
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
            Action::InstallPad,
            Action::ShareFolder,
            Action::Paired,
            Action::Locked,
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

/// The driver scripts built into this program. Only exactly these bytes are
/// ever run as administrator.
const INSTALL_SCRIPT: &[u8] = include_bytes!("../driver/install-vdd.ps1");
const REMOVE_SCRIPT: &[u8] = include_bytes!("../driver/uninstall-vdd.ps1");
const PAD_SCRIPT: &[u8] = include_bytes!("../driver/install-gamepad.ps1");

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

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// PowerShell that reads the script once, checks it is the one built into this
/// program, and runs that very text: swapping the file cannot change what runs.
fn verified_command(script: &std::path::Path, expected: &[u8]) -> String {
    let hash: String = ring::digest::digest(&ring::digest::SHA256, expected)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    let path = script.to_string_lossy().replace('\'', "''");
    let command = format!(
        "$env:PSModulePath=\"$PSHOME\\Modules\";\
         $bytes=[IO.File]::ReadAllBytes('{path}');\
         $hash=[BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($bytes)).Replace('-','');\
         if($hash -ne '{hash}'){{exit 3}};\
         & ([scriptblock]::Create([Text.Encoding]::UTF8.GetString($bytes)))"
    );
    let utf16: Vec<u8> = command.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!(
        "-NoProfile -WindowStyle Hidden -EncodedCommand {}",
        base64(&utf16)
    )
}

/// Runs one of the driver scripts as administrator and tidies up afterwards.
fn driver(script: &'static str) {
    let Some(folder) = driver_folder() else {
        error_box("driver 폴더가 없어요. 배포 압축 파일의 폴더 구조를 그대로 두고 실행해 주세요.");
        return;
    };
    let expected = match script {
        "install-vdd.ps1" => INSTALL_SCRIPT,
        "install-gamepad.ps1" => PAD_SCRIPT,
        _ => REMOVE_SCRIPT,
    };
    std::thread::spawn(move || {
        let parameters = wide(&verified_command(&folder.join(script), expected));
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
        let mut code = 0u32;
        unsafe {
            // Fails when the administrator prompt is declined: nothing to do.
            if ShellExecuteExW(&mut info).is_err() {
                return;
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
        }
        if script != "install-gamepad.ps1" {
            // A freshly installed virtual monitor is on the desktop right away.
            display::reset();
        }
        crate::logfile::line(&format!("driver script {script} finished ({code})"));
        if code != 0 {
            error_box(if script == "install-gamepad.ps1" {
                "게임 패드 드라이버를 설치하지 못했어요. 로그: C:\\Windows\\Temp\\t2remote-gamepad.log"
            } else {
                "드라이버 작업을 마치지 못했어요. 로그: C:\\VirtualDisplayDriver\\t2remote-install.log"
            });
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_the_standard() {
        for (plain, coded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v")] {
            assert_eq!(super::base64(plain.as_bytes()), coded);
        }
    }

    /// Runs the elevation command, without elevation, on a harmless script.
    #[test]
    fn only_the_expected_script_is_run() {
        let dir = std::env::temp_dir().join(format!("t2script it's-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("s.ps1");
        let original: &[u8] = b"$x = 1\nexit 7\n";
        let run = |content: &[u8]| {
            std::fs::write(&script, content).unwrap();
            let parameters = super::verified_command(&script, original);
            std::process::Command::new(super::system_powershell().unwrap())
                .args(parameters.split(' '))
                .status()
                .unwrap()
                .code()
        };
        assert_eq!(run(original), Some(7));
        assert_eq!(run(b"exit 99\n"), Some(3), "a changed script must not run");
        std::fs::remove_dir_all(dir).ok();
    }
}
/// The user's Downloads folder, the first thing shared.
pub fn downloads() -> Option<std::path::PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
        let path = raw.to_string().ok().map(std::path::PathBuf::from);
        CoTaskMemFree(Some(raw.0 as *const _));
        path
    }
}

/// Windows' own folder chooser, on its own thread so the tray stays responsive.
fn pick_folder(app: Arc<App>) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let chosen = (|| -> windows::core::Result<std::path::PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            dialog.SetTitle(w!("태블릿과 공유할 폴더"))?;
            let owner = FindWindowW(w!("Chrome_WidgetWin_1"), w!("T2Remote")).ok();
            dialog.Show(owner)?;
            let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = std::path::PathBuf::from(raw.to_string().unwrap_or_default());
            CoTaskMemFree(Some(raw.0 as *const _));
            Ok(path)
        })();
        // Cancelling the dialog is an error too: nothing to do then.
        if let Ok(folder) = chosen {
            if folder.is_dir() {
                app.files.add_folder(folder);
            }
        }
        CoUninitialize();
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
fn notice(window: HWND, title: &str, text: &str) {
    let mut data = icon_data(window);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_USER;
    let copy = |into: &mut [u16], text: &str| {
        let text = wide(text);
        let n = text.len().min(into.len());
        into[..n].copy_from_slice(&text[..n]);
    };
    copy(&mut data.szInfoTitle, title);
    copy(&mut data.szInfo, text);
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
        item(Action::Disconnect, w!("태블릿 연결 끊기"), false);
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
        Action::Disconnect => tray.app.disconnect(),
        Action::Paired => notice(
            window,
            "새 기기가 연결됐어요",
            "PIN으로 페어링했어요. 모르는 기기라면 devices.txt를 지우고 다시 시작하세요.",
        ),
        Action::Locked => notice(
            window,
            "PIN이 여러 번 틀렸어요",
            "같은 네트워크의 누군가 PIN을 맞히는 중일 수 있어요. 잠금이 점점 길어집니다.",
        ),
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
        Action::InstallPad => driver("install-gamepad.ps1"),
        Action::ShareFolder => pick_folder(tray.app.clone()),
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
        WM_CLIPBOARDUPDATE => {
            clipboard::changed(window);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == clipboard::TIMER => {
            clipboard::forward(window);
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
        if let Err(e) = AddClipboardFormatListener(window) {
            crate::logfile::line(&format!("clipboard sharing unavailable: {e}"));
        }
        if announce {
            notice(
                window,
                "T2Remote가 켜졌어요",
                "이 아이콘을 누르면 QR·PIN 창이 열려요.",
            );
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}
