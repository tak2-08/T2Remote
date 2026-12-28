//! CPU, GPU and memory readings for the status widget, sampled only while a
//! viewer has the widget open.
//!
//! GPU values come from NVIDIA's NVML (part of the driver). There is no CPU
//! temperature: Windows only offers it through a kernel driver.

use std::{
    ffi::c_void,
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;
use windows::{
    core::{s, w, PCSTR},
    Win32::{
        Foundation::{FILETIME, HMODULE},
        System::{
            LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            Performance::*,
            Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD},
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::GetSystemTimes,
        },
    },
};

struct Subscriber {
    session: u64,
    reply: UnboundedSender<String>,
}

static SUBSCRIBERS: Mutex<Vec<Subscriber>> = Mutex::new(Vec::new());

/// Starts or stops the once-a-second readings for one session.
pub fn subscribe(session: u64, reply: &UnboundedSender<String>, on: bool) {
    static THREAD: OnceLock<thread::Thread> = OnceLock::new();
    {
        let mut list = SUBSCRIBERS.lock().unwrap();
        list.retain(|s| s.session != session);
        if on {
            list.push(Subscriber {
                session,
                reply: reply.clone(),
            });
        }
    }
    THREAD
        .get_or_init(|| thread::spawn(run).thread().clone())
        .unpark();
}

fn run() {
    let mut sampler = Sampler::new();
    loop {
        if SUBSCRIBERS.lock().unwrap().is_empty() {
            thread::park();
            sampler.rebase();
            continue;
        }
        thread::sleep(Duration::from_secs(1));
        let message = sampler.sample().to_string();
        // A failed send means that viewer is gone.
        SUBSCRIBERS
            .lock()
            .unwrap()
            .retain(|s| s.reply.send(message.clone()).is_ok());
    }
}

struct Sampler {
    idle: u64,
    total: u64,
    base_mhz: Option<u32>,
    performance: Option<Counter>,
    gpu: Option<Nvml>,
}

fn filetime(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// (idle, total) processor time since boot.
fn times() -> (u64, u64) {
    let (mut idle, mut kernel, mut user) = Default::default();
    if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
        return (0, 0);
    }
    // Kernel time includes idle time.
    (filetime(idle), filetime(kernel) + filetime(user))
}

fn base_mhz() -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
            w!("~MHz"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    Some(value)
}

/// "% Processor Performance": current clock relative to the base clock.
struct Counter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl Counter {
    fn new() -> Option<Counter> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let mut counter = PDH_HCOUNTER::default();
            if PdhAddEnglishCounterW(
                query,
                w!("\\Processor Information(_Total)\\% Processor Performance"),
                0,
                &mut counter,
            ) != 0
            {
                PdhCloseQuery(query);
                return None;
            }
            PdhCollectQueryData(query);
            Some(Counter { query, counter })
        }
    }

    fn read(&self) -> Option<f64> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut value = PDH_FMT_COUNTERVALUE::default();
            if PdhGetFormattedCounterValue(self.counter, PDH_FMT_DOUBLE, None, &mut value) != 0 {
                return None;
            }
            Some(value.Anonymous.doubleValue)
        }
    }
}

impl Sampler {
    fn new() -> Sampler {
        let (idle, total) = times();
        Sampler {
            idle,
            total,
            base_mhz: base_mhz(),
            performance: Counter::new(),
            gpu: Nvml::load(),
        }
    }

    /// Restarts the usage interval after a pause.
    fn rebase(&mut self) {
        (self.idle, self.total) = times();
    }

