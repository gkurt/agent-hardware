//! The source filter: one output pin offering [`crate::format`]'s types at the camera's
//! registered size and rate, pushed by its own thread. Enough DirectShow to be enumerated,
//! connected and streamed from.
//!
//! What a `strmbase` filter would inherit is written out here (pin enumerator, media-type
//! enumerator, allocator negotiation, push loop) because `strmbase` is C++, and carrying a
//! C++ build for it would cost more than the few hundred lines it saves. Two rules from
//! those base classes this code depends on:
//!
//! - **The filter and its pin own each other by containment**, so the back-pointers
//!   (`owner`, `graph`) are not counted. A counted reference either way leaks the pair, and
//!   a leaked filter keeps the DLL loaded in the app forever.
//! - **The streaming thread does not `CoInitialize`** and calls downstream directly. The
//!   server is registered `ThreadingModel=Both`, as every DirectShow source is; a
//!   marshalled hop per frame is not what any app expects.
//!
//! Everything an app can hold carries an [`Alive`] guard: this code runs inside someone
//! else's process, and unloading under a filter they still hold takes them down too. Nothing
//! here may panic either, since unwinding out of a COM call aborts the app.
//!
//! Frames come from the camera's section ([`crate::channel`]) while its daemon publishes,
//! and are black when it does not. The pin never stalls waiting for the daemon: an app that
//! opened the camera gets the registered frame rate whether or not anything feeds it.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{implement, Error, Interface, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_NOTIMPL,
    E_POINTER, E_UNEXPECTED, FALSE, SIZE, S_FALSE, S_OK,
};
use windows::Win32::Media::DirectShow::{
    IAMStreamConfig, IAMStreamConfig_Impl, IBaseFilter, IBaseFilter_Impl, IEnumMediaTypes,
    IEnumMediaTypes_Impl, IEnumPins, IEnumPins_Impl, IFilterGraph, IMediaFilter_Impl,
    IMemAllocator, IMemInputPin, IPin, IPin_Impl, IQualityControl, IQualityControl_Impl, Quality,
    State_Paused, State_Running, State_Stopped, ALLOCATOR_PROPERTIES, AMPROPERTY_PIN_CATEGORY,
    FILTER_INFO, FILTER_STATE, PINDIR_OUTPUT, PIN_DIRECTION, PIN_INFO, VFW_E_ALREADY_CONNECTED,
    VFW_E_INVALIDMEDIATYPE, VFW_E_NOT_CONNECTED, VFW_E_NO_ACCEPTABLE_TYPES, VFW_E_WRONG_STATE,
    VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::IReferenceClock;
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AMPROPSETID_Pin, CLSID_MemoryAllocator, FORMAT_VideoInfo, AM_MEDIA_TYPE, PIN_CATEGORY_CAPTURE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemAlloc, IClassFactory, IClassFactory_Impl, IPersist_Impl,
    CLSCTX_INPROC_SERVER,
};

use crate::channel::{Reader, Seat};
use crate::format::{self, Geometry, Subtype};
use crate::registry::{self, Config};
use crate::Alive;

const PIN_NAME: &str = "Capture";
/// `IKsPropertySet` says a property can be read.
const KSPROPERTY_SUPPORT_GET: u32 = 1;
/// How often to look for a section that is not there, or a newer one after a replug.
const RETRY_EVERY: Duration = Duration::from_millis(500);

/// State shared by the filter and its pin. One lock for the connection, atomics for what
/// the streaming thread touches, so the push loop never contends with a control call.
pub struct PinState {
    clsid: GUID,
    config: Config,
    me: AtomicPtr<c_void>,
    owner: AtomicPtr<c_void>,
    graph: AtomicPtr<c_void>,
    frames: AtomicU64,
    stop: AtomicBool,
    inner: Mutex<Inner>,
}

// COM interfaces are not `Send`, and this is handed to the streaming thread. Sound for the
// reason in the module doc: the server is free-threaded, so every interface in here is
// callable from any thread of this process.
unsafe impl Send for PinState {}
unsafe impl Sync for PinState {}

