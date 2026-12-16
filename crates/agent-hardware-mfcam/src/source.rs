//! The media source the Frame Server activates for a virtual camera.
//!
//! What it implements follows "Frame Server Custom Media Source" (Windows driver docs): the
//! source is `IMFMediaSourceEx` (with `IMFMediaSource` and `IMFMediaEventGenerator`),
//! `IMFGetService` (mandatory, may refuse every service) and `IKsControl` (the route for
//! camera controls; this camera has none, so every set is `ERROR_SET_NOT_FOUND`); its one
//! stream is `IMFMediaStream2` and `IKsControl`, with `MF_DEVICESTREAM_STREAM_CATEGORY` =
//! `PINNAME_VIDEO_CAPTURE` (the only category a custom source may use), stream id 0, shared
//! with every app (`MF_DEVICESTREAM_FRAMESERVER_SHARED`) and a color source. The Frame Server
//! reaches it through an `IMFActivate` ([`crate::activate`]). It copies its settings into the
//! attribute store `IMFMediaSourceEx::GetSourceAttributes` returns, which is an ordinary store
//! here.
//!
//! Samples are system-memory buffers from `MFCreateMemoryBuffer` (the docs require MF's own
//! allocation functions rather than custom buffers); the source asks for no D3D device and
//! allocator, which the pipeline then supplies conversions around (VCamSample's CPU path).
//!
//! The stream paces itself: a request is answered on the camera's frame clock, one frame
//! interval after the last answer at the earliest, never in a burst to catch up, so an app
//! that asks as fast as it can still gets the camera's rate, as from a sensor. Each answer
//! carries the newest frame the daemon published, converted to the negotiated type, or black
//! if no daemon has published for a while (its frame file is gone or its counter stood
//! still), which is what a camera with nothing behind it shows.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{implement, Error, IUnknown, Interface, Result, GUID, HRESULT, PROPVARIANT};
use windows::Win32::Foundation::{BOOL, ERROR_SET_NOT_FOUND, E_INVALIDARG, E_POINTER, S_OK};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE,
};
use windows::Win32::Media::MediaFoundation::*;

use crate::convert::{self, Subtype};
use crate::section::{self, Geometry, Reader};
use crate::{registration, Alive};

/// An interface or handle moved to the stream's worker thread. Media Foundation's objects
/// here are free-threaded: event queues, samples and buffers document thread-safe methods
/// ("IMFMediaEventQueue": "all of the methods are thread-safe"), and a token is only held and
/// handed back. `windows` marks no MF interface `Send`, so this says it once.
struct Agile<T>(T);
unsafe impl<T> Send for Agile<T> {}
unsafe impl<T> Sync for Agile<T> {}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `MFSetAttributeSize` / `MFSetAttributeRatio`, which are inline helpers in mfapi.h: the
/// high 32 bits hold the first number.
fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// The source for slot `slot`, reading the frame file its registration names. A slot with no
/// file (no camera claimed it, or its daemon is gone) still makes a source, which offers the
/// default format and shows black: the Frame Server may activate a source while publishing
/// the camera, and failing there would fail the camera's `Start`.
pub fn create_for_slot(slot: u32) -> Result<IMFMediaSource> {
    create(registration::frames_dir(slot).map(|dir| section::slot_path(&dir, slot)))
}

