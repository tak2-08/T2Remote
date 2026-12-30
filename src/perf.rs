//! Asks Windows to treat this background app as what it is while a tablet is
//! watching: something that must react within milliseconds, also when a game
//! keeps the processor and the graphics card busy.

use windows::{
    core::PCWSTR,
    Wdk::Graphics::Direct3D::{
        D3DKMTSetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL,
        D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
    },
    Win32::{
        Media::{timeBeginPeriod, timeEndPeriod},
        System::Threading::{
            AvSetMmThreadCharacteristicsW, GetCurrentProcess, ProcessPowerThrottling,
            SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        },
    },
};

/// Once at start: no efficiency mode, precise timers even without a window,
/// and a place near the front of the graphics card's queue.
pub fn process() {
    unsafe {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        // Older Windows versions know neither: nothing is lost then.
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of_val(&state) as u32,
        );
        // Our small copy-and-encode job would otherwise wait behind the game's
        // whole frame. "High" can need rights an ordinary account lacks.
        if D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH)
            .is_err()
        {
            let _ = D3DKMTSetProcessSchedulingPriorityClass(
                GetCurrentProcess(),
                D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL,
            );
        }
    }
}

/// Raises the calling thread through the multimedia scheduler. `task` is one of
/// its registered names ("Games", "Pro Audio").
pub fn thread(task: PCWSTR) {
    let mut index = 0;
    // The registration ends with the thread.
    let _ = unsafe { AvSetMmThreadCharacteristicsW(task, &mut index) };
}

/// Millisecond timers for as long as this exists.
pub struct FineTimer;

impl FineTimer {
    pub fn start() -> FineTimer {
        unsafe { timeBeginPeriod(1) };
        FineTimer
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        unsafe { timeEndPeriod(1) };
    }
}
