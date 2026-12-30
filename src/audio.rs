//! What the PC plays (WASAPI loopback) -> Opus, 10 ms packets.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use bytes::Bytes;
use tokio::sync::broadcast;
use unsafe_libopus::{
    opus_encode_float, opus_encoder_create, opus_encoder_ctl, opus_encoder_destroy, OpusEncoder,
    OPUS_APPLICATION_AUDIO, OPUS_OK, OPUS_SET_BITRATE_REQUEST,
};
use windows::{
    core::{Error, Result},
    Win32::{
        Foundation::E_FAIL,
        Media::Audio::*,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
        },
    },
};

const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// Samples per channel in one packet.
const FRAME: usize = 480;
pub const PACKET: Duration = Duration::from_millis(10);
/// Captured sound kept waiting; anything older is dropped to stay in time.
const BACKLOG: usize = FRAME * CHANNELS * 6;

/// Shared between the capture thread and viewer sessions.
pub struct Sound {
    pub packets: broadcast::Sender<Bytes>,
    pub listeners: AtomicUsize,
}

impl Sound {
    pub fn start() -> Arc<Sound> {
        let sound = Arc::new(Sound {
            packets: broadcast::channel(16).0,
            listeners: AtomicUsize::new(0),
        });
        let shared = sound.clone();
        thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                crate::perf::thread(windows::core::w!("Pro Audio"));
                loop {
                while shared.listeners.load(Ordering::SeqCst) == 0 {
                    thread::sleep(Duration::from_millis(100));
                }
                if let Err(e) = capture(&shared) {
                    // No output device, or it went away: try again shortly.
                    crate::logfile::line(&format!("audio capture error: {e}"));
                    thread::sleep(Duration::from_secs(3));
                }
                }
            })
            .expect("spawn audio thread");
        sound
    }
}

struct Encoder(*mut OpusEncoder);

impl Encoder {
    fn new() -> Result<Encoder> {
        let mut error = 0;
        let raw = unsafe {
            opus_encoder_create(RATE as i32, CHANNELS as i32, OPUS_APPLICATION_AUDIO, &mut error)
        };
        if error != OPUS_OK || raw.is_null() {
            return Err(Error::new(E_FAIL, "Opus encoder"));
        }
        unsafe {
            opus_encoder_ctl!(raw, OPUS_SET_BITRATE_REQUEST, 128_000i32);
        }
        Ok(Encoder(raw))
    }

    fn encode(&mut self, frame: &[f32]) -> Option<Bytes> {
        let mut packet = [0u8; 1500];
        let length = unsafe {
            opus_encode_float(
                self.0,
                frame.as_ptr(),
                FRAME as i32,
                packet.as_mut_ptr(),
                packet.len() as i32,
            )
        };
        (length > 0).then(|| Bytes::copy_from_slice(&packet[..length as usize]))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { opus_encoder_destroy(self.0) }
    }
}

fn default_device(enumerator: &IMMDeviceEnumerator) -> Result<(IMMDevice, String)> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let raw = device.GetId()?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok((device, id))
    }
}

fn capture(sound: &Sound) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let (device, id) = default_device(&enumerator)?;
    let format = WAVEFORMATEX {
        // IEEE float
        wFormatTag: 3,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * CHANNELS as u32 * 4,
        nBlockAlign: CHANNELS as u16 * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let (client, reader) = unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        // Windows converts from whatever the device mixes at.
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            2_000_000, // 200 ms, in 100 ns units
            0,
            &format,
            None,
        )?;
        let reader: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        (client, reader)
    };
    let mut encoder = Encoder::new()?;
    let mut buffered: VecDeque<f32> = VecDeque::new();
    let mut frame = vec![0f32; FRAME * CHANNELS];
    let mut next = Instant::now() + PACKET;
    let mut checked = Instant::now();

    let result = (|| -> Result<()> {
        while sound.listeners.load(Ordering::SeqCst) > 0 {
            unsafe {
                while reader.GetNextPacketSize()? > 0 {
                    let mut data = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    reader.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let samples = frames as usize * CHANNELS;
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        buffered.extend(std::iter::repeat_n(0.0, samples));
                    } else {
                        buffered.extend(std::slice::from_raw_parts(data as *const f32, samples));
                    }
                    reader.ReleaseBuffer(frames)?;
                }
            }
            let now = Instant::now();
            if now >= next {
                // Nothing plays -> nothing is captured: send silence to keep time.
                for sample in frame.iter_mut() {
                    *sample = buffered.pop_front().unwrap_or(0.0);
                }
                if buffered.len() > BACKLOG {
                    buffered.drain(..buffered.len() - BACKLOG);
                }
                if let Some(packet) = encoder.encode(&frame) {
                    let _ = sound.packets.send(packet);
                }
                next = (next + PACKET).max(now);
            }
            // Follow the user switching speakers or headphones.
            if checked.elapsed() > Duration::from_secs(2) {
                checked = Instant::now();
                if default_device(&enumerator)?.1 != id {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(3));
        }
        Ok(())
    })();
    unsafe {
        let _ = client.Stop();
    }
    result
}
