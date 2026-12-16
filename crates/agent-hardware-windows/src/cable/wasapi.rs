//! The Windows audio APIs the cable backend speaks: MMDevice to find endpoints, WASAPI
//! (`IAudioClient`) to play into one and record from another, the session manager
//! (`IAudioSessionManager2`) to tell whether an app is using one, and `IAudioEndpointVolume`
//! to read the level Windows set on it. Nothing here changes an endpoint's volume or the
//! system's default devices.
//!
//! References: "Core Audio APIs" and "WASAPI" in the Windows SDK documentation;
//! "Exclusive-Mode Streams" and "Audio Sessions" for the event-driven, shared-mode streams
//! used here.

use agent_hardware_core::{Error, ErrorCode, Result, SAMPLE_RATE};
use windows::core::HSTRING;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eRender, AudioSessionStateActive, EDataFlow, IAudioCaptureClient, IAudioClient,
    IAudioRenderClient, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_DEVICE_IN_USE,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// One audio endpoint: the name Windows shows (and apps list), and its MMDevice id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
}

/// COM for as long as this lives. A thread someone else already put in an apartment keeps
/// it: `RPC_E_CHANGED_MODE` only means the matching uninitialize is not ours to call, and
/// the MMDevice objects used here work from either apartment.
pub struct Apartment(bool);

impl Apartment {
    pub fn enter() -> Self {
        // SAFETY: plain COM initialization; `S_FALSE` (already in the MTA) still owes an
        // uninitialize, which `is_ok` counts.
        Apartment(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful initialize above, on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    // SAFETY: creating the system's endpoint enumerator; the caller holds an apartment.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Every active endpoint of one direction. A disabled or unplugged endpoint is still listed
/// by Windows but carries nothing, so `DEVICE_STATE_ACTIVE` is what makes "found" mean
/// "usable". An audio service that does not answer is no endpoints.
pub fn endpoints(flow: EDataFlow) -> Vec<Endpoint> {
    let Ok(enumerator) = enumerator() else {
        return Vec::new();
    };
    // SAFETY: COM calls on live interfaces; the id string is task-allocated and freed here.
    unsafe {
        let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let count = collection.GetCount().unwrap_or(0);
        (0..count)
            .filter_map(|i| {
                let device = collection.Item(i).ok()?;
                let raw = device.GetId().ok()?;
                let id = raw.to_string().ok();
                CoTaskMemFree(Some(raw.0 as *const _));
                let name = device
                    .OpenPropertyStore(STGM_READ)
                    .ok()?
                    .GetValue(&PKEY_Device_FriendlyName)
                    .ok()?
                    .to_string();
                Some(Endpoint { id: id?, name })
            })
            .collect()
    }
}

pub fn render_endpoints() -> Vec<Endpoint> {
    endpoints(eRender)
}

pub fn capture_endpoints() -> Vec<Endpoint> {
    endpoints(eCapture)
}

/// An `Error` for a WASAPI failure, classed by what the agent can do about it.
pub fn failure(context: &str, e: &windows::core::Error) -> Error {
    if e.code() == AUDCLNT_E_DEVICE_IN_USE {
        // Shared-mode streams coexist; only an exclusive-mode stream keeps us out.
        Error::new(ErrorCode::BackendUnavailable, format!("{context}: an app holds the endpoint in exclusive mode"))
            .with_fix("close the app using the cable exclusively, or untick \"Allow applications to take exclusive control\" in the endpoint's Sound properties")
    } else if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
        Error::new(
            ErrorCode::DeviceGone,
            format!("{context}: the endpoint was disabled or removed"),
        )
    } else {
        Error::internal(format!("{context}: {e}"))
    }
}

pub fn device(id: &str) -> Result<IMMDevice> {
    let e = |err: windows::core::Error| failure(&format!("opening endpoint {id}"), &err);
    // SAFETY: COM calls on a live enumerator with an id string that outlives the call.
    unsafe {
        enumerator()
            .map_err(e)?
            .GetDevice(&HSTRING::from(id))
            .map_err(e)
    }
}

/// Whether any app has an active stream on the endpoint: a session in
/// `AudioSessionStateActive`, which WASAPI enters when a stream on it starts and leaves when
/// the last one stops ("Audio Sessions", IAudioSessionControl::GetState). Sessions that
/// merely exist (an app that opened the device and is idle, Windows' system-sounds session)
/// are inactive, so they do not count.
pub struct Sessions(IAudioSessionManager2);

impl Sessions {
    pub fn open(device: &IMMDevice) -> Result<Self> {
        // SAFETY: activating a documented interface on a live device.
        unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }
            .map(Sessions)
            .map_err(|e| failure("opening the endpoint's session manager", &e))
    }

    /// A fresh enumerator each time: one is a snapshot, so a session an app opened since the
    /// last call is only in a new one.
    pub fn active(&self) -> bool {
        // SAFETY: COM calls on live interfaces.
        unsafe {
            let Ok(list) = self.0.GetSessionEnumerator() else {
                return false;
            };
            let count = list.GetCount().unwrap_or(0);
            (0..count).any(|i| {
                list.GetSession(i)
                    .and_then(|s| s.GetState())
                    .is_ok_and(|state| state == AudioSessionStateActive)
            })
        }
    }
}

/// The master volume (dB) and mute Windows holds for an endpoint. Read only: the cable is
/// the user's, and its levels are theirs.
pub struct Volume(IAudioEndpointVolume);

impl Volume {
    pub fn open(device: &IMMDevice) -> Result<Self> {
        // SAFETY: activating a documented interface on a live device.
        unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }
            .map(Volume)
            .map_err(|e| failure("opening the endpoint's volume", &e))
    }

