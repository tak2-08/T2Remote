//! Screen capture (Windows Graphics Capture) -> NV12 (GPU) -> H.264 (hardware
//! Media Foundation encoder). Frames never leave GPU memory before encoding.

use std::{
    mem::ManuallyDrop,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use bytes::Bytes;
use tokio::sync::broadcast;

use crate::display;
use windows::{
    core::{Interface, Result, GUID},
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{E_FAIL, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
        Media::MediaFoundation::*,
        System::{
            Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED},
            Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED},
            Variant::VARIANT,
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
            },
        },
    },
};

const FPS: u32 = 60;
const BITRATE: u32 = 14_000_000;
const MAX_SIDE: u32 = 2560;

#[derive(Clone)]
pub struct Frame {
    pub data: Bytes,
    pub duration: Duration,
    pub key: bool,
}

/// Shared between the encoder thread and viewer sessions.
pub struct Hub {
    pub frames: broadcast::Sender<Frame>,
    pub viewers: AtomicUsize,
    pub need_key: AtomicBool,
}

impl Hub {
    pub fn start() -> Arc<Hub> {
        let hub = Arc::new(Hub {
            frames: broadcast::channel(8).0,
            viewers: AtomicUsize::new(0),
            need_key: AtomicBool::new(true),
        });
        let h = hub.clone();
        thread::Builder::new()
            .name("video".into())
            .spawn(move || loop {
                // Capture only while somebody is watching, so an idle server
                // costs nothing and shows no capture indicator.
                while h.viewers.load(Ordering::SeqCst) == 0 {
                    thread::sleep(Duration::from_millis(100));
                }
                // A sleeping monitor would freeze the picture.
                unsafe {
                    SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED);
                }
                let result = run(&h);
                unsafe {
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
                if let Err(e) = result {
                    crate::logfile::line(&format!("video pipeline error: {e}"));
                    thread::sleep(Duration::from_secs(1));
                }
            })
            .expect("spawn video thread");
        hub
    }
}

fn device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let device: ID3D11Device = device.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    unsafe {
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    }
    Ok((device, context.ok_or_else(|| windows::core::Error::from(E_FAIL))?))
}

struct Capture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    width: u32,
    height: u32,
}

impl Capture {
    fn start(device: &ID3D11Device) -> Result<Capture> {
        let target = display::target().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        unsafe {
            let monitor = display::handle_of(&target);
            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(monitor)?;
            let dxgi: IDXGIDevice = device.cast()?;
            let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            // Not available on every Windows build; the yellow border is cosmetic.
            let _ = session.SetIsBorderRequired(false);
            session.SetIsCursorCaptureEnabled(true)?;
            session.StartCapture()?;
            Ok(Capture {
                pool,
                session,
                width: size.Width as u32,
                height: size.Height as u32,
            })
        }
    }

    /// Copies the newest captured frame into `target`. Returns false when the
    /// screen has not changed since the last call.
    fn latest(&self, context: &ID3D11DeviceContext, target: &ID3D11Texture2D) -> Result<bool> {
        let mut newest = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            newest = Some(f);
        }
        let Some(frame) = newest else { return Ok(false) };
        let size = frame.ContentSize()?;
        if size.Width as u32 != self.width || size.Height as u32 != self.height {
            // Resolution changed: rebuild the whole pipeline.
            return Err(windows::core::Error::new(E_FAIL, "screen size changed"));
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        unsafe {
            let texture: ID3D11Texture2D = access.GetInterface()?;
            context.CopyResource(target, &texture);
        }
        Ok(true)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut out = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut out))? };
    out.ok_or_else(|| E_FAIL.into())
}

/// BGRA -> NV12 (with optional downscale) on the GPU video processor.
struct Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
}

impl Converter {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        from: (u32, u32),
        to: (u32, u32),
    ) -> Result<Converter> {
        let video_device: ID3D11VideoDevice = device.cast()?;
        let video_context: ID3D11VideoContext = context.cast()?;
        let rate = DXGI_RATIONAL { Numerator: FPS, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: to.0,
            OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        unsafe {
            let enumerator = video_device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV::default(),
                },
            };
            let mut input = None;
            video_device.CreateVideoProcessorInputView(
                source,
                &enumerator,
                &view_desc,
                Some(&mut input),
            )?;
            if let Ok(ctx1) = video_context.cast::<ID3D11VideoContext1>() {
                ctx1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                ctx1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            }
            Ok(Converter {
                video_device,
                video_context,
                enumerator,
                processor,
                input: input.ok_or_else(|| windows::core::Error::from(E_FAIL))?,
            })
        }
    }

    fn convert(&self, target: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            self.video_device.CreateVideoProcessorOutputView(
                target,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )?;
            let view = view.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
                ..Default::default()
            };
            let result = self.video_context.VideoProcessorBlt(
                &self.processor,
                &view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result
        }
    }
}

struct Encoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    width: u32,
    height: u32,
}

fn pair(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn media_type(subtype: GUID, width: u32, height: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

fn hardware_encoders() -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let found = (0..count as usize)
            .filter_map(|i| (*list.add(i)).take())
            .collect();
        CoTaskMemFree(Some(list as *const _));
        Ok(found)
    }
}

