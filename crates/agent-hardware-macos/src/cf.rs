//! The few CoreFoundation and IOKit calls the backends make, declared by hand: strings,
//! numbers, data and dictionaries to hand to CoreAudio, and one registry search to tell which
//! disk image a disk is.

#![allow(non_upper_case_globals, non_camel_case_types)]

use std::ffi::{c_char, c_void, CStr, CString};

pub type CFTypeRef = *const c_void;
pub type CFStringRef = *const c_void;
pub type CFDataRef = *const c_void;
pub type CFDictionaryRef = *const c_void;
pub type CFNumberRef = *const c_void;
pub type CFAllocatorRef = *const c_void;
pub type CFIndex = isize;
pub type CFTypeID = usize;
pub type Boolean = u8;

const kCFStringEncodingUTF8: u32 = 0x0800_0100;
const kCFNumberFloat64Type: CFIndex = 6;
const kCFNumberSInt64Type: CFIndex = 4;

#[repr(C)]
pub struct CFDictionaryCallBacks {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CFDictionaryCallBacks;
    static kCFTypeDictionaryValueCallBacks: CFDictionaryCallBacks;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFBooleanGetValue(b: CFTypeRef) -> Boolean;
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFDataGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        len: CFIndex,
        encoding: u32,
        external: Boolean,
    ) -> CFStringRef;
    fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(len: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        s: CFStringRef,
        buf: *mut c_char,
        size: CFIndex,
        encoding: u32,
    ) -> Boolean;
    fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, len: CFIndex) -> CFDataRef;
    fn CFDataGetLength(d: CFDataRef) -> CFIndex;
    fn CFDataGetBytePtr(d: CFDataRef) -> *const u8;
    fn CFNumberGetValue(n: CFNumberRef, kind: CFIndex, value: *mut c_void) -> Boolean;
    fn CFNumberCreate(alloc: CFAllocatorRef, kind: CFIndex, value: *const c_void) -> CFNumberRef;
    fn CFDictionaryCreate(
        alloc: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: CFIndex,
        key_callbacks: *const CFDictionaryCallBacks,
        value_callbacks: *const CFDictionaryCallBacks,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(d: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
}

/// An owned CoreFoundation object, released when dropped.
pub struct Owned(CFTypeRef);

// SAFETY: CoreFoundation's immutable objects (all this module makes) are thread-safe.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: an object this wrapper owns one reference to.
        unsafe { CFRelease(self.0) }
    }
}

impl Owned {
    /// Take ownership of a +1 reference; `None` for null.
    ///
    /// # Safety
    /// `cf` is null or a CoreFoundation object the caller owns a reference to.
    pub unsafe fn from_create(cf: CFTypeRef) -> Option<Owned> {
        (!cf.is_null()).then(|| Owned(cf))
    }

    /// Retain a borrowed reference; `None` for null.
    ///
    /// # Safety
    /// `cf` is null or a live CoreFoundation object.
    pub unsafe fn from_get(cf: CFTypeRef) -> Option<Owned> {
        (!cf.is_null()).then(|| Owned(CFRetain(cf)))
    }

    pub fn as_ptr(&self) -> CFTypeRef {
        self.0
    }