/// A source reading the frame file at `path`: what [`create_for_slot`] builds, and what a
/// test drives in its own process with no registration.
pub fn create(path: Option<PathBuf>) -> Result<IMFMediaSource> {
    unsafe {
        let feed = Arc::new(Feed::open(path));
        let g = feed.geometry;
        let mut types = Vec::new();
        for subtype in Subtype::ALL {
            if subtype.fits(g.width, g.height) {
                types.push(Some(media_type(subtype, g)?));
            }
        }
        let descriptor = MFCreateStreamDescriptor(0, &types)?;
        descriptor
            .GetMediaTypeHandler()?
            .SetCurrentMediaType(types[0].as_ref().ok_or(Error::from(E_POINTER))?)?;
        descriptor.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        descriptor.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
        descriptor.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        descriptor.SetUINT32(
            &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
            MFFrameSourceTypes_Color.0 as u32,
        )?;
        let presentation = MFCreatePresentationDescriptor(Some(&[Some(descriptor.clone())]))?;
        presentation.SelectStream(0)?;

        let core = Arc::new(StreamCore {
            queue: Agile(MFCreateEventQueue()?),
            descriptor: Agile(descriptor),
            source: Mutex::new(None),
            feed,
            state: Mutex::new(StreamState {
                running: false,
                subtype: None,
                tokens: VecDeque::new(),
                shutdown: false,
                worker: None,
                counted: false,
            }),
            wake: Condvar::new(),
        });
        let stream: IMFMediaStream2 = Stream {
            core: core.clone(),
            _alive: Alive::new(),
        }
        .into();
        let stream: IMFMediaStream = stream.cast()?;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 4)?;
        let source: IMFMediaSourceEx = Source {
            queue: MFCreateEventQueue()?,
            attributes: attributes.ok_or(Error::from(E_POINTER))?,
            presentation,
            stream,
            core: core.clone(),
            shutdown: Mutex::new(false),
            _alive: Alive::new(),
        }
        .into();
        let source: IMFMediaSource = source.cast()?;
        // The stream's way back to its source, which `GetMediaSource` returns. A cycle until
        // `Shutdown` breaks it, which every MF client must call on a source.
        *lock(&core.source) = Some(Agile(source.clone()));
        Ok(source)
    }
}

/// One media type the stream offers: uncompressed, progressive, BT.601 limited range (what
/// core's YUY2 frames are), at the camera's size and rate.
unsafe fn media_type(subtype: Subtype, g: Geometry) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    let bytes = subtype.frame_bytes(g.width, g.height) as u32;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &subtype.guid())?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(g.width, g.height))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack(g.fps, 1))?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    t.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
    t.SetUINT32(&MF_MT_SAMPLE_SIZE, bytes)?;
    t.SetUINT32(&MF_MT_DEFAULT_STRIDE, subtype.stride(g.width))?;
    t.SetUINT32(
        &MF_MT_AVG_BITRATE,
        bytes.saturating_mul(8).saturating_mul(g.fps),
    )?;
    t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
    Ok(t)
}

/// The frame file, as the source reads it.
struct Feed {
    path: Option<PathBuf>,
    /// Fixed when the source is made: its media types are already published.
    geometry: Geometry,
    inner: Mutex<FeedInner>,
}

struct FeedInner {
    reader: Option<Reader>,
    /// When the file was last looked for, so a missing one is retried once a second, not
    /// once a frame.
    looked: Instant,
    /// The newest YUY2 frame read, or black.
    frame: Vec<u8>,
    published: u64,
    /// When `published` last moved.
    moved: Instant,
}

impl Feed {
    fn open(path: Option<PathBuf>) -> Feed {
        let reader = path.as_deref().and_then(|p| Reader::open(p).ok());
        let geometry = reader
            .as_ref()
            .map_or_else(Geometry::default, |r| r.geometry());
        let now = Instant::now();
        Feed {
            path,
            geometry,
            inner: Mutex::new(FeedInner {
                reader,
                looked: now,
                frame: convert::black_yuy2(geometry.width, geometry.height),
                published: 0,
                moved: now,
            }),
        }
    }

    /// Run `f` on the reader, opening the file first if it was missing and is there now with
    /// the geometry this source already offers.
    fn with_reader<R>(&self, inner: &mut FeedInner, f: impl FnOnce(&Reader) -> R) -> Option<R> {
        if inner.reader.is_none() && inner.looked.elapsed() >= Duration::from_secs(1) {
            inner.looked = Instant::now();
            inner.reader = self
                .path
                .as_deref()
                .and_then(|p| Reader::open(p).ok())
                .filter(|r| r.geometry() == self.geometry);
        }
        inner.reader.as_ref().map(f)
    }