struct Inner {
    peer: Option<IPin>,
    input: Option<IMemInputPin>,
    allocator: Option<IMemAllocator>,
    /// The type the connection carries.
    subtype: Option<Subtype>,
    /// The type `IAMStreamConfig::SetFormat` asked for, used by the next `Connect`.
    preferred: Option<Subtype>,
    thread: Option<JoinHandle<()>>,
    state: FILTER_STATE,
}

impl PinState {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn geometry(&self) -> Geometry {
        self.config.geometry
    }

    fn owner(&self) -> Option<IBaseFilter> {
        let raw = self.owner.load(Ordering::Acquire);
        unsafe { IBaseFilter::from_raw_borrowed(&raw) }.cloned()
    }

    fn me(&self) -> Option<IPin> {
        let raw = self.me.load(Ordering::Acquire);
        unsafe { IPin::from_raw_borrowed(&raw) }.cloned()
    }

    /// Start pushing, if connected and not already running.
    fn start(self: &Arc<Self>) -> Result<()> {
        let mut inner = self.lock();
        if inner.thread.is_some() {
            return Ok(());
        }
        let (Some(input), Some(allocator), Some(subtype)) =
            (inner.input.clone(), inner.allocator.clone(), inner.subtype)
        else {
            return Ok(());
        };
        unsafe { allocator.Commit()? };
        self.stop.store(false, Ordering::Release);
        let push = Push {
            input,
            allocator,
            subtype,
            source: Source::new(self.clsid, self.config.clone()),
        };
        let state = self.clone();
        inner.thread = Some(std::thread::spawn(move || push.run(&state)));
        Ok(())
    }