    pub fn string(s: &str) -> Owned {
        // SAFETY: bytes of the length given; CFStringCreateWithBytes copies them.
        unsafe {
            Owned::from_create(CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                kCFStringEncodingUTF8,
                0,
            ))
        }
        .expect("CFStringCreateWithBytes failed on UTF-8")
    }

    pub fn data(bytes: &[u8]) -> Owned {
        // SAFETY: bytes of the length given; CFDataCreate copies them.
        unsafe {
            Owned::from_create(CFDataCreate(
                std::ptr::null(),
                bytes.as_ptr(),
                bytes.len() as CFIndex,
            ))
        }
        .expect("CFDataCreate failed")
    }

    pub fn int(n: i64) -> Owned {
        // SAFETY: a pointer to an i64, of the type named; CFNumberCreate copies it.
        unsafe {
            Owned::from_create(CFNumberCreate(
                std::ptr::null(),
                kCFNumberSInt64Type,
                (&n as *const i64).cast(),
            ))
        }
        .expect("CFNumberCreate failed")
    }

    pub fn boolean(b: bool) -> Owned {
        // SAFETY: the two CFBoolean constants live forever; from_get retains one.
        unsafe { Owned::from_get(if b { kCFBooleanTrue } else { kCFBooleanFalse }) }
            .expect("kCFBoolean constants are never null")
    }

    /// A dictionary of string keys.
    pub fn dictionary(pairs: &[(&str, &Owned)]) -> Owned {
        let keys: Vec<Owned> = pairs.iter().map(|(k, _)| Owned::string(k)).collect();
        let pairs: Vec<(&Owned, &Owned)> =
            keys.iter().zip(pairs).map(|(k, (_, v))| (k, *v)).collect();
        Owned::dictionary_of(&pairs)
    }

    /// A dictionary of any keys, such as a framework's exported key constants, whose values
    /// need not be their names.
    pub fn dictionary_of(pairs: &[(&Owned, &Owned)]) -> Owned {
        let key_ptrs: Vec<CFTypeRef> = pairs.iter().map(|(k, _)| k.as_ptr()).collect();
        let values: Vec<CFTypeRef> = pairs.iter().map(|(_, v)| v.as_ptr()).collect();
        // SAFETY: two arrays of `count` live objects; the CFType callbacks retain them.
        unsafe {
            Owned::from_create(CFDictionaryCreate(
                std::ptr::null(),
                key_ptrs.as_ptr(),
                values.as_ptr(),
                pairs.len() as CFIndex,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            ))
        }
        .expect("CFDictionaryCreate failed")
    }

    fn is(&self, id: CFTypeID) -> bool {
        // SAFETY: a live object.
        unsafe { CFGetTypeID(self.0) == id }
    }

    /// The string, if this is one.
    pub fn to_string(&self) -> Option<String> {
        // SAFETY: type ids have no preconditions.
        if !self.is(unsafe { CFStringGetTypeID() }) {
            return None;
        }
        // SAFETY: a CFString; the buffer is as long as UTF-8 can need, NUL included.
        unsafe {
            let size =
                CFStringGetMaximumSizeForEncoding(CFStringGetLength(self.0), kCFStringEncodingUTF8)
                    + 1;
            let mut buf = vec![0 as c_char; size as usize];
            (CFStringGetCString(self.0, buf.as_mut_ptr(), size, kCFStringEncodingUTF8) != 0)
                .then(|| CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
        }
    }

    /// The bytes, if this is a CFData.
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        // SAFETY: type ids have no preconditions.
        if !self.is(unsafe { CFDataGetTypeID() }) {
            return None;
        }
        // SAFETY: a CFData's pointer and length describe its bytes.
        unsafe {
            let len = CFDataGetLength(self.0) as usize;
            let ptr = CFDataGetBytePtr(self.0);
            Some(if len == 0 || ptr.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(ptr, len).to_vec()
            })
        }
    }

    /// The value, if this is a CFBoolean.
    pub fn to_bool(&self) -> Option<bool> {
        // SAFETY: type ids have no preconditions; a CFBoolean has a value.
        unsafe {
            self.is(CFBooleanGetTypeID())
                .then(|| CFBooleanGetValue(self.0) != 0)
        }
    }

    /// The number, if this is a CFNumber.
    pub fn to_f64(&self) -> Option<f64> {
        // SAFETY: type ids have no preconditions.
        if !self.is(unsafe { CFNumberGetTypeID() }) {
            return None;
        }
        let mut v = 0f64;
        // SAFETY: a CFNumber converted into an f64.
        unsafe { CFNumberGetValue(self.0, kCFNumberFloat64Type, (&mut v as *mut f64).cast()) };
        Some(v)
    }

    /// A dictionary's value for a string key, if this is a dictionary that has it.
    pub fn get(&self, key: &str) -> Option<Owned> {
        // SAFETY: type ids have no preconditions.
        if !self.is(unsafe { CFDictionaryGetTypeID() }) {
            return None;
        }
        let k = Owned::string(key);
        // SAFETY: a dictionary and a string key; the value is borrowed, then retained.
        unsafe { Owned::from_get(CFDictionaryGetValue(self.0, k.as_ptr())) }
    }
}

// ---- IOKit: the registry ----

type io_object_t = u32;
type mach_port_t = u32;
const kIORegistryIterateRecursively: u32 = 1;
const kIORegistryIterateParents: u32 = 2;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOBSDNameMatching(main: mach_port_t, options: u32, name: *const c_char) -> CFDictionaryRef;
    fn IOServiceGetMatchingService(main: mach_port_t, matching: CFDictionaryRef) -> io_object_t;
    fn IORegistryEntrySearchCFProperty(
        entry: io_object_t,
        plane: *const c_char,
        key: CFStringRef,
        alloc: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
    fn IOObjectRelease(object: io_object_t) -> i32;
}

/// Whether macOS's HID event system has opened the event service of the HID device with this
/// serial number: until then the device's input reaches no app (IOHIDEventService's
/// `HIDEventServiceProperties` gains `DeviceOpenedByEventSystem` when it does).
pub fn hid_event_service_open(serial: &str) -> bool {
    let matching = Owned::dictionary(&[
        ("IOProviderClass", &Owned::string("IOHIDEventService")),
        (
            "IOPropertyMatch",
            &Owned::dictionary(&[("SerialNumber", &Owned::string(serial))]),
        ),
    ]);
    // SAFETY: IOServiceGetMatchingService consumes one reference to the matching dictionary,
    // given up here; the service found is +1 and released; the property copy is +1.
    unsafe {
        let raw = matching.as_ptr();
        std::mem::forget(matching);
        let service = IOServiceGetMatchingService(0, raw);
        if service == 0 {
            return false;
        }
        let k = Owned::string("HIDEventServiceProperties");
        let found = IORegistryEntrySearchCFProperty(
            service,
            c"IOService".as_ptr(),
            k.as_ptr(),
            std::ptr::null(),
            0,
        );
        IOObjectRelease(service);
        Owned::from_create(found)
            .and_then(|p| p.get("DeviceOpenedByEventSystem"))
            .and_then(|v| v.to_bool().or(v.to_f64().map(|n| n != 0.0)))
            .unwrap_or(false)
    }
}