    fn started(&self, subtype: Subtype) {
        let mut inner = lock(&self.inner);
        self.with_reader(&mut inner, |r| r.started(subtype));
    }

    fn stopped(&self) {
        let mut inner = lock(&self.inner);
        self.with_reader(&mut inner, |r| r.stopped());
    }

    fn delivered(&self) {
        let mut inner = lock(&self.inner);
        self.with_reader(&mut inner, |r| r.delivered());
    }

    /// Write the newest frame into `out` as `subtype`.
    fn render(&self, subtype: Subtype, out: &mut [u8]) {
        let g = self.geometry;
        let mut guard = lock(&self.inner);
        let inner = &mut *guard;
        let mut frame = std::mem::take(&mut inner.frame);
        let got = self
            .with_reader(inner, |r| r.read_into(&mut frame))
            .flatten();
        if let Some(published) = got {
            if published != inner.published {
                inner.published = published;
                inner.moved = Instant::now();
            }
        }
        // The daemon publishes every frame time even for a still picture, so a counter
        // standing still for a second (three frames at a slow rate) means it is gone.
        let stale = Duration::from_millis((3000 / g.fps.max(1) as u64).max(1000));
        if inner.published == 0 || inner.moved.elapsed() > stale {
            frame = convert::black_yuy2(g.width, g.height);
        }
        convert::write(subtype, &frame, g.width, g.height, out);
        inner.frame = frame;
    }
}

/// What the stream object, its source and its worker thread share.
struct StreamCore {
    queue: Agile<IMFMediaEventQueue>,
    descriptor: Agile<IMFStreamDescriptor>,
    source: Mutex<Option<Agile<IMFMediaSource>>>,
    feed: Arc<Feed>,
    state: Mutex<StreamState>,
    wake: Condvar,
}

struct StreamState {
    running: bool,
    /// What the running stream delivers.
    subtype: Option<Subtype>,
    /// `RequestSample` tokens waiting for a frame, oldest first.
    tokens: VecDeque<Option<Agile<IUnknown>>>,
    shutdown: bool,
    worker: Option<JoinHandle<()>>,
    /// Whether this stream counts itself as running in the frame file's feedback.
    counted: bool,
}