    fn sample(&mut self) -> Value {
        let (idle, total) = times();
        let (d_idle, d_total) = (
            idle.saturating_sub(self.idle),
            total.saturating_sub(self.total),
        );
        (self.idle, self.total) = (idle, total);
        let usage = (d_total > 0).then(|| 100.0 * (1.0 - d_idle as f64 / d_total as f64));
        let mhz = self
            .performance
            .as_ref()
            .and_then(Counter::read)
            .zip(self.base_mhz)
            .map(|(percent, base)| (percent / 100.0 * f64::from(base)).round());

        let mut memory = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ram = unsafe { GlobalMemoryStatusEx(&mut memory) }.is_ok().then(|| {
            json!({
                "used": memory.ullTotalPhys - memory.ullAvailPhys,
                "total": memory.ullTotalPhys,
            })
        });
        json!({
            "t": "stats",
            "cpu": {
                "usage": usage.map(f64::round),
                "mhz": mhz,
            },
            "gpu": self.gpu.as_ref().map(Nvml::sample),
            "ram": ram,
        })
    }
}

// ---- NVIDIA -------------------------------------------------------------

type Device = *mut c_void;
type NvmlInit = unsafe extern "C" fn() -> i32;
type NvmlHandle = unsafe extern "C" fn(u32, *mut Device) -> i32;
type NvmlName = unsafe extern "C" fn(Device, *mut u8, u32) -> i32;
type NvmlValue = unsafe extern "C" fn(Device, *mut u32) -> i32;
type NvmlSensor = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
type NvmlUtilization = unsafe extern "C" fn(Device, *mut [u32; 2]) -> i32;
type NvmlMemory = unsafe extern "C" fn(Device, *mut [u64; 3]) -> i32;

struct Nvml {
    device: Device,
    name: String,
    temperature: NvmlSensor,
    clock: NvmlSensor,
    utilization: NvmlUtilization,
    memory: NvmlMemory,
    power: NvmlValue,
}

impl Nvml {
    fn load() -> Option<Nvml> {
        unsafe {
            // Only from System32, so no planted nvml.dll can be picked up.
            let library =
                LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            unsafe fn get<T: Copy>(library: HMODULE, name: PCSTR) -> Option<T> {
                let address = GetProcAddress(library, name)?;
                Some(std::mem::transmute_copy(&address))
            }
            let init: NvmlInit = get(library, s!("nvmlInit_v2"))?;
            let handle: NvmlHandle = get(library, s!("nvmlDeviceGetHandleByIndex_v2"))?;
            let name: NvmlName = get(library, s!("nvmlDeviceGetName"))?;
            let mut device: Device = std::ptr::null_mut();
            if init() != 0 || handle(0, &mut device) != 0 {
                return None;
            }
            let mut buffer = [0u8; 96];
            let _ = name(device, buffer.as_mut_ptr(), buffer.len() as u32);
            let end = buffer.iter().position(|&c| c == 0).unwrap_or(0);
            Some(Nvml {
                device,
                name: String::from_utf8_lossy(&buffer[..end]).replace("NVIDIA GeForce ", ""),
                temperature: get(library, s!("nvmlDeviceGetTemperature"))?,
                clock: get(library, s!("nvmlDeviceGetClockInfo"))?,
                utilization: get(library, s!("nvmlDeviceGetUtilizationRates"))?,
                memory: get(library, s!("nvmlDeviceGetMemoryInfo"))?,
                power: get(library, s!("nvmlDeviceGetPowerUsage"))?,
            })
        }
    }

    fn sample(&self) -> Value {
        unsafe {
            let sensor = |f: NvmlSensor| {
                let mut v = 0u32;
                (f(self.device, 0, &mut v) == 0).then_some(v)
            };
            let mut use_rates = [0u32; 2];
            let usage = ((self.utilization)(self.device, &mut use_rates) == 0).then_some(use_rates[0]);
            // total, free, used
            let mut memory = [0u64; 3];
            let memory = ((self.memory)(self.device, &mut memory) == 0)
                .then(|| json!({"used": memory[2], "total": memory[0]}));
            let mut milliwatts = 0u32;
            let watts = ((self.power)(self.device, &mut milliwatts) == 0)
                .then(|| milliwatts / 1000);
            json!({
                "name": self.name,
                "usage": usage,
                "mhz": sensor(self.clock),
                "temp": sensor(self.temperature),
                "watts": watts,
                "vram": memory,
            })
        }
    }
}