/// The DriverKit Ethernet interface whose MAC address is `mac`, if there is one, with its BSD
/// name (`en7`), its `IOUserNetworkEthernet` service's `IOInterfaceName`, once macOS has named
/// it. The I/O Registry, not getifaddrs, since macOS hands an ordinary process
/// 02:00:00:00:00:00 for every link-layer address there.
pub fn user_ethernet(mac: &[u8; 6]) -> Option<Option<String>> {
    let matching = Owned::dictionary(&[
        ("IOProviderClass", &Owned::string("IOUserNetworkEthernet")),
        (
            "IOPropertyMatch",
            &Owned::dictionary(&[("IOMACAddress", &Owned::data(mac))]),
        ),
    ]);
    // SAFETY: IOServiceGetMatchingService consumes one reference to the matching dictionary,
    // given up here; the service found is +1 and released; the property copy is +1.
    unsafe {
        let raw = matching.as_ptr();
        std::mem::forget(matching);
        let service = IOServiceGetMatchingService(0, raw);
        if service == 0 {
            return None;
        }
        let k = Owned::string("IOInterfaceName");
        let found = IORegistryEntrySearchCFProperty(
            service,
            c"IOService".as_ptr(),
            k.as_ptr(),
            std::ptr::null(),
            0,
        );
        IOObjectRelease(service);
        Some(Owned::from_create(found).and_then(|n| n.to_string()))
    }
}

/// The whole disk (`disk6`) of the USB device with this serial number: the first BSD name
/// below its IOUSBHostDevice, which is the whole disk's IOMedia, since a partition's is a
/// child of it and the search goes depth first.
pub fn usb_disk(serial: &str) -> Option<String> {
    let matching = Owned::dictionary(&[
        ("IOProviderClass", &Owned::string("IOUSBHostDevice")),
        (
            "IOPropertyMatch",
            &Owned::dictionary(&[("USB Serial Number", &Owned::string(serial))]),
        ),
    ]);
    // SAFETY: IOServiceGetMatchingService consumes one reference to the matching dictionary,
    // given up here; the service found is +1 and released; the property copy is +1.
    unsafe {
        let raw = matching.as_ptr();
        std::mem::forget(matching);
        let service = IOServiceGetMatchingService(0, raw);
        if service == 0 {
            return None;
        }
        let k = Owned::string("BSD Name");
        let found = IORegistryEntrySearchCFProperty(
            service,
            c"IOService".as_ptr(),
            k.as_ptr(),
            std::ptr::null(),
            kIORegistryIterateRecursively,
        );
        IOObjectRelease(service);
        Owned::from_create(found).and_then(|n| n.to_string())
    }
}

/// A property of a BSD disk (`disk6`) or of the first of its ancestors that has it: what the
/// disk image driver says of the image behind it, or the block driver's statistics.
pub fn disk_property(bsd_name: &str, key: &str) -> Option<Owned> {
    let name = CString::new(bsd_name).ok()?;
    // SAFETY: IOBSDNameMatching returns a +1 dictionary that IOServiceGetMatchingService
    // consumes; the service is released after the search, whose result is +1.
    unsafe {
        let matching = IOBSDNameMatching(0, 0, name.as_ptr());
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(0, matching);
        if service == 0 {
            return None;
        }
        let k = Owned::string(key);
        let found = IORegistryEntrySearchCFProperty(
            service,
            c"IOService".as_ptr(),
            k.as_ptr(),
            std::ptr::null(),
            kIORegistryIterateRecursively | kIORegistryIterateParents,
        );
        IOObjectRelease(service);
        Owned::from_create(found)
    }
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecTaskCreateFromSelf(allocator: *const c_void) -> CFTypeRef;
    fn SecTaskCopyValueForEntitlement(
        task: CFTypeRef,
        entitlement: CFTypeRef,
        error: *mut CFTypeRef,
    ) -> CFTypeRef;
}

/// Whether this process is signed with the boolean entitlement `name`.
pub fn entitled(name: &str) -> bool {
    // SAFETY: both copies are owned and released by `Owned`; a NULL error out-parameter is
    // allowed.
    unsafe {
        let Some(task) = Owned::from_create(SecTaskCreateFromSelf(std::ptr::null())) else {
            return false;
        };
        let name = Owned::string(name);
        Owned::from_create(SecTaskCopyValueForEntitlement(
            task.as_ptr(),
            name.as_ptr(),
            std::ptr::null_mut(),
        ))
        .and_then(|v| v.to_bool())
        .unwrap_or(false)
    }
}