    /// Stop pushing. Decommitting is what unblocks a `GetBuffer` waiting on a buffer the
    /// app still holds; the stop flag alone can wait forever.
    fn halt(&self) {
        let thread = {
            let mut inner = self.lock();
            self.stop.store(true, Ordering::Release);
            if let Some(allocator) = inner.allocator.clone() {
                unsafe {
                    let _ = allocator.Decommit();
                }
            }
            inner.thread.take()
        };
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

/// The daemon's section, opened when it appears, and the seat this filter holds in it.
struct Source {
    clsid: GUID,
    section: String,
    geometry: Geometry,
    reader: Option<Reader>,
    seat: Option<Seat>,
    /// The publish count at the last frame taken, and when it last moved. A daemon that
    /// stopped looks exactly like one that never started, so standing still is the only
    /// liveness signal there is.
    seen: u64,
    changed: Instant,
    retry: Instant,
    yuy2: Vec<u8>,
}

impl Source {
    fn new(clsid: GUID, config: Config) -> Self {
        let now = Instant::now();
        Self {
            clsid,
            section: config.section,
            geometry: config.geometry,
            reader: None,
            seat: None,
            seen: 0,
            changed: now,
            retry: now,
            yuy2: vec![0; config.geometry.yuy2_bytes()],
        }
    }

    /// How long the publish count may stand still before the daemon counts as gone: the
    /// daemon publishes every frame interval, so five missed intervals, and at least 250 ms
    /// so a busy daemon that skipped a frame or two does not flash black.
    fn stale(&self) -> Duration {
        Duration::from_millis((5000 / self.geometry.fps.max(1) as u64).max(250))
    }

    /// Open the section if it is not open, or move to a newer one: a replug of the same
    /// camera names a new section in the registry, which an app streaming since before it
    /// would otherwise never see.
    fn connect(&mut self, subtype: Subtype, now: Instant) {
        let stale = now.duration_since(self.changed) >= self.stale();
        if (self.reader.is_some() && !stale) || now < self.retry {
            return;
        }
        self.retry = now + RETRY_EVERY;
        if let Some(config) = registry::config(&self.clsid) {
            if config.geometry == self.geometry && config.section != self.section {
                self.drop_reader();
                self.section = config.section;
            }
        }
        if self.reader.is_none() {
            self.reader = Reader::open(&self.section)
                .ok()
                .filter(|r| r.size() == (self.geometry.width, self.geometry.height));
            self.changed = now;
            self.seen = 0;
        }
        if let (Some(reader), None) = (self.reader.as_ref(), self.seat.as_ref()) {
            self.seat = reader.claim(subtype);
        }
    }

    fn drop_reader(&mut self) {
        if let (Some(reader), Some(seat)) = (self.reader.as_ref(), self.seat.take()) {
            reader.release(seat);
        }
        self.reader = None;
    }

    /// Stamp the seat: this app pulled another frame. A seat the daemon freed (the app
    /// stalled) is claimed again.
    fn beat(&mut self, subtype: Subtype) {
        let Some(reader) = self.reader.as_ref() else {
            return;
        };
        let held = self.seat.as_ref().is_some_and(|seat| reader.beat(seat));
        if !held {
            self.seat = reader.claim(subtype);
            if let Some(seat) = self.seat.as_ref() {
                reader.beat(seat);
            }
        }
    }

    /// Fill `out` with the newest frame in `subtype`, or black while no daemon publishes.
    fn fill(&mut self, subtype: Subtype, out: &mut [u8]) {
        let now = Instant::now();
        self.connect(subtype, now);
        self.beat(subtype);
        let fresh = match self
            .reader
            .as_ref()
            .and_then(|r| r.read_into(&mut self.yuy2))
        {
            Some(published) if published != self.seen => {
                self.seen = published;
                self.changed = now;
                true
            }
            // The copy is the daemon's last frame, still the truth until it goes stale.
            Some(_) => now.duration_since(self.changed) < self.stale(),
            None => false,
        };
        if fresh {
            format::convert(&self.yuy2, self.geometry, subtype, out);
        } else {
            format::black(subtype, out);
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.drop_reader();
    }
}

/// What the streaming thread carries across.
struct Push {
    input: IMemInputPin,
    allocator: IMemAllocator,
    subtype: Subtype,
    source: Source,
}
// The interfaces are free-threaded (see `PinState`).
unsafe impl Send for Push {}

impl Push {
    fn run(mut self, state: &Arc<PinState>) {
        let started = Instant::now();
        let fps = state.geometry().fps.max(1) as u64;
        let mut n = 0u64;
        while !state.stop.load(Ordering::Acquire) {
            let frame = state.frames.load(Ordering::Relaxed);
            if unsafe { self.push_one(state.geometry(), frame) }.is_err() {
                break;
            }
            state.frames.store(frame + 1, Ordering::Relaxed);
            n += 1;
            let due = Duration::from_nanos(n * 1_000_000_000 / fps);
            if let Some(nap) = due.checked_sub(started.elapsed()) {
                std::thread::sleep(nap);
            }
        }
    }

    unsafe fn push_one(&mut self, g: Geometry, frame: u64) -> Result<()> {
        let mut sample = None;
        self.allocator.GetBuffer(&mut sample, None, None, 0)?;
        let sample = sample.ok_or_else(|| Error::from(E_FAIL))?;
        let bytes = g.image_bytes(self.subtype);
        if (sample.GetSize() as usize) < bytes {
            return Err(E_FAIL.into());
        }
        let buf = std::slice::from_raw_parts_mut(sample.GetPointer()?, bytes);
        self.source.fill(self.subtype, buf);
        sample.SetActualDataLength(bytes as i32)?;
        let start = frame as i64 * g.frame_duration();
        let stop = start + g.frame_duration();
        sample.SetTime(Some(&start), Some(&stop))?;
        sample.SetSyncPoint(true)?;
        self.input.Receive(&sample)
    }
}

#[implement(IPin, IAMStreamConfig, IKsPropertySet, IQualityControl)]
struct OutPin(Arc<PinState>, Alive);

impl OutPin_Impl {
    /// Offer the peer one type, and set up the allocator for it.
    unsafe fn try_connect(
        &self,
        peer: &IPin,
        me: &IPin,
        subtype: Subtype,
    ) -> Result<(IMemInputPin, IMemAllocator)> {
        let g = self.0.geometry();
        let mut mt = format::blank();
        format::fill(&mut mt, subtype, g)?;
        let outcome = (|| -> Result<(IMemInputPin, IMemAllocator)> {
            peer.ReceiveConnection(me, &mt)?;
            let input: IMemInputPin = match peer.cast() {
                Ok(input) => input,
                Err(e) => {
                    let _ = peer.Disconnect();
                    return Err(e);
                }
            };
            let allocator = match input.GetAllocator() {
                Ok(allocator) => allocator,
                Err(_) => CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER)?,
            };
            let request = ALLOCATOR_PROPERTIES {
                cBuffers: 2,
                cbBuffer: g.image_bytes(subtype) as i32,
                cbAlign: 1,
                cbPrefix: 0,
            };
            allocator.SetProperties(&request)?;
            input.NotifyAllocator(&allocator, FALSE)?;
            Ok((input, allocator))
        })();
        format::free_format(&mut mt);
        outcome
    }
}

impl IPin_Impl for OutPin_Impl {
    fn Connect(&self, preceivepin: Option<&IPin>, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        let peer = preceivepin.ok_or_else(|| Error::from(E_POINTER))?;
        let mut candidates = unsafe { format::matches(pmt, self.0.geometry()) };
        if candidates.is_empty() {
            return Err(VFW_E_INVALIDMEDIATYPE.into());
        }
        {
            let inner = self.0.lock();
            if inner.peer.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
            if let Some(preferred) = inner.preferred {
                candidates.retain(|s| *s == preferred);
            }
        }
        let me = self.0.me().ok_or_else(|| Error::from(E_FAIL))?;
        // The lock is not held while the peer is asked: its `ReceiveConnection` may call
        // back into this pin (`ConnectionMediaType`, `QueryPinInfo`), and the graph
        // serializes connections itself.
        for subtype in candidates {
            if let Ok((input, allocator)) = unsafe { self.try_connect(peer, &me, subtype) } {
                let mut inner = self.0.lock();
                inner.peer = Some(peer.clone());
                inner.input = Some(input);
                inner.allocator = Some(allocator);
                inner.subtype = Some(subtype);
                return Ok(());
            }
        }
        Err(VFW_E_NO_ACCEPTABLE_TYPES.into())
    }

    fn ReceiveConnection(
        &self,
        _pconnector: Option<&IPin>,
        _pmt: *const AM_MEDIA_TYPE,
    ) -> Result<()> {
        // An output pin is never the receiving end.
        Err(E_UNEXPECTED.into())
    }

    fn Disconnect(&self) -> Result<()> {
        self.0.halt();
        let mut inner = self.0.lock();
        if inner.peer.is_none() {
            return Err(S_FALSE.into());
        }
        inner.peer = None;
        inner.input = None;
        inner.allocator = None;
        inner.subtype = None;
        Ok(())
    }

    fn ConnectedTo(&self) -> Result<IPin> {
        self.0
            .lock()
            .peer
            .clone()
            .ok_or_else(|| Error::from(VFW_E_NOT_CONNECTED))
    }

    fn ConnectionMediaType(&self, pmt: *mut AM_MEDIA_TYPE) -> Result<()> {
        if pmt.is_null() {
            return Err(E_POINTER.into());
        }
        let subtype = self
            .0
            .lock()
            .subtype
            .ok_or_else(|| Error::from(VFW_E_NOT_CONNECTED))?;
        unsafe { format::fill(&mut *pmt, subtype, self.0.geometry()) }
    }

    fn QueryPinInfo(&self, pinfo: *mut PIN_INFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            (*pinfo).pFilter = ManuallyDrop::new(self.0.owner());
            (*pinfo).dir = PINDIR_OUTPUT;
            (*pinfo).achName = fixed_name(PIN_NAME);
        }
        Ok(())
    }

    fn QueryDirection(&self) -> Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }

    fn QueryId(&self) -> Result<PWSTR> {
        task_wide(PIN_NAME)
    }

    fn QueryAccept(&self, pmt: *const AM_MEDIA_TYPE) -> HRESULT {
        if pmt.is_null() || unsafe { format::matches(pmt, self.0.geometry()) }.is_empty() {
            S_FALSE
        } else {
            S_OK
        }
    }

    fn EnumMediaTypes(&self) -> Result<IEnumMediaTypes> {
        Ok(EnumTypes {
            geometry: self.0.geometry(),
            index: Mutex::new(0),
            _alive: Alive::new(),
        }
        .into())
    }

    fn QueryInternalConnections(&self, _appin: *mut Option<IPin>, _npin: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EndOfStream(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn BeginFlush(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn EndFlush(&self) -> Result<()> {
        Err(E_UNEXPECTED.into())
    }

    fn NewSegment(&self, _tstart: i64, _tstop: i64, _drate: f64) -> Result<()> {
        Ok(())
    }
}

impl IAMStreamConfig_Impl for OutPin_Impl {
    /// Choose the type the next connection uses, as ffmpeg's `-pixel_format` does before it
    /// connects. A null type clears the choice. Changing the type of a live connection
    /// would need a reconnect, which is refused instead.
    fn SetFormat(&self, pmt: *const AM_MEDIA_TYPE) -> Result<()> {
        let mut inner = self.0.lock();
        if pmt.is_null() {
            inner.preferred = None;
            return Ok(());
        }
        let subtype = *unsafe { format::matches(pmt, self.0.geometry()) }
            .first()
            .ok_or_else(|| Error::from(VFW_E_INVALIDMEDIATYPE))?;
        if inner.subtype.is_some_and(|connected| connected != subtype) {
            return Err(VFW_E_WRONG_STATE.into());
        }
        inner.preferred = Some(subtype);
        Ok(())
    }

    fn GetFormat(&self) -> Result<*mut AM_MEDIA_TYPE> {
        let subtype = {
            let inner = self.0.lock();
            inner.subtype.or(inner.preferred).unwrap_or(Subtype::Yuy2)
        };
        let mt = unsafe { format::alloc_media_type(subtype, self.0.geometry()) };
        if mt.is_null() {
            return Err(E_FAIL.into());
        }
        Ok(mt)
    }

    fn GetNumberOfCapabilities(&self, picount: *mut i32, pisize: *mut i32) -> Result<()> {
        if picount.is_null() || pisize.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *picount = Subtype::ALL.len() as i32;
            *pisize = std::mem::size_of::<VIDEO_STREAM_CONFIG_CAPS>() as i32;
        }
        Ok(())
    }

    fn GetStreamCaps(
        &self,
        iindex: i32,
        ppmt: *mut *mut AM_MEDIA_TYPE,
        pscc: *mut u8,
    ) -> Result<()> {
        let subtype = *usize::try_from(iindex)
            .ok()
            .and_then(|i| Subtype::ALL.get(i))
            .ok_or_else(|| Error::from(S_FALSE))?;
        if ppmt.is_null() || pscc.is_null() {
            return Err(E_POINTER.into());
        }
        let g = self.0.geometry();
        unsafe {
            let mt = format::alloc_media_type(subtype, g);
            if mt.is_null() {
                return Err(E_FAIL.into());
            }
            *ppmt = mt;
            // One size and one rate, so every minimum is its maximum.
            let caps = pscc as *mut VIDEO_STREAM_CONFIG_CAPS;
            std::ptr::write_bytes(caps, 0, 1);
            let size = SIZE {
                cx: g.width as i32,
                cy: g.height as i32,
            };
            let bits =
                (g.image_bytes(subtype) as u64 * 8 * g.fps as u64).min(i32::MAX as u64) as i32;
            (*caps).guid = FORMAT_VideoInfo;
            (*caps).InputSize = size;
            (*caps).MinCroppingSize = size;
            (*caps).MaxCroppingSize = size;
            (*caps).CropGranularityX = 1;
            (*caps).CropGranularityY = 1;
            (*caps).MinOutputSize = size;
            (*caps).MaxOutputSize = size;
            (*caps).OutputGranularityX = 1;
            (*caps).OutputGranularityY = 1;
            (*caps).MinFrameInterval = g.frame_duration();
            (*caps).MaxFrameInterval = g.frame_duration();
            (*caps).MinBitsPerSecond = bits;
            (*caps).MaxBitsPerSecond = bits;
        }
        Ok(())
    }
}

impl IKsPropertySet_Impl for OutPin_Impl {
    fn Set(
        &self,
        _set: *const GUID,
        _id: u32,
        _inst: *const c_void,
        _inst_len: u32,
        _data: *const c_void,
        _data_len: u32,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    /// The pin category, which is how a graph builder tells a capture pin from a preview
    /// pin. Nothing else is offered.
    fn Get(
        &self,
        set: *const GUID,
        id: u32,
        _inst: *const c_void,
        _inst_len: u32,
        data: *mut c_void,
        data_len: u32,
        returned: *mut u32,
    ) -> Result<()> {
        unsafe {
            if set.is_null() || *set != AMPROPSETID_Pin || id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
                return Err(E_NOTIMPL.into());
            }
            if !returned.is_null() {
                *returned = std::mem::size_of::<GUID>() as u32;
            }
            if data.is_null() {
                return Ok(());
            }
            if (data_len as usize) < std::mem::size_of::<GUID>() {
                return Err(E_INVALIDARG.into());
            }
            std::ptr::write_unaligned(data as *mut GUID, PIN_CATEGORY_CAPTURE);
        }
        Ok(())
    }

    fn QuerySupported(&self, set: *const GUID, id: u32) -> Result<u32> {
        unsafe {
            if set.is_null() || *set != AMPROPSETID_Pin || id != AMPROPERTY_PIN_CATEGORY.0 as u32 {
                return Err(E_NOTIMPL.into());
            }
        }
        Ok(KSPROPERTY_SUPPORT_GET)
    }
}

impl IQualityControl_Impl for OutPin_Impl {
    fn Notify(&self, _pself: Option<&IBaseFilter>, _q: &Quality) -> Result<()> {
        Ok(())
    }

    fn SetSink(&self, _piqc: Option<&IQualityControl>) -> Result<()> {
        Ok(())
    }
}

#[implement(IBaseFilter)]
struct CamFilter {
    pin: IPin,
    state: Arc<PinState>,
    _alive: Alive,
}

impl IPersist_Impl for CamFilter_Impl {
    fn GetClassID(&self) -> Result<GUID> {
        Ok(self.state.clsid)
    }
}

impl IMediaFilter_Impl for CamFilter_Impl {
    fn Stop(&self) -> Result<()> {
        self.state.halt();
        self.state.lock().state = State_Stopped;
        Ok(())
    }

    fn Pause(&self) -> Result<()> {
        // A live source pushes while paused too: an app that only previews never runs the
        // graph, and would show a still frame of nothing.
        self.state.start()?;
        self.state.lock().state = State_Paused;
        Ok(())
    }

    fn Run(&self, _tstart: i64) -> Result<()> {
        self.state.start()?;
        self.state.lock().state = State_Running;
        Ok(())
    }

    fn GetState(&self, _timeout: u32) -> Result<FILTER_STATE> {
        Ok(self.state.lock().state)
    }

    fn SetSyncSource(&self, _pclock: Option<&IReferenceClock>) -> Result<()> {
        Ok(())
    }

    fn GetSyncSource(&self) -> Result<IReferenceClock> {
        Err(E_FAIL.into())
    }
}

impl IBaseFilter_Impl for CamFilter_Impl {
    fn EnumPins(&self) -> Result<IEnumPins> {
        Ok(EnumPins {
            pin: self.pin.clone(),
            index: Mutex::new(0),
            _alive: Alive::new(),
        }
        .into())
    }

    fn FindPin(&self, id: &PCWSTR) -> Result<IPin> {
        if unsafe { id.to_string() }.unwrap_or_default() == PIN_NAME {
            Ok(self.pin.clone())
        } else {
            Err(E_FAIL.into())
        }
    }

    fn QueryFilterInfo(&self, pinfo: *mut FILTER_INFO) -> Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let raw = self.state.graph.load(Ordering::Acquire);
        unsafe {
            (*pinfo).achName = fixed_name(&self.state.config.name);
            (*pinfo).pGraph = ManuallyDrop::new(IFilterGraph::from_raw_borrowed(&raw).cloned());
        }
        Ok(())
    }

    fn JoinFilterGraph(&self, pgraph: Option<&IFilterGraph>, _pname: &PCWSTR) -> Result<()> {
        // Not counted: the graph holds this filter, so holding it back would leak both.
        let raw = pgraph.map_or(std::ptr::null_mut(), |g| g.as_raw());
        self.state.graph.store(raw, Ordering::Release);
        Ok(())
    }

    fn QueryVendorInfo(&self) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumPins)]