impl StreamCore {
    fn state(&self) -> MutexGuard<'_, StreamState> {
        lock(&self.state)
    }

    fn running(&self) -> bool {
        self.state().running
    }

    /// Start (or restart with another type) and say so on the stream's queue.
    fn start(self: &Arc<Self>, subtype: Subtype, at: i64) -> Result<()> {
        {
            let mut s = self.state();
            if s.shutdown {
                return Err(MF_E_SHUTDOWN.into());
            }
            if s.counted {
                self.feed.stopped();
            }
            self.feed.started(subtype);
            s.counted = true;
            s.running = true;
            s.subtype = Some(subtype);
            if s.worker.is_none() {
                let core = self.clone();
                s.worker = Some(
                    std::thread::Builder::new()
                        .name("agent-hardware-mfcam".into())
                        .spawn(move || core.work())
                        .map_err(|e| {
                            Error::new(windows::Win32::Foundation::E_FAIL, e.to_string())
                        })?,
                );
            }
        }
        self.wake.notify_all();
        unsafe {
            self.queue.0.QueueEventParamVar(
                MEStreamStarted.0 as u32,
                &GUID::zeroed(),
                S_OK,
                &PROPVARIANT::from(at),
            )
        }
    }

    /// Stop, dropping waiting requests, and say so if it was running.
    fn stop(&self) -> Result<()> {
        let was = {
            let mut s = self.state();
            let was = s.running;
            s.running = false;
            s.tokens.clear();
            if s.counted {
                self.feed.stopped();
                s.counted = false;
            }
            was
        };
        if was {
            unsafe {
                self.queue.0.QueueEventParamVar(
                    MEStreamStopped.0 as u32,
                    &GUID::zeroed(),
                    S_OK,
                    std::ptr::null(),
                )
            }?;
        }
        Ok(())
    }

    fn shutdown(&self) {
        let worker = {
            let mut s = self.state();
            s.shutdown = true;
            s.running = false;
            s.tokens.clear();
            if s.counted {
                self.feed.stopped();
                s.counted = false;
            }
            s.worker.take()
        };
        self.wake.notify_all();
        if let Some(worker) = worker {
            if worker.thread().id() != std::thread::current().id() {
                let _ = worker.join();
            }
        }
        unsafe {
            let _ = self.queue.0.Shutdown();
        }
        *lock(&self.source) = None;
    }

    /// The worker: answer each request on the frame clock until shutdown.
    fn work(self: Arc<Self>) {
        let g = self.feed.geometry;
        let interval = Duration::from_nanos(1_000_000_000 / g.fps.max(1) as u64);
        let mut next: Option<Instant> = None;
        loop {
            let (token, subtype) = {
                let mut s = self.state();
                loop {
                    if s.shutdown {
                        return;
                    }
                    if let (true, Some(subtype)) = (s.running && !s.tokens.is_empty(), s.subtype) {
                        let token = s.tokens.pop_front().flatten();
                        break (token, subtype);
                    }
                    s = self.wake.wait(s).unwrap_or_else(|e| e.into_inner());
                }
            };
            let now = Instant::now();
            let due = next.map_or(now, |n| n.max(now));
            if due > now {
                std::thread::sleep(due - now);
            }
            next = Some(due + interval);
            {
                let s = self.state();
                if s.shutdown {
                    return;
                }
                if !s.running {
                    continue;
                }
            }
            if let Err(e) = unsafe { self.deliver(subtype, token) } {
                // MEError on the stream ends the client's session with the reason, rather
                // than leaving it waiting for a sample that never comes.
                unsafe {
                    let _ = self.queue.0.QueueEventParamVar(
                        MEError.0 as u32,
                        &GUID::zeroed(),
                        e.code(),
                        std::ptr::null(),
                    );
                }
            }
        }
    }

    unsafe fn deliver(&self, subtype: Subtype, token: Option<Agile<IUnknown>>) -> Result<()> {
        let g = self.feed.geometry;
        let bytes = subtype.frame_bytes(g.width, g.height);
        let buffer = MFCreateMemoryBuffer(bytes as u32)?;
        let mut data = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None)?;
        self.feed
            .render(subtype, std::slice::from_raw_parts_mut(data, bytes));
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        // Capture sources stamp samples with the MF system clock (VCamSample does likewise);
        // the pipeline rebases them.
        sample.SetSampleTime(MFGetSystemTime())?;
        sample.SetSampleDuration(g.frame_duration())?;
        sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        if let Some(token) = token {
            // Returned so the requester can match the sample to its request (IMFMediaStream::
            // RequestSample: "the stream must attach the token to the sample").
            sample.SetUnknown(&MFSampleExtension_Token, &token.0)?;
        }
        self.queue
            .0
            .QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)?;
        self.feed.delivered();
        Ok(())
    }
}

/// No camera controls: every property, method and event set is unknown, which the pipeline
/// reads as "not supported" (the docs' example IKsControl does the same).
fn no_controls() -> Result<()> {
    Err(ERROR_SET_NOT_FOUND.to_hresult().into())
}

#[implement(IMFMediaStream2, IKsControl)]
struct Stream {
    core: Arc<StreamCore>,
    _alive: Alive,
}