    pub fn read(&self) -> (Option<f32>, Option<bool>) {
        // SAFETY: COM getters on a live interface.
        unsafe {
            (
                self.0.GetMasterVolumeLevel().ok(),
                self.0.GetMute().ok().map(|m| m.as_bool()),
            )
        }
    }
}

/// 16-bit PCM at the core's 48 kHz (`WAVE_FORMAT_PCM`, mmreg.h's WAVEFORMATEX layout).
fn pcm(channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * channels as u32 * 2,
        nBlockAlign: channels * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// A shared-mode, event-driven stream on one endpoint, in the core's format. The audio
/// engine converts it to the endpoint's mix format (`AUTOCONVERTPCM` with its default
/// resampler, Windows 7 and later), so it works whatever rate and channel count the user
/// set the cable to.
pub struct Stream {
    client: IAudioClient,
    event: HANDLE,
    channels: u16,
    /// Frames the engine's buffer holds.
    pub buffer_frames: u32,
}

impl Stream {
    /// `buffer_ms` is the buffer WASAPI is asked for; it may grant more.
    pub fn open(device: &IMMDevice, channels: u16, buffer_ms: u32) -> Result<Self> {
        let e = |err: windows::core::Error| failure("opening a WASAPI stream on the cable", &err);
        let format = pcm(channels);
        // SAFETY: COM calls on live interfaces; `format` outlives Initialize, and the event
        // is closed in Drop after the client stops using it.
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(e)?;
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // REFERENCE_TIME is in 100 ns units; shared mode takes a periodicity of 0.
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    buffer_ms as i64 * 10_000,
                    0,
                    &format,
                    None,
                )
                .map_err(e)?;
            let event = CreateEventW(None, false, false, None).map_err(e)?;
            // Owned from here, so Drop closes the event on every path out.
            let mut stream = Stream {
                client,
                event,
                channels,
                buffer_frames: 0,
            };
            stream.client.SetEventHandle(stream.event).map_err(e)?;
            stream.buffer_frames = stream.client.GetBufferSize().map_err(e)?;
            Ok(stream)
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: COM call on a live, initialized client.
        unsafe { self.client.Start() }.map_err(|e| failure("starting the stream", &e))
    }

    /// Wait for the engine's next period, or `ms` at most.
    pub fn wait(&self, ms: u32) {
        // SAFETY: the event handle is ours and open.
        unsafe { WaitForSingleObject(self.event, ms) };
    }

    pub fn render(self) -> Result<Render> {
        // SAFETY: GetService on an initialized client.
        let client = unsafe { self.client.GetService::<IAudioRenderClient>() }
            .map_err(|e| failure("opening the render client", &e))?;
        Ok(Render {
            stream: self,
            client,
        })
    }

    pub fn capture(self) -> Result<Capture> {
        // SAFETY: GetService on an initialized client.
        let client = unsafe { self.client.GetService::<IAudioCaptureClient>() }
            .map_err(|e| failure("opening the capture client", &e))?;
        Ok(Capture {
            stream: self,
            client,
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: stopping a client we own, then closing the event it signalled.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// Plays into an endpoint.
pub struct Render {
    pub stream: Stream,
    client: IAudioRenderClient,
}

impl Render {
    /// Frames queued in the engine and not yet played.
    pub fn queued(&self) -> Result<u32> {
        // SAFETY: COM call on a live client.
        unsafe { self.stream.client.GetCurrentPadding() }
            .map_err(|e| failure("reading the stream's padding", &e))
    }

    /// Queue `frames` frames, written by `fill` into interleaved samples.
    pub fn write(&self, frames: u32, fill: impl FnOnce(&mut [i16])) -> Result<()> {
        if frames == 0 {
            return Ok(());
        }
        let e = |err: windows::core::Error| failure("writing to the cable", &err);
        // SAFETY: GetBuffer hands out `frames` frames of the 16-bit format the stream was
        // initialized with, 2-byte aligned, valid until ReleaseBuffer.
        unsafe {
            let data = self.client.GetBuffer(frames).map_err(e)?;
            let samples = std::slice::from_raw_parts_mut(
                data as *mut i16,
                frames as usize * self.stream.channels as usize,
            );
            fill(samples);
            self.client.ReleaseBuffer(frames, 0).map_err(e)
        }
    }
}

/// Records from an endpoint.
pub struct Capture {
    pub stream: Stream,
    client: IAudioCaptureClient,
}

impl Capture {
    /// Hand every packet the engine holds to `take`, as interleaved samples. A packet the
    /// engine flags silent carries no data, only its length (AUDCLNT_BUFFERFLAGS_SILENT).
    pub fn drain(&self, mut take: impl FnMut(&[i16])) -> Result<()> {
        let e = |err: windows::core::Error| failure("reading from the cable", &err);
        let mut silence = Vec::new();
        // SAFETY: each GetBuffer is matched by a ReleaseBuffer, and the data pointer is read
        // only in between, for the frames it reported in the stream's 16-bit format.
        unsafe {
            while self.client.GetNextPacketSize().map_err(e)? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                self.client
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(e)?;
                let len = frames as usize * self.stream.channels as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    silence.resize(len, 0);
                    take(&silence);
                } else {
                    take(std::slice::from_raw_parts(data as *const i16, len));
                }
                self.client.ReleaseBuffer(frames).map_err(e)?;
            }
        }
        Ok(())
    }
}