struct EnumPins {
    pin: IPin,
    index: Mutex<u32>,
    _alive: Alive,
}

impl IEnumPins_Impl for EnumPins_Impl {
    fn Next(&self, cpins: u32, pppins: *mut Option<IPin>, pcfetched: *mut u32) -> HRESULT {
        if pppins.is_null() {
            return E_POINTER;
        }
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let mut fetched = 0u32;
        unsafe {
            while fetched < cpins && *index == 0 {
                std::ptr::write(pppins.add(fetched as usize), Some(self.pin.clone()));
                *index += 1;
                fetched += 1;
            }
            if !pcfetched.is_null() {
                *pcfetched = fetched;
            }
        }
        if fetched == cpins {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, cpins: u32) -> Result<()> {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        *index = index.saturating_add(cpins);
        if *index > 1 {
            *index = 1;
            return Err(S_FALSE.into());
        }
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        *self.index.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumPins> {
        let index = *self.index.lock().unwrap_or_else(|e| e.into_inner());
        Ok(EnumPins {
            pin: self.pin.clone(),
            index: Mutex::new(index),
            _alive: Alive::new(),
        }
        .into())
    }
}

#[implement(IEnumMediaTypes)]
struct EnumTypes {
    geometry: Geometry,
    index: Mutex<u32>,
    _alive: Alive,
}

impl IEnumMediaTypes_Impl for EnumTypes_Impl {
    fn Next(&self, count: u32, types: *mut *mut AM_MEDIA_TYPE, pcfetched: *mut u32) -> HRESULT {
        if types.is_null() {
            return E_POINTER;
        }
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let mut fetched = 0u32;
        unsafe {
            while fetched < count {
                let Some(subtype) = Subtype::ALL.get(*index as usize) else {
                    break;
                };
                let mt = format::alloc_media_type(*subtype, self.geometry);
                if mt.is_null() {
                    return E_FAIL;
                }
                std::ptr::write(types.add(fetched as usize), mt);
                *index += 1;
                fetched += 1;
            }
            if !pcfetched.is_null() {
                *pcfetched = fetched;
            }
        }
        if fetched == count {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, count: u32) -> Result<()> {
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        *index = index.saturating_add(count);
        let total = Subtype::ALL.len() as u32;
        if *index > total {
            *index = total;
            return Err(S_FALSE.into());
        }
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        *self.index.lock().unwrap_or_else(|e| e.into_inner()) = 0;
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumMediaTypes> {
        let index = *self.index.lock().unwrap_or_else(|e| e.into_inner());
        Ok(EnumTypes {
            geometry: self.geometry,
            index: Mutex::new(index),
            _alive: Alive::new(),
        }
        .into())
    }
}

/// The class factory for one camera's CLSID, from `DllGetClassObject`.
#[implement(IClassFactory)]
pub(crate) struct Factory {
    pub(crate) clsid: GUID,
    pub(crate) _alive: Alive,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Option<&windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if punkouter.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        // Read now, not when the factory was made: the camera may have been unplugged since.
        let config =
            registry::config(&self.clsid).ok_or_else(|| Error::from(CLASS_E_CLASSNOTAVAILABLE))?;
        let filter = create(self.clsid, config);
        unsafe { filter.query(riid, ppvobject).ok() }
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        crate::lock_server(flock.as_bool());
        Ok(())
    }
}

/// Build a filter and the pin it owns, then close the two back-pointers. They are set after
/// construction because each object needs the other's finished interface.
pub fn create(clsid: GUID, config: Config) -> IBaseFilter {
    let state = Arc::new(PinState {
        clsid,
        config,
        me: AtomicPtr::new(std::ptr::null_mut()),
        owner: AtomicPtr::new(std::ptr::null_mut()),
        graph: AtomicPtr::new(std::ptr::null_mut()),
        frames: AtomicU64::new(0),
        stop: AtomicBool::new(false),
        inner: Mutex::new(Inner {
            peer: None,
            input: None,
            allocator: None,
            subtype: None,
            preferred: None,
            thread: None,
            state: State_Stopped,
        }),
    });
    let pin: IPin = OutPin(state.clone(), Alive::new()).into();
    state.me.store(pin.as_raw(), Ordering::Release);
    let filter: IBaseFilter = CamFilter {
        pin,
        state: state.clone(),
        _alive: Alive::new(),
    }
    .into();
    state.owner.store(filter.as_raw(), Ordering::Release);
    filter
}

fn fixed_name(name: &str) -> [u16; 128] {
    let mut buf = [0u16; 128];
    for (slot, ch) in buf.iter_mut().zip(name.encode_utf16()).take(127) {
        *slot = ch;
    }
    buf
}

fn task_wide(text: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let out = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if out.is_null() {
            return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), out, wide.len());
        Ok(PWSTR(out))
    }
}