impl Stream_Impl {
    fn live(&self) -> Result<()> {
        if self.core.state().shutdown {
            Err(MF_E_SHUTDOWN.into())
        } else {
            Ok(())
        }
    }
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.core.queue.0.GetEvent(flags.0) }
    }

    fn BeginGetEvent(
        &self,
        callback: Option<&IMFAsyncCallback>,
        state: Option<&IUnknown>,
    ) -> Result<()> {
        self.live()?;
        unsafe { self.core.queue.0.BeginGetEvent(callback, state) }
    }

    fn EndGetEvent(&self, result: Option<&IMFAsyncResult>) -> Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.core.queue.0.EndGetEvent(result) }
    }

    fn QueueEvent(
        &self,
        met: u32,
        extended: *const GUID,
        status: HRESULT,
        value: *const PROPVARIANT,
    ) -> Result<()> {
        self.live()?;
        unsafe {
            self.core
                .queue
                .0
                .QueueEventParamVar(met, extended, status, value)
        }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.live()?;
        lock(&self.core.source)
            .as_ref()
            .map(|s| s.0.clone())
            .ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        self.live()?;
        Ok(self.core.descriptor.0.clone())
    }

    fn RequestSample(&self, token: Option<&IUnknown>) -> Result<()> {
        {
            let mut s = self.core.state();
            if s.shutdown {
                return Err(MF_E_SHUTDOWN.into());
            }
            if !s.running {
                return Err(MF_E_MEDIA_SOURCE_WRONGSTATE.into());
            }
            s.tokens.push_back(token.map(|t| Agile(t.clone())));
        }
        self.core.wake.notify_all();
        Ok(())
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    /// Apps pause or stop one stream of a multi-stream camera this way. Running needs the
    /// type the source was started with, so it is only honoured for a stream started once.
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        self.live()?;
        if value == MF_STREAM_STATE_RUNNING {
            let subtype = self
                .core
                .state()
                .subtype
                .ok_or(Error::from(MF_E_INVALIDREQUEST))?;
            self.core.start(subtype, unsafe { MFGetSystemTime() })
        } else if value == MF_STREAM_STATE_STOPPED || value == MF_STREAM_STATE_PAUSED {
            // Paused is stopped for a live source: there is nothing to hold.
            self.core.stop()
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        self.live()?;
        Ok(if self.core.running() {
            MF_STREAM_STATE_RUNNING
        } else {
            MF_STREAM_STATE_STOPPED
        })
    }
}

impl IKsControl_Impl for Stream_Impl {
    fn KsProperty(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut core::ffi::c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        no_controls()
    }

    fn KsMethod(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut core::ffi::c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        no_controls()
    }

    fn KsEvent(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut core::ffi::c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        no_controls()
    }
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
struct Source {
    queue: IMFMediaEventQueue,
    attributes: IMFAttributes,
    presentation: IMFPresentationDescriptor,
    stream: IMFMediaStream,
    core: Arc<StreamCore>,
    shutdown: Mutex<bool>,
    _alive: Alive,
}

impl Source_Impl {
    fn live(&self) -> Result<()> {
        if *lock(&self.shutdown) {
            Err(MF_E_SHUTDOWN.into())
        } else {
            Ok(())
        }
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.queue.GetEvent(flags.0) }
    }

    fn BeginGetEvent(
        &self,
        callback: Option<&IMFAsyncCallback>,
        state: Option<&IUnknown>,
    ) -> Result<()> {
        self.live()?;
        unsafe { self.queue.BeginGetEvent(callback, state) }
    }

    fn EndGetEvent(&self, result: Option<&IMFAsyncResult>) -> Result<IMFMediaEvent> {
        self.live()?;
        unsafe { self.queue.EndGetEvent(result) }
    }