impl Encoder {
    fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Encoder> {
        let mut last = windows::core::Error::new(E_FAIL, "no hardware H.264 encoder found");
        for activate in hardware_encoders()? {
            match Encoder::open(&activate, device, width, height) {
                Ok(e) => return Ok(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn open(
        activate: &IMFActivate,
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<Encoder> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut reset = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut reset, &mut manager)?;
            let manager = manager.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            manager.ResetDevice(device, reset)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let codec: ICodecAPI = transform.cast()?;
            let set = |key: &GUID, value: VARIANT| {
                // Vendors support different subsets; unsupported keys are skipped.
                let _ = codec.SetValue(key, &value);
            };
            set(
                &CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
            );
            set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(BITRATE));
            set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(FPS * 4));

            let out = media_type(MFVideoFormat_H264, width, height)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, BITRATE)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            transform.SetOutputType(0, &out, 0)?;
            let input = media_type(MFVideoFormat_NV12, width, height)?;
            transform.SetInputType(0, &input, 0)?;

            let events: IMFMediaEventGenerator = transform.cast()?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Encoder {
                transform,
                events,
                codec,
                _manager: manager,
                width,
                height,
            })
        }
    }

    fn force_key(&self) {
        unsafe {
            let _ = self
                .codec
                .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
        }
    }

    fn feed(&self, texture: &ID3D11Texture2D, time: Duration) -> Result<()> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
            buffer.SetCurrentLength(self.width * self.height * 3 / 2)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime((time.as_nanos() / 100) as i64)?;
            sample.SetSampleDuration(10_000_000 / i64::from(FPS))?;
            self.transform.ProcessInput(0, &sample, 0)
        }
    }

    /// Returns one encoded access unit in Annex B form.
    fn drain(&self) -> Result<Option<Vec<u8>>> {
        unsafe {
            let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0u32;
            let result = self.transform.ProcessOutput(0, &mut out, &mut status);
            let sample = ManuallyDrop::take(&mut out[0].pSample);
            ManuallyDrop::drop(&mut out[0].pEvents);
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &t, 0)?;
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
            let Some(sample) = sample else { return Ok(None) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            Ok(Some(data))
        }
    }

    /// SPS/PPS as stored on the output type, for encoders that omit them in-band.
    fn sequence_header(&self) -> Vec<u8> {
        unsafe {
            let Ok(t) = self.transform.GetOutputCurrentType(0) else {
                return Vec::new();
            };
            let Ok(size) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
                return Vec::new();
            };
            let mut data = vec![0u8; size as usize];
            if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut data, None).is_err() {
                return Vec::new();
            }
            data
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            // Tell the hardware encoder to stop before tearing it down.
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

/// NAL unit types present in an Annex B buffer.
fn nal_types(data: &[u8]) -> impl Iterator<Item = u8> + '_ {
    data.windows(4)
        .filter(|w| w[..3] == [0, 0, 1])
        .map(|w| w[3] & 0x1f)
}

fn run(hub: &Hub) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    let version = display::version();
    let (device, context) = device()?;
    let capture = Capture::start(&device)?;
    let from = (capture.width, capture.height);
    let longest = from.0.max(from.1);
    let side = |v: u32| (v * longest.min(MAX_SIDE) / longest) & !1;
    let (width, height) = (side(from.0), side(from.1));
    let screen = texture(&device, from.0, from.1, DXGI_FORMAT_B8G8R8A8_UNORM)?;
    let converter = Converter::new(&device, &context, &screen, from, (width, height))?;
    // The encoder may still hold the previous surface, so rotate through a few.
    let surfaces = (0..4)
        .map(|_| texture(&device, width, height, DXGI_FORMAT_NV12))
        .collect::<Result<Vec<_>>>()?;
    let encoder = Encoder::new(&device, width, height)?;
    crate::logfile::line(&format!(
        "video: {}x{} -> {width}x{height} @ {FPS} fps",
        from.0, from.1
    ));

    let interval = Duration::from_secs(1) / FPS;
    let start = Instant::now();
    let mut next = Instant::now();
    let mut previous = Instant::now();
    let mut index = 0usize;
    let mut have_screen = false;
    let mut header = Vec::new();

    while hub.viewers.load(Ordering::SeqCst) > 0 && display::version() == version {
        let event = unsafe { encoder.events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))? };
        let kind = unsafe { event.GetType()? } as i32;
        if kind == METransformNeedInput.0 {
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            }
            next = (next + interval).max(Instant::now());
            have_screen |= capture.latest(&context, &screen)?;
            let waiting = Instant::now();
            while !have_screen {
                if waiting.elapsed() > Duration::from_secs(3) {
                    return Err(windows::core::Error::new(E_FAIL, "no frame from screen capture"));
                }
                thread::sleep(Duration::from_millis(5));
                have_screen = capture.latest(&context, &screen)?;
            }
            let surface = &surfaces[index % surfaces.len()];
            index += 1;
            converter.convert(surface)?;
            if hub.need_key.swap(false, Ordering::SeqCst) {
                encoder.force_key();
            }
            encoder.feed(surface, start.elapsed())?;
        } else if kind == METransformHaveOutput.0 {
            let Some(mut data) = encoder.drain()? else { continue };
            let key = nal_types(&data).any(|t| t == 5);
            if key && !nal_types(&data).any(|t| t == 7) {
                if header.is_empty() {
                    header = encoder.sequence_header();
                }
                data.splice(0..0, header.iter().copied());
            }
            let now = Instant::now();
            let _ = hub.frames.send(Frame {
                data: data.into(),
                duration: now - previous,
                key,
            });
            previous = now;
        }
    }
    Ok(())
}
