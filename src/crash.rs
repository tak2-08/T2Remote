//! If Windows stops the program (a fault in native code), say where in the log:
//! there is no console and no other trace. The thread name tells which part of
//! the app it was; the module offset lets a matching build be looked up.

use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::HMODULE,
        System::{
            Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS},
            LibraryLoader::{
                GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            },
        },
    },
};

/// `file+0x1234` for a code address.
fn place(address: usize) -> String {
    unsafe {
        let mut module = HMODULE::default();
        let found = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut module,
        );
        if found.is_err() {
            return format!("{address:#x}");
        }
        let mut name = [0u16; 260];
        let length = GetModuleFileNameW(Some(module), &mut name) as usize;
        let path = String::from_utf16_lossy(&name[..length.min(name.len())]);
        let file = path.rsplit('\\').next().unwrap_or("?");
        format!("{file}+{:#x}", address - module.0 as usize)
    }
}

unsafe extern "system" fn report(info: *const EXCEPTION_POINTERS) -> i32 {
    let record = info
        .as_ref()
        .and_then(|i| i.ExceptionRecord.as_ref())
        .map(|r| (r.ExceptionCode.0 as u32, r.ExceptionAddress as usize));
    let (code, address) = record.unwrap_or((0, 0));
    let thread = std::thread::current();
    crate::logfile::line(&format!(
        "crash: code {code:#010x} at {} on thread {}",
        place(address),
        thread.name().unwrap_or("unnamed")
    ));
    // Let Windows record it too.
    0
}

pub fn install() {
    unsafe {
        SetUnhandledExceptionFilter(Some(report));
    }
}