    fn QueueEvent(
        &self,
        met: u32,
        extended: *const GUID,
        status: HRESULT,
        value: *const PROPVARIANT,
    ) -> Result<()> {
        self.live()?;
        unsafe { self.queue.QueueEventParamVar(met, extended, status, value) }
    }
}

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.live()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        self.live()?;
        unsafe { self.presentation.Clone() }
    }

    /// Select or deselect the one stream as the descriptor says, then report: MENewStream
    /// (or MEUpdatedStream for a stream already running) before MESourceStarted, as
    /// "Writing a Custom Media Source" orders them. Live, so the position is ignored.
    fn Start(
        &self,
        descriptor: Option<&IMFPresentationDescriptor>,
        format: *const GUID,
        _position: *const PROPVARIANT,
    ) -> Result<()> {
        self.live()?;
        let descriptor = descriptor.ok_or(Error::from(E_INVALIDARG))?;
        if !format.is_null() && unsafe { *format } != GUID::zeroed() {
            return Err(MF_E_UNSUPPORTED_TIME_FORMAT.into());
        }
        unsafe {
            if descriptor.GetStreamDescriptorCount()? != 1 {
                return Err(E_INVALIDARG.into());
            }
            let mut selected = BOOL(0);
            let mut stream = None;
            descriptor.GetStreamDescriptorByIndex(0, &mut selected, &mut stream)?;
            let stream = stream.ok_or(Error::from(E_INVALIDARG))?;
            if stream.GetStreamIdentifier()? != 0 {
                return Err(E_INVALIDARG.into());
            }
            let now = MFGetSystemTime();
            if selected.as_bool() {
                let current = stream.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                let subtype = Subtype::from_guid(&current.GetGUID(&MF_MT_SUBTYPE)?)
                    .ok_or(Error::from(MF_E_INVALIDMEDIATYPE))?;
                self.presentation.SelectStream(0)?;
                let event = if self.core.running() {
                    MEUpdatedStream
                } else {
                    MENewStream
                };
                self.queue.QueueEventParamUnk(
                    event.0 as u32,
                    &GUID::zeroed(),
                    S_OK,
                    &self.stream,
                )?;
                self.core.start(subtype, now)?;
            } else {
                self.presentation.DeselectStream(0)?;
                self.core.stop()?;
            }
            self.queue.QueueEventParamVar(
                MESourceStarted.0 as u32,
                &GUID::zeroed(),
                S_OK,
                &PROPVARIANT::from(now),
            )
        }
    }

    fn Stop(&self) -> Result<()> {
        self.live()?;
        self.core.stop()?;
        unsafe {
            self.queue.QueueEventParamVar(
                MESourceStopped.0 as u32,
                &GUID::zeroed(),
                S_OK,
                std::ptr::null(),
            )
        }
    }

    /// A live camera cannot pause (the docs' sample refuses it too).
    fn Pause(&self) -> Result<()> {
        self.live()?;
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        {
            let mut down = lock(&self.shutdown);
            if *down {
                return Err(MF_E_SHUTDOWN.into());
            }
            *down = true;
        }
        self.core.shutdown();
        unsafe {
            let _ = self.queue.Shutdown();
        }
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.live()?;
        Ok(self.attributes.clone())
    }

    /// The stream descriptor carries the stream's attributes (category, id, sharing).
    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        self.live()?;
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        self.core.descriptor.0.cast()
    }

    /// Accepted and unused: frames are system memory, and the pipeline copies them to the
    /// GPU itself when its consumer wants that.
    fn SetD3DManager(&self, _manager: Option<&IUnknown>) -> Result<()> {
        self.live()
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(
        &self,
        _service: *const GUID,
        _riid: *const GUID,
        object: *mut *mut core::ffi::c_void,
    ) -> Result<()> {
        if !object.is_null() {
            unsafe { *object = std::ptr::null_mut() };
        }
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut core::ffi::c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        no_controls()
    }

    fn KsMethod(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut core::ffi::c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        no_controls()
    }

    fn KsEvent(
        &self,
        _: *const KSIDENTIFIER,
        _: u32,
        _: *mut core::ffi::c_void,
        _: u32,
        _: *mut u32,
    ) -> Result<()> {
        no_controls()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_matches_mfapi() {
        // MFSetAttributeSize(640, 480) stores 640 << 32 | 480.
        assert_eq!(pack(640, 480), 0x0000_0280_0000_01e0);
    }
}
