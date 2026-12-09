//
//  agent-hardware's audio HAL plug-in (an AudioServerPlugIn): microphones and speakers that
//  the agent-hardware daemon adds and removes at run time, and whose sound it supplies (a
//  microphone) or receives (a speaker).
//
//  macOS has no API for a process to create a sound device of its own; a device other apps
//  list has to come from a driver loaded by coreaudiod. So this plug-in starts with no
//  devices and takes requests through custom properties (kAudioObjectPropertyCustomProperty-
//  InfoList, whose CFPropertyList values the HAL carries between processes):
//
//    on the plug-in object
//      'ahpl' set  {uid, name, input}  add a device owned by the calling process
//      'ahun' set  uid                 remove one of the caller's devices
//      'ahvr' get  version             which build of this plug-in is loaded
//    on a device (its owner only)
//      'ahmi' set  CFData of Float32   a microphone's next samples (mono, 48 kHz)
//      'ahst' get  {running, queued, starved, dropped, data}
//                                       whether anything is reading or playing, and for a
//                                       speaker everything played since the last call
//                                       (CFData of interleaved stereo Float32)
//
//  Devices die with their owner: every call from the owner counts as a sign of life, and a
//  device whose owner has been silent for kOwnerTimeoutSecs is removed, so a daemon that
//  crashed leaves nothing behind (docs/DESIGN.md, principle 7). The daemon calls 'ahst'
//  every few tens of milliseconds while a device is plugged.
//
//  Everything here runs inside coreaudiod, shared with the whole machine's audio. The IO
//  callbacks run on realtime threads: no allocation, no lock, nothing that blocks. Sound
//  crosses between them and property calls through one single-producer single-consumer ring
//  per device, and a device's slot is never reused until IO on it has long stopped.
//
//  Written against <CoreAudio/AudioServerPlugIn.h> (the AudioServerPlugIn API reference,
//  and the header's own comments on each call).
//

#include <CoreAudio/AudioServerPlugIn.h>
#include <dispatch/dispatch.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stddef.h>
#include <stdatomic.h>
#include <string.h>

// Newer SDKs spell the realtime contract of the IO callbacks CA_REALTIME_API (clang's
// `nonblocking`); older ones do not define it.
#ifndef CA_REALTIME_API
#define CA_REALTIME_API
#endif

// mach_absolute_time reads the commpage, never blocking, but the SDK does not say so; a
// nonblocking function may only call what clang can see is nonblocking.
uint64_t mach_absolute_time(void) CA_REALTIME_API;

#pragma mark - Constants

// Bumped whenever the protocol above changes, so the daemon can tell an old plug-in from
// the one it was built with and say that `agent-hardware setup` must run again.
#define kPlugInVersion          CFSTR("1")
#define kManufacturer           CFSTR("agent-hardware")
#define kMicModelUID            CFSTR("agent-hardware.microphone")
#define kSpeakerModelUID        CFSTR("agent-hardware.speaker")

#define kSelectorPlug           'ahpl'
#define kSelectorUnplug         'ahun'
#define kSelectorVersion        'ahvr'
#define kSelectorMicSamples     'ahmi'
#define kSelectorStatus         'ahst'

// One rate: 48 kHz is what the daemon's sounds are made at (agent-hardware-core's audio).
// A microphone is mono, as USB microphones are; a speaker is stereo.
#define kSampleRate             48000.0
#define kMicChannels            1
#define kSpeakerChannels        2

#define kMaxDevices             16
// Samples per ring: 2^17, 2.7 s of a microphone or 1.4 s of a speaker, far more than the
// daemon keeps queued (a microphone) or leaves undrained (a speaker) between its calls.
#define kRingSamples            131072
// The zero-timestamp period: one second of frames.
#define kPeriodFrames           48000
#define kOwnerTimeoutSecs       5
// A removed device's slot waits this long before a new device may take it, so an IO
// callback the HAL had already begun for the old one never sees the new one's ring.
#define kSlotRestSecs           2

// Object IDs. kAudioObjectPlugInObject is fixed by the API; slot i's device is
// kFirstDeviceID + 2i and its one stream the ID after it.
#define kFirstDeviceID          16
#define DeviceID(i)             ((AudioObjectID)(kFirstDeviceID + 2 * (i)))
#define StreamID(i)             ((AudioObjectID)(kFirstDeviceID + 2 * (i) + 1))

#pragma mark - State

// A single-producer single-consumer ring of samples. `head` counts samples ever written,
// `tail` samples ever read; each is stored only by its own side.
typedef struct {
    Float32         data[kRingSamples];
    _Atomic UInt64  head;
    _Atomic UInt64  tail;
} Ring;

typedef struct {
    // Read by IO callbacks, so atomic; written under gStateMutex.
    _Atomic Boolean live;
    _Atomic Boolean input;
    _Atomic UInt32  ioCount;
    // Frames a reading microphone had nothing queued for, and frames a speaker played that
    // its full ring had no room for.
    _Atomic UInt64  starved;
    _Atomic UInt64  dropped;
    // Under gStateMutex only.
    CFStringRef     uid;
    CFStringRef     name;
    pid_t           owner;
    UInt64          lastContact;    // mach_absolute_time of the owner's last call
    UInt64          freedAt;        // when it was last removed; 0 for never used
    Ring            ring;
} Slot;

static pthread_mutex_t          gStateMutex = PTHREAD_MUTEX_INITIALIZER;
static AudioServerPlugInHostRef gHost = NULL;
static UInt32                   gRefCount = 0;
static Slot                     gSlots[kMaxDevices];
static dispatch_queue_t         gQueue = NULL;
static dispatch_source_t        gReaper = NULL;
// mach_absolute_time ticks per second, and per zero-timestamp period. Set by Initialize.
static UInt64                   gTicksPerSec = 0;
static _Atomic UInt64           gTicksPerPeriod = 0;
// The clock every device shares (see GetZeroTimeStamp): the host time of period 0, and the
// periods counted since.
static _Atomic UInt64           gAnchorHostTime = 0;
static _Atomic UInt64           gAnchorPeriods = 0;

#pragma mark - Rings

static UInt32 Ring_Write(Ring* ring, const Float32* src, UInt32 count) CA_REALTIME_API
{
    UInt64 head = atomic_load_explicit(&ring->head, memory_order_relaxed);
    UInt64 tail = atomic_load_explicit(&ring->tail, memory_order_acquire);
    UInt64 room = kRingSamples - (head - tail);
    UInt32 n = count < room ? count : (UInt32)room;
    for (UInt32 i = 0; i < n; i++) ring->data[(head + i) % kRingSamples] = src[i];
    atomic_store_explicit(&ring->head, head + n, memory_order_release);
    return n;
}

static UInt32 Ring_Read(Ring* ring, Float32* dst, UInt32 count) CA_REALTIME_API
{
    UInt64 tail = atomic_load_explicit(&ring->tail, memory_order_relaxed);
    UInt64 head = atomic_load_explicit(&ring->head, memory_order_acquire);
    UInt64 queued = head - tail;
    UInt32 n = count < queued ? count : (UInt32)queued;
    for (UInt32 i = 0; i < n; i++) dst[i] = ring->data[(tail + i) % kRingSamples];
    atomic_store_explicit(&ring->tail, tail + n, memory_order_release);
    return n;
}

static UInt64 Ring_Queued(Ring* ring)
{
    return atomic_load_explicit(&ring->head, memory_order_acquire)
         - atomic_load_explicit(&ring->tail, memory_order_acquire);
}

#pragma mark - Helpers

/// The slot a device or stream ID belongs to, or -1. `live` slots only: a removed device's
/// ID is someone else's question now.
static int SlotOf(AudioObjectID inObjectID, Boolean* outIsStream)
{
    if (inObjectID < kFirstDeviceID) return -1;
    UInt32 i = (inObjectID - kFirstDeviceID) / 2;
    if (i >= kMaxDevices || !atomic_load(&gSlots[i].live)) return -1;
    if (outIsStream) *outIsStream = ((inObjectID - kFirstDeviceID) % 2) == 1;
    return (int)i;
}

/// The slot of a device ID, for the IO calls; -1 for anything else.
static int DeviceSlot(AudioObjectID inObjectID) CA_REALTIME_API
{
    if (inObjectID < kFirstDeviceID || ((inObjectID - kFirstDeviceID) % 2) != 0) return -1;
    UInt32 i = (inObjectID - kFirstDeviceID) / 2;
    if (i >= kMaxDevices || !atomic_load_explicit(&gSlots[i].live, memory_order_acquire)) return -1;
    return (int)i;
}

static UInt32 ChannelsOf(int slot)
{
    return atomic_load(&gSlots[slot].input) ? kMicChannels : kSpeakerChannels;
}

static AudioObjectPropertyScope ScopeOf(int slot)
{
    return atomic_load(&gSlots[slot].input) ? kAudioObjectPropertyScopeInput : kAudioObjectPropertyScopeOutput;
}

/// Streams a device has in `inScope`: its one stream, in its own scope and the global one.
static UInt32 StreamCount(int slot, AudioObjectPropertyScope inScope)
{
    return (inScope == kAudioObjectPropertyScopeGlobal || inScope == ScopeOf(slot)) ? 1 : 0;
}

static void FillFormat(UInt32 channels, AudioStreamBasicDescription* out)
{
    memset(out, 0, sizeof(*out));
    out->mSampleRate       = kSampleRate;
    out->mFormatID         = kAudioFormatLinearPCM;
    out->mFormatFlags      = kAudioFormatFlagIsFloat | kAudioFormatFlagsNativeEndian | kAudioFormatFlagIsPacked;
    out->mBytesPerPacket   = channels * sizeof(Float32);
    out->mFramesPerPacket  = 1;
    out->mBytesPerFrame    = channels * sizeof(Float32);
    out->mChannelsPerFrame = channels;
    out->mBitsPerChannel   = 32;
}

static UInt32 LiveDevices(AudioObjectID* outIDs)
{
    UInt32 n = 0;
    for (UInt32 i = 0; i < kMaxDevices; i++) {
        if (atomic_load(&gSlots[i].live)) outIDs[n++] = DeviceID(i);
    }
    return n;
}

static void WriteObjectIDs(const AudioObjectID* ids, UInt32 count, UInt32 inDataSize, void* outData, UInt32* outDataSize)
{
    UInt32 room = inDataSize / (UInt32)sizeof(AudioObjectID);
    UInt32 n = count < room ? count : room;
    memcpy(outData, ids, n * sizeof(AudioObjectID));
    *outDataSize = n * (UInt32)sizeof(AudioObjectID);
}

static Boolean IsListProperty(AudioObjectPropertySelector inSelector)
{
    switch (inSelector) {
        case kAudioObjectPropertyOwnedObjects:
        case kAudioObjectPropertyControlList:
        case kAudioObjectPropertyCustomPropertyInfoList:
        case kAudioPlugInPropertyDeviceList:
        case kAudioPlugInPropertyBoxList:
        case kAudioDevicePropertyStreams:
        case kAudioDevicePropertyRelatedDevices:
            return true;
        default:
            return false;
    }
}

/// Tell the HAL the device list changed. Off the calling thread: the HAL may call back into
/// the plug-in to read the new list, and the caller may hold gStateMutex.
static void DeviceListChanged(void)
{
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
        AudioServerPlugInHostRef host;
        pthread_mutex_lock(&gStateMutex);
        host = gHost;
        pthread_mutex_unlock(&gStateMutex);
        if (host == NULL) return;
        AudioObjectPropertyAddress changed[2] = {
            { kAudioPlugInPropertyDeviceList, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain },
            { kAudioObjectPropertyOwnedObjects, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain },
        };
        host->PropertiesChanged(host, kAudioObjectPlugInObject, 2, changed);
    });
}

/// Take a slot out of the list. Under gStateMutex.
static void FreeSlot(int i)
{
    Slot* s = &gSlots[i];
    atomic_store(&s->live, false);
    if (s->uid) CFRelease(s->uid);
    if (s->name) CFRelease(s->name);
    s->uid = NULL;
    s->name = NULL;
    s->owner = 0;
    s->freedAt = mach_absolute_time();
}

/// Remove the devices whose owner has gone quiet. On gQueue, once a second.
static void Reap(void)
{
    Boolean removed = false;
    UInt64 now = mach_absolute_time();
    pthread_mutex_lock(&gStateMutex);
    for (int i = 0; i < kMaxDevices; i++) {
        if (atomic_load(&gSlots[i].live) && now - gSlots[i].lastContact > kOwnerTimeoutSecs * gTicksPerSec) {
            FreeSlot(i);
            removed = true;
        }
    }
    pthread_mutex_unlock(&gStateMutex);
    if (removed) DeviceListChanged();
}

static Boolean CFStringOK(CFTypeRef v)
{
    return v != NULL && CFGetTypeID(v) == CFStringGetTypeID() && CFStringGetLength((CFStringRef)v) > 0;
}

/// 'ahpl': add a device for `pid`.
static OSStatus Plug(pid_t pid, CFPropertyListRef request)
{
    if (request == NULL || CFGetTypeID(request) != CFDictionaryGetTypeID()) return kAudioHardwareIllegalOperationError;
    CFDictionaryRef dict = (CFDictionaryRef)request;
    CFTypeRef uid = CFDictionaryGetValue(dict, CFSTR("uid"));
    CFTypeRef name = CFDictionaryGetValue(dict, CFSTR("name"));
    CFTypeRef input = CFDictionaryGetValue(dict, CFSTR("input"));
    if (!CFStringOK(uid) || !CFStringOK(name) || input == NULL || CFGetTypeID(input) != CFBooleanGetTypeID()) {
        return kAudioHardwareIllegalOperationError;
    }

    UInt64 now = mach_absolute_time();
    int chosen = -1;
    pthread_mutex_lock(&gStateMutex);
    for (int i = 0; i < kMaxDevices; i++) {
        Slot* s = &gSlots[i];
        if (atomic_load(&s->live)) {
            if (CFStringCompare(s->uid, (CFStringRef)uid, 0) == kCFCompareEqualTo) {
                pthread_mutex_unlock(&gStateMutex);
                return kAudioHardwareIllegalOperationError;
            }
        } else if (chosen < 0 && (s->freedAt == 0 || now - s->freedAt > kSlotRestSecs * gTicksPerSec)) {
            chosen = i;
        }
    }
    if (chosen < 0) {
        pthread_mutex_unlock(&gStateMutex);
        return kAudioHardwareIllegalOperationError;
    }
    Slot* s = &gSlots[chosen];
    s->uid = CFStringCreateCopy(NULL, (CFStringRef)uid);
    s->name = CFStringCreateCopy(NULL, (CFStringRef)name);
    s->owner = pid;
    s->lastContact = now;
    atomic_store(&s->input, CFBooleanGetValue((CFBooleanRef)input));
    atomic_store(&s->ioCount, 0);
    atomic_store(&s->starved, 0);
    atomic_store(&s->dropped, 0);
    // Whatever the slot's last device left queued is not this one's: drop it. No IO
    // callback runs on a slot that has rested, so both ends may be moved here.
    atomic_store(&s->ring.tail, atomic_load(&s->ring.head));
    atomic_store(&s->live, true);
    pthread_mutex_unlock(&gStateMutex);
    DeviceListChanged();
    return noErr;
}

/// 'ahun': remove one of `pid`'s devices.
static OSStatus Unplug(pid_t pid, CFPropertyListRef uid)
{
    if (!CFStringOK(uid)) return kAudioHardwareIllegalOperationError;
    Boolean found = false;
    pthread_mutex_lock(&gStateMutex);
    for (int i = 0; i < kMaxDevices; i++) {
        Slot* s = &gSlots[i];
        if (atomic_load(&s->live) && s->owner == pid && CFStringCompare(s->uid, (CFStringRef)uid, 0) == kCFCompareEqualTo) {
            FreeSlot(i);
            found = true;
        }
    }
    pthread_mutex_unlock(&gStateMutex);
    if (!found) return kAudioHardwareBadDeviceError;
    DeviceListChanged();
    return noErr;
}

/// Whether `pid` owns the device in `slot`, counting the call as a sign of its life.
static Boolean Owned(int slot, pid_t pid)
{
    pthread_mutex_lock(&gStateMutex);
    Boolean owns = atomic_load(&gSlots[slot].live) && gSlots[slot].owner == pid;
    if (owns) gSlots[slot].lastContact = mach_absolute_time();
    pthread_mutex_unlock(&gStateMutex);
    return owns;
}

static void SetNumber(CFMutableDictionaryRef dict, CFStringRef key, SInt64 value)
{
    CFNumberRef n = CFNumberCreate(NULL, kCFNumberSInt64Type, &value);
    if (n == NULL) return;
    CFDictionarySetValue(dict, key, n);
    CFRelease(n);
}

/// 'ahst': a device's status, and for a speaker what it played since the last call.
static CFPropertyListRef Status(int slot)
{
    Slot* s = &gSlots[slot];
    CFMutableDictionaryRef dict = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    if (dict == NULL) return NULL;
    CFDictionarySetValue(dict, CFSTR("running"), atomic_load(&s->ioCount) > 0 ? kCFBooleanTrue : kCFBooleanFalse);
    SetNumber(dict, CFSTR("starved"), (SInt64)atomic_load(&s->starved));
    SetNumber(dict, CFSTR("dropped"), (SInt64)atomic_load(&s->dropped));
    if (atomic_load(&s->input)) {
        SetNumber(dict, CFSTR("queued"), (SInt64)(Ring_Queued(&s->ring) / kMicChannels));
    } else {
        // The speaker's ring has one reader, and this is it: property calls for one device
        // are serialized by its owner, the one process allowed to make them.
        UInt64 queued = Ring_Queued(&s->ring);
        queued -= queued % kSpeakerChannels;
        CFMutableDataRef data = CFDataCreateMutable(NULL, (CFIndex)(queued * sizeof(Float32)));
        if (data != NULL) {
            CFDataSetLength(data, (CFIndex)(queued * sizeof(Float32)));
            UInt32 got = Ring_Read(&s->ring, (Float32*)CFDataGetMutableBytePtr(data), (UInt32)queued);
            CFDataSetLength(data, (CFIndex)(got * sizeof(Float32)));
            CFDictionarySetValue(dict, CFSTR("data"), data);
            CFRelease(data);
        }
    }
    return dict;
}

/// 'ahmi': queue a microphone's next samples. What does not fit is the caller's to send
/// again; it is told how much fit by the next status's `queued`.
static OSStatus MicSamples(int slot, CFPropertyListRef samples)
{
    if (!atomic_load(&gSlots[slot].input)) return kAudioHardwareIllegalOperationError;
    if (samples == NULL || CFGetTypeID(samples) != CFDataGetTypeID()) return kAudioHardwareIllegalOperationError;
    CFDataRef data = (CFDataRef)samples;
    Ring_Write(&gSlots[slot].ring, (const Float32*)CFDataGetBytePtr(data), (UInt32)(CFDataGetLength(data) / sizeof(Float32)));
    return noErr;
}

#pragma mark - Properties

// The property table lives once, in GetPropertyDataSize; HasProperty is "the size question
// had an answer", so the two cannot disagree.

static OSStatus AH_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID,
                                       const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize,
                                       const void* inQualifierData, UInt32* outDataSize)
{
    (void)inDriver; (void)inClientProcessID; (void)inQualifierDataSize; (void)inQualifierData;
    if (inAddress == NULL || outDataSize == NULL) return kAudioHardwareIllegalOperationError;

    if (inObjectID == kAudioObjectPlugInObject) {
        switch (inAddress->mSelector) {
            case kAudioObjectPropertyBaseClass:
            case kAudioObjectPropertyClass:
                *outDataSize = sizeof(AudioClassID); return noErr;
            case kAudioObjectPropertyOwner:
            case kAudioPlugInPropertyTranslateUIDToDevice:
                *outDataSize = sizeof(AudioObjectID); return noErr;
            case kAudioObjectPropertyManufacturer:
            case kAudioPlugInPropertyResourceBundle:
                *outDataSize = sizeof(CFStringRef); return noErr;
            case kAudioObjectPropertyOwnedObjects:
            case kAudioPlugInPropertyDeviceList: {
                AudioObjectID ids[kMaxDevices];
                *outDataSize = LiveDevices(ids) * sizeof(AudioObjectID); return noErr;
            }
            case kAudioPlugInPropertyBoxList:
                *outDataSize = 0; return noErr;
            case kAudioObjectPropertyCustomPropertyInfoList:
                *outDataSize = 3 * sizeof(AudioServerPlugInCustomPropertyInfo); return noErr;
            case kSelectorPlug:
            case kSelectorUnplug:
            case kSelectorVersion:
                *outDataSize = sizeof(CFPropertyListRef); return noErr;
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    Boolean isStream = false;
    int slot = SlotOf(inObjectID, &isStream);
    if (slot < 0) return kAudioHardwareBadObjectError;

    if (!isStream) {
        switch (inAddress->mSelector) {
            case kAudioObjectPropertyBaseClass:
            case kAudioObjectPropertyClass:
                *outDataSize = sizeof(AudioClassID); return noErr;
            case kAudioObjectPropertyOwner:
                *outDataSize = sizeof(AudioObjectID); return noErr;
            case kAudioObjectPropertyName:
            case kAudioObjectPropertyManufacturer:
            case kAudioDevicePropertyDeviceUID:
            case kAudioDevicePropertyModelUID:
                *outDataSize = sizeof(CFStringRef); return noErr;
            case kAudioObjectPropertyOwnedObjects:
            case kAudioDevicePropertyStreams:
                *outDataSize = StreamCount(slot, inAddress->mScope) * sizeof(AudioObjectID); return noErr;
            // No volume or mute: the level is the app's, and the sound the daemon sends is
            // what a microphone hears.
            case kAudioObjectPropertyControlList:
                *outDataSize = 0; return noErr;
            case kAudioDevicePropertyRelatedDevices:
                *outDataSize = sizeof(AudioObjectID); return noErr;
            case kAudioDevicePropertyTransportType:
            case kAudioDevicePropertyClockDomain:
            case kAudioDevicePropertyDeviceIsAlive:
            case kAudioDevicePropertyDeviceIsRunning:
            case kAudioDevicePropertyDeviceCanBeDefaultDevice:
            case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
            case kAudioDevicePropertyLatency:
            case kAudioDevicePropertySafetyOffset:
            case kAudioDevicePropertyIsHidden:
            case kAudioDevicePropertyZeroTimeStampPeriod:
                *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyNominalSampleRate:
                *outDataSize = sizeof(Float64); return noErr;
            case kAudioDevicePropertyAvailableNominalSampleRates:
                *outDataSize = sizeof(AudioValueRange); return noErr;
            case kAudioDevicePropertyPreferredChannelsForStereo:
                *outDataSize = 2 * sizeof(UInt32); return noErr;
            case kAudioDevicePropertyPreferredChannelLayout:
                *outDataSize = (UInt32)offsetof(AudioChannelLayout, mChannelDescriptions)
                             + ChannelsOf(slot) * (UInt32)sizeof(AudioChannelDescription);
                return noErr;
            case kAudioObjectPropertyCustomPropertyInfoList:
                *outDataSize = 2 * sizeof(AudioServerPlugInCustomPropertyInfo); return noErr;
            case kSelectorMicSamples:
            case kSelectorStatus:
                *outDataSize = sizeof(CFPropertyListRef); return noErr;
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    switch (inAddress->mSelector) {
        case kAudioObjectPropertyBaseClass:
        case kAudioObjectPropertyClass:
            *outDataSize = sizeof(AudioClassID); return noErr;
        case kAudioObjectPropertyOwner:
            *outDataSize = sizeof(AudioObjectID); return noErr;
        case kAudioStreamPropertyIsActive:
        case kAudioStreamPropertyDirection:
        case kAudioStreamPropertyTerminalType:
        case kAudioStreamPropertyStartingChannel:
        case kAudioStreamPropertyLatency:
            *outDataSize = sizeof(UInt32); return noErr;
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat:
            *outDataSize = sizeof(AudioStreamBasicDescription); return noErr;
        case kAudioStreamPropertyAvailableVirtualFormats:
        case kAudioStreamPropertyAvailablePhysicalFormats:
            *outDataSize = sizeof(AudioStreamRangedDescription); return noErr;
        default:
            return kAudioHardwareUnknownPropertyError;
    }
}

static Boolean AH_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID,
                              const AudioObjectPropertyAddress* inAddress)
{
    UInt32 size = 0;
    return AH_GetPropertyDataSize(inDriver, inObjectID, inClientProcessID, inAddress, 0, NULL, &size) == noErr;
}

static OSStatus AH_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID,
                                      const AudioObjectPropertyAddress* inAddress, Boolean* outIsSettable)
{
    if (inAddress == NULL || outIsSettable == NULL) return kAudioHardwareIllegalOperationError;
    UInt32 size = 0;
    OSStatus known = AH_GetPropertyDataSize(inDriver, inObjectID, inClientProcessID, inAddress, 0, NULL, &size);
    if (known != noErr) return known;
    switch (inAddress->mSelector) {
        // The format and rate accept only what is already in force (SetPropertyData), so a
        // client that insists on setting them is not refused outright.
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat:
        case kAudioDevicePropertyNominalSampleRate:
        case kSelectorPlug:
        case kSelectorUnplug:
        case kSelectorMicSamples:
            *outIsSettable = true; break;
        default:
            *outIsSettable = false; break;
    }
    return noErr;
}

static void CustomInfo(AudioServerPlugInCustomPropertyInfo* out, AudioObjectPropertySelector selector)
{
    out->mSelector = selector;
    out->mPropertyDataType = kAudioServerPlugInCustomPropertyDataTypeCFPropertyList;
    out->mQualifierDataType = kAudioServerPlugInCustomPropertyDataTypeNone;
}

static OSStatus AH_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID,
                                   const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize,
                                   const void* inQualifierData, UInt32 inDataSize, UInt32* outDataSize, void* outData)
{
    if (inAddress == NULL || outDataSize == NULL || outData == NULL) return kAudioHardwareIllegalOperationError;
    UInt32 needed = 0;
    OSStatus known = AH_GetPropertyDataSize(inDriver, inObjectID, inClientProcessID, inAddress, inQualifierDataSize, inQualifierData, &needed);
    if (known != noErr) return known;
    if (inDataSize < needed && !IsListProperty(inAddress->mSelector)) return kAudioHardwareBadPropertySizeError;

    if (inObjectID == kAudioObjectPlugInObject) {
        switch (inAddress->mSelector) {
            case kAudioObjectPropertyBaseClass:
                *(AudioClassID*)outData = kAudioObjectClassID; *outDataSize = sizeof(AudioClassID); return noErr;
            case kAudioObjectPropertyClass:
                *(AudioClassID*)outData = kAudioPlugInClassID; *outDataSize = sizeof(AudioClassID); return noErr;
            case kAudioObjectPropertyOwner:
                *(AudioObjectID*)outData = kAudioObjectUnknown; *outDataSize = sizeof(AudioObjectID); return noErr;
            case kAudioObjectPropertyManufacturer:
                *(CFStringRef*)outData = CFStringCreateCopy(NULL, kManufacturer); *outDataSize = sizeof(CFStringRef); return noErr;
            // Empty: the plug-in's own bundle.
            case kAudioPlugInPropertyResourceBundle:
                *(CFStringRef*)outData = CFStringCreateCopy(NULL, CFSTR("")); *outDataSize = sizeof(CFStringRef); return noErr;
            case kAudioObjectPropertyOwnedObjects:
            case kAudioPlugInPropertyDeviceList: {
                AudioObjectID ids[kMaxDevices];
                UInt32 n = LiveDevices(ids);
                WriteObjectIDs(ids, n, inDataSize, outData, outDataSize);
                return noErr;
            }
            case kAudioPlugInPropertyBoxList:
                *outDataSize = 0; return noErr;
            case kAudioPlugInPropertyTranslateUIDToDevice: {
                if (inQualifierDataSize != sizeof(CFStringRef) || inQualifierData == NULL) return kAudioHardwareBadPropertySizeError;
                CFStringRef uid = *(const CFStringRef*)inQualifierData;
                AudioObjectID found = kAudioObjectUnknown;
                pthread_mutex_lock(&gStateMutex);
                for (UInt32 i = 0; i < kMaxDevices && uid != NULL; i++) {
                    if (atomic_load(&gSlots[i].live) && CFStringCompare(gSlots[i].uid, uid, 0) == kCFCompareEqualTo) found = DeviceID(i);
                }
                pthread_mutex_unlock(&gStateMutex);
                *(AudioObjectID*)outData = found; *outDataSize = sizeof(AudioObjectID); return noErr;
            }
            case kAudioObjectPropertyCustomPropertyInfoList: {
                AudioServerPlugInCustomPropertyInfo info[3];
                CustomInfo(&info[0], kSelectorPlug);
                CustomInfo(&info[1], kSelectorUnplug);
                CustomInfo(&info[2], kSelectorVersion);
                UInt32 n = inDataSize / (UInt32)sizeof(info[0]);
                if (n > 3) n = 3;
                memcpy(outData, info, n * sizeof(info[0]));
                *outDataSize = n * (UInt32)sizeof(info[0]);
                return noErr;
            }
            case kSelectorVersion:
                *(CFPropertyListRef*)outData = CFStringCreateCopy(NULL, kPlugInVersion); *outDataSize = sizeof(CFPropertyListRef); return noErr;
            // Set-only.
            case kSelectorPlug:
            case kSelectorUnplug:
                return kAudioHardwareIllegalOperationError;
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    Boolean isStream = false;
    int slot = SlotOf(inObjectID, &isStream);
    if (slot < 0) return kAudioHardwareBadObjectError;
    Slot* s = &gSlots[slot];
    Boolean input = atomic_load(&s->input);
    UInt32 channels = ChannelsOf(slot);

    if (!isStream) {
        switch (inAddress->mSelector) {
            case kAudioObjectPropertyBaseClass:
                *(AudioClassID*)outData = kAudioObjectClassID; *outDataSize = sizeof(AudioClassID); return noErr;
            case kAudioObjectPropertyClass:
                *(AudioClassID*)outData = kAudioDeviceClassID; *outDataSize = sizeof(AudioClassID); return noErr;
            case kAudioObjectPropertyOwner:
                *(AudioObjectID*)outData = kAudioObjectPlugInObject; *outDataSize = sizeof(AudioObjectID); return noErr;
            case kAudioObjectPropertyName:
            case kAudioDevicePropertyDeviceUID: {
                pthread_mutex_lock(&gStateMutex);
                CFStringRef value = inAddress->mSelector == kAudioObjectPropertyName ? s->name : s->uid;
                *(CFStringRef*)outData = value ? CFStringCreateCopy(NULL, value) : CFStringCreateCopy(NULL, CFSTR(""));
                pthread_mutex_unlock(&gStateMutex);
                *outDataSize = sizeof(CFStringRef); return noErr;
            }
            case kAudioObjectPropertyManufacturer:
                *(CFStringRef*)outData = CFStringCreateCopy(NULL, kManufacturer); *outDataSize = sizeof(CFStringRef); return noErr;
            case kAudioDevicePropertyModelUID:
                *(CFStringRef*)outData = CFStringCreateCopy(NULL, input ? kMicModelUID : kSpeakerModelUID);
                *outDataSize = sizeof(CFStringRef); return noErr;
            case kAudioObjectPropertyOwnedObjects:
            case kAudioDevicePropertyStreams: {
                AudioObjectID ids[1] = { StreamID(slot) };
                WriteObjectIDs(ids, StreamCount(slot, inAddress->mScope), inDataSize, outData, outDataSize);
                return noErr;
            }
            case kAudioObjectPropertyControlList:
                *outDataSize = 0; return noErr;
            case kAudioDevicePropertyRelatedDevices: {
                AudioObjectID ids[1] = { inObjectID };
                WriteObjectIDs(ids, 1, inDataSize, outData, outDataSize);
                return noErr;
            }
            case kAudioDevicePropertyTransportType:
                *(UInt32*)outData = kAudioDeviceTransportTypeVirtual; *outDataSize = sizeof(UInt32); return noErr;
            // Every device runs off the one clock in GetZeroTimeStamp; a shared non-zero domain
            // says so, and lets the HAL aggregate them without resampling.
            case kAudioDevicePropertyClockDomain:
                *(UInt32*)outData = 0x61686877; /* 'ahhw' */ *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyDeviceIsAlive:
                *(UInt32*)outData = 1; *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyDeviceIsRunning:
                *(UInt32*)outData = atomic_load(&s->ioCount) > 0 ? 1 : 0; *outDataSize = sizeof(UInt32); return noErr;
            // A default in its own direction, as a real microphone or speaker is; a speaker
            // may also play the system's alert sounds.
            case kAudioDevicePropertyDeviceCanBeDefaultDevice:
                *(UInt32*)outData = inAddress->mScope == ScopeOf(slot) ? 1 : 0; *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
                *(UInt32*)outData = (!input && inAddress->mScope != kAudioObjectPropertyScopeInput) ? 1 : 0;
                *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyLatency:
            case kAudioDevicePropertySafetyOffset:
                *(UInt32*)outData = 0; *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyIsHidden:
                *(UInt32*)outData = 0; *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyZeroTimeStampPeriod:
                *(UInt32*)outData = kPeriodFrames; *outDataSize = sizeof(UInt32); return noErr;
            case kAudioDevicePropertyNominalSampleRate:
                *(Float64*)outData = kSampleRate; *outDataSize = sizeof(Float64); return noErr;
            case kAudioDevicePropertyAvailableNominalSampleRates: {
                AudioValueRange* range = (AudioValueRange*)outData;
                range->mMinimum = kSampleRate;
                range->mMaximum = kSampleRate;
                *outDataSize = sizeof(AudioValueRange); return noErr;
            }
            case kAudioDevicePropertyPreferredChannelsForStereo:
                ((UInt32*)outData)[0] = 1;
                ((UInt32*)outData)[1] = channels > 1 ? 2 : 1;
                *outDataSize = 2 * sizeof(UInt32); return noErr;
            case kAudioDevicePropertyPreferredChannelLayout: {
                AudioChannelLayout* layout = (AudioChannelLayout*)outData;
                memset(layout, 0, needed);
                layout->mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions;
                layout->mNumberChannelDescriptions = channels;
                for (UInt32 c = 0; c < channels; c++) {
                    layout->mChannelDescriptions[c].mChannelLabel =
                        channels == 1 ? kAudioChannelLabel_Mono : (c == 0 ? kAudioChannelLabel_Left : kAudioChannelLabel_Right);
                }
                *outDataSize = needed; return noErr;
            }
            case kAudioObjectPropertyCustomPropertyInfoList: {
                AudioServerPlugInCustomPropertyInfo info[2];
                CustomInfo(&info[0], kSelectorMicSamples);
                CustomInfo(&info[1], kSelectorStatus);
                UInt32 n = inDataSize / (UInt32)sizeof(info[0]);
                if (n > 2) n = 2;
                memcpy(outData, info, n * sizeof(info[0]));
                *outDataSize = n * (UInt32)sizeof(info[0]);
                return noErr;
            }
            case kSelectorStatus: {
                if (!Owned(slot, inClientProcessID)) return kAudioHardwareIllegalOperationError;
                CFPropertyListRef status = Status(slot);
                if (status == NULL) return kAudioHardwareUnspecifiedError;
                *(CFPropertyListRef*)outData = status; *outDataSize = sizeof(CFPropertyListRef); return noErr;
            }
            case kSelectorMicSamples:
                return kAudioHardwareIllegalOperationError;
            default:
                return kAudioHardwareUnknownPropertyError;
        }
    }

    switch (inAddress->mSelector) {
        case kAudioObjectPropertyBaseClass:
            *(AudioClassID*)outData = kAudioObjectClassID; *outDataSize = sizeof(AudioClassID); return noErr;
        case kAudioObjectPropertyClass:
            *(AudioClassID*)outData = kAudioStreamClassID; *outDataSize = sizeof(AudioClassID); return noErr;
        case kAudioObjectPropertyOwner:
            *(AudioObjectID*)outData = DeviceID(slot); *outDataSize = sizeof(AudioObjectID); return noErr;
        case kAudioStreamPropertyIsActive:
            *(UInt32*)outData = 1; *outDataSize = sizeof(UInt32); return noErr;
        // 1 is input, 0 output.
        case kAudioStreamPropertyDirection:
            *(UInt32*)outData = input ? 1 : 0; *outDataSize = sizeof(UInt32); return noErr;
        case kAudioStreamPropertyTerminalType:
            *(UInt32*)outData = input ? kAudioStreamTerminalTypeMicrophone : kAudioStreamTerminalTypeSpeaker;
            *outDataSize = sizeof(UInt32); return noErr;
        case kAudioStreamPropertyStartingChannel:
            *(UInt32*)outData = 1; *outDataSize = sizeof(UInt32); return noErr;
        case kAudioStreamPropertyLatency:
            *(UInt32*)outData = 0; *outDataSize = sizeof(UInt32); return noErr;
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat:
            FillFormat(channels, (AudioStreamBasicDescription*)outData);
            *outDataSize = sizeof(AudioStreamBasicDescription); return noErr;
        case kAudioStreamPropertyAvailableVirtualFormats:
        case kAudioStreamPropertyAvailablePhysicalFormats: {
            AudioStreamRangedDescription* desc = (AudioStreamRangedDescription*)outData;
            FillFormat(channels, &desc->mFormat);
            desc->mSampleRateRange.mMinimum = kSampleRate;
            desc->mSampleRateRange.mMaximum = kSampleRate;
            *outDataSize = sizeof(AudioStreamRangedDescription); return noErr;
        }
        default:
            return kAudioHardwareUnknownPropertyError;
    }
}

static OSStatus AH_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID,
                                   const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize,
                                   const void* inQualifierData, UInt32 inDataSize, const void* inData)
{
    (void)inDriver; (void)inQualifierDataSize; (void)inQualifierData;
    if (inAddress == NULL || inData == NULL) return kAudioHardwareIllegalOperationError;

    if (inObjectID == kAudioObjectPlugInObject) {
        if (inDataSize != sizeof(CFPropertyListRef)) return kAudioHardwareBadPropertySizeError;
        CFPropertyListRef value = *(const CFPropertyListRef*)inData;
        switch (inAddress->mSelector) {
            case kSelectorPlug: return Plug(inClientProcessID, value);
            case kSelectorUnplug: return Unplug(inClientProcessID, value);
            default: return kAudioHardwareUnknownPropertyError;
        }
    }

    Boolean isStream = false;
    int slot = SlotOf(inObjectID, &isStream);
    if (slot < 0) return kAudioHardwareBadObjectError;

    switch (inAddress->mSelector) {
        case kSelectorMicSamples:
            if (isStream) return kAudioHardwareUnknownPropertyError;
            if (inDataSize != sizeof(CFPropertyListRef)) return kAudioHardwareBadPropertySizeError;
            if (!Owned(slot, inClientProcessID)) return kAudioHardwareIllegalOperationError;
            return MicSamples(slot, *(const CFPropertyListRef*)inData);
        case kAudioDevicePropertyNominalSampleRate:
            if (inDataSize != sizeof(Float64)) return kAudioHardwareBadPropertySizeError;
            return *(const Float64*)inData == kSampleRate ? noErr : kAudioHardwareIllegalOperationError;
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat: {
            if (inDataSize != sizeof(AudioStreamBasicDescription)) return kAudioHardwareBadPropertySizeError;
            AudioStreamBasicDescription ours;
            FillFormat(ChannelsOf(slot), &ours);
            const AudioStreamBasicDescription* theirs = (const AudioStreamBasicDescription*)inData;
            Boolean same = theirs->mFormatID == ours.mFormatID && theirs->mSampleRate == ours.mSampleRate
                && theirs->mChannelsPerFrame == ours.mChannelsPerFrame && theirs->mBitsPerChannel == ours.mBitsPerChannel;
            return same ? noErr : kAudioDeviceUnsupportedFormatError;
        }
        default:
            return kAudioHardwareUnknownPropertyError;
    }
}

#pragma mark - Lifecycle

static OSStatus AH_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost)
{
    (void)inDriver;
    mach_timebase_info_data_t timebase;
    mach_timebase_info(&timebase);
    // Ticks to nanoseconds is numer/denom, so a second is 1e9 * denom/numer ticks.
    Float64 ticksPerSec = 1000000000.0 * (Float64)timebase.denom / (Float64)timebase.numer;
    gTicksPerSec = (UInt64)ticksPerSec;
    atomic_store(&gTicksPerPeriod, (UInt64)(ticksPerSec * kPeriodFrames / kSampleRate));

    pthread_mutex_lock(&gStateMutex);
    gHost = inHost;
    pthread_mutex_unlock(&gStateMutex);

    gQueue = dispatch_queue_create("dev.agent-hardware.audio.reaper", DISPATCH_QUEUE_SERIAL);
    gReaper = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, gQueue);
    if (gReaper != NULL) {
        dispatch_source_set_timer(gReaper, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), NSEC_PER_SEC, NSEC_PER_SEC / 4);
        dispatch_source_set_event_handler(gReaper, ^{ Reap(); });
        dispatch_resume(gReaper);
    }
    return noErr;
}

// Devices come and go through 'ahpl' and 'ahun', not through the HAL's own requests.
static OSStatus AH_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription,
                                const AudioServerPlugInClientInfo* inClientInfo, AudioObjectID* outDeviceObjectID)
{ (void)inDriver; (void)inDescription; (void)inClientInfo; (void)outDeviceObjectID; return kAudioHardwareUnsupportedOperationError; }

static OSStatus AH_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID)
{ (void)inDriver; (void)inDeviceObjectID; return kAudioHardwareUnsupportedOperationError; }

static OSStatus AH_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                   const AudioServerPlugInClientInfo* inClientInfo)
{ (void)inDriver; (void)inClientInfo; return SlotOf(inDeviceObjectID, NULL) >= 0 ? noErr : kAudioHardwareBadObjectError; }

static OSStatus AH_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                      const AudioServerPlugInClientInfo* inClientInfo)
{ (void)inDriver; (void)inDeviceObjectID; (void)inClientInfo; return noErr; }

static OSStatus AH_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                                    UInt64 inChangeAction, void* inChangeInfo)
{ (void)inDriver; (void)inDeviceObjectID; (void)inChangeAction; (void)inChangeInfo; return noErr; }

static OSStatus AH_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                                  UInt64 inChangeAction, void* inChangeInfo)
{ (void)inDriver; (void)inDeviceObjectID; (void)inChangeAction; (void)inChangeInfo; return noErr; }

#pragma mark - IO

static OSStatus AH_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID)
{
    (void)inDriver; (void)inClientID;
    int slot = DeviceSlot(inDeviceObjectID);
    if (slot < 0) return kAudioHardwareBadObjectError;
    atomic_fetch_add(&gSlots[slot].ioCount, 1);
    return noErr;
}

// Also for a device already removed: the HAL stops what it started.
static OSStatus AH_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID)
{
    (void)inDriver; (void)inClientID;
    if (inDeviceObjectID < kFirstDeviceID) return kAudioHardwareBadObjectError;
    UInt32 i = (inDeviceObjectID - kFirstDeviceID) / 2;
    if (i >= kMaxDevices) return kAudioHardwareBadObjectError;
    UInt32 count = atomic_load(&gSlots[i].ioCount);
    while (count > 0 && !atomic_compare_exchange_weak(&gSlots[i].ioCount, &count, count - 1)) {}
    return noErr;
}

/// The clock all devices share: each answer names the host time at which a whole period
/// began. Lock-free, as a realtime thread needs: the anchor is claimed once, and the period
/// count only ever rises, by compare-and-swap, so answers never go backwards (a zero
/// timestamp that did would read as a new timeline to the HAL).
static OSStatus AH_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID,
                                    Float64* outSampleTime, UInt64* outHostTime, UInt64* outSeed) CA_REALTIME_API
{
    (void)inDriver; (void)inClientID;
    if (outSampleTime == NULL || outHostTime == NULL || outSeed == NULL) return kAudioHardwareIllegalOperationError;
    (void)inDeviceObjectID;
    UInt64 perPeriod = atomic_load_explicit(&gTicksPerPeriod, memory_order_acquire);
    if (perPeriod == 0) return kAudioHardwareUnspecifiedError;

    UInt64 now = mach_absolute_time();
    UInt64 anchor = atomic_load_explicit(&gAnchorHostTime, memory_order_acquire);
    if (anchor == 0) {
        UInt64 unset = 0;
        anchor = atomic_compare_exchange_strong(&gAnchorHostTime, &unset, now) ? now : unset;
    }
    UInt64 periods = now > anchor ? (now - anchor) / perPeriod : 0;
    UInt64 known = atomic_load_explicit(&gAnchorPeriods, memory_order_acquire);
    while (periods > known) {
        if (atomic_compare_exchange_weak(&gAnchorPeriods, &known, periods)) {
            known = periods;
            break;
        }
    }
    *outSampleTime = (Float64)(known * kPeriodFrames);
    *outHostTime = anchor + known * perPeriod;
    *outSeed = 1;
    return noErr;
}

static OSStatus AH_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID,
                                     UInt32 inOperationID, Boolean* outWillDo, Boolean* outWillDoInPlace)
{
    (void)inDriver; (void)inClientID;
    if (outWillDo == NULL || outWillDoInPlace == NULL) return kAudioHardwareIllegalOperationError;
    int slot = DeviceSlot(inDeviceObjectID);
    if (slot < 0) return kAudioHardwareBadObjectError;
    *outWillDo = atomic_load(&gSlots[slot].input) ? inOperationID == kAudioServerPlugInIOOperationReadInput
                                                   : inOperationID == kAudioServerPlugInIOOperationWriteMix;
    *outWillDoInPlace = true;
    return noErr;
}

static OSStatus AH_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID,
                                    UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo) CA_REALTIME_API
{ (void)inDriver; (void)inDeviceObjectID; (void)inClientID; (void)inOperationID; (void)inIOBufferFrameSize; (void)inIOCycleInfo; return noErr; }

static OSStatus AH_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID,
                                  UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo) CA_REALTIME_API
{ (void)inDriver; (void)inDeviceObjectID; (void)inClientID; (void)inOperationID; (void)inIOBufferFrameSize; (void)inIOCycleInfo; return noErr; }

/// Realtime thread: a microphone reads its ring (silence for what is not there yet), a
/// speaker writes into its ring (dropping what does not fit).
static OSStatus AH_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, AudioObjectID inStreamObjectID,
                                 UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                 const AudioServerPlugInIOCycleInfo* inIOCycleInfo, void* ioMainBuffer, void* ioSecondaryBuffer) CA_REALTIME_API
{
    (void)inDriver; (void)inStreamObjectID; (void)inClientID; (void)inIOCycleInfo; (void)ioSecondaryBuffer;
    if (ioMainBuffer == NULL) return noErr;
    int slot = DeviceSlot(inDeviceObjectID);
    if (slot < 0) {
        if (inOperationID == kAudioServerPlugInIOOperationReadInput) memset(ioMainBuffer, 0, inIOBufferFrameSize * sizeof(Float32));
        return noErr;
    }
    Slot* s = &gSlots[slot];
    if (inOperationID == kAudioServerPlugInIOOperationReadInput) {
        UInt32 want = inIOBufferFrameSize * kMicChannels;
        Float32* dst = (Float32*)ioMainBuffer;
        UInt32 got = Ring_Read(&s->ring, dst, want);
        for (UInt32 i = got; i < want; i++) dst[i] = 0.0f;
        if (got < want) atomic_fetch_add_explicit(&s->starved, (want - got) / kMicChannels, memory_order_relaxed);
    } else if (inOperationID == kAudioServerPlugInIOOperationWriteMix) {
        UInt32 want = inIOBufferFrameSize * kSpeakerChannels;
        UInt32 put = Ring_Write(&s->ring, (const Float32*)ioMainBuffer, want);
        if (put < want) atomic_fetch_add_explicit(&s->dropped, (want - put) / kSpeakerChannels, memory_order_relaxed);
    }
    return noErr;
}

#pragma mark - COM plumbing

// coreaudiod reaches the driver through a CFPlugIn (COM-style) interface. The object is a
// static singleton, so reference counting frees nothing; it only has to be well behaved.

static HRESULT AH_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface);
static ULONG AH_AddRef(void* inDriver);
static ULONG AH_Release(void* inDriver);

static AudioServerPlugInDriverInterface gDriverInterface = {
    NULL,
    AH_QueryInterface,
    AH_AddRef,
    AH_Release,
    AH_Initialize,
    AH_CreateDevice,
    AH_DestroyDevice,
    AH_AddDeviceClient,
    AH_RemoveDeviceClient,
    AH_PerformDeviceConfigurationChange,
    AH_AbortDeviceConfigurationChange,
    AH_HasProperty,
    AH_IsPropertySettable,
    AH_GetPropertyDataSize,
    AH_GetPropertyData,
    AH_SetPropertyData,
    AH_StartIO,
    AH_StopIO,
    AH_GetZeroTimeStamp,
    AH_WillDoIOOperation,
    AH_BeginIOOperation,
    AH_DoIOOperation,
    AH_EndIOOperation,
};

static AudioServerPlugInDriverInterface* gDriverInterfacePtr = &gDriverInterface;
static AudioServerPlugInDriverRef gDriverRef = &gDriverInterfacePtr;

static HRESULT AH_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface)
{
    if (inDriver != gDriverRef) return kAudioHardwareBadObjectError;
    if (outInterface == NULL) return kAudioHardwareIllegalOperationError;
    CFUUIDRef wanted = CFUUIDCreateFromUUIDBytes(NULL, inUUID);
    if (wanted == NULL) return kAudioHardwareIllegalOperationError;
    Boolean known = CFEqual(wanted, IUnknownUUID) || CFEqual(wanted, kAudioServerPlugInDriverInterfaceUUID);
    CFRelease(wanted);
    if (!known) return E_NOINTERFACE;
    pthread_mutex_lock(&gStateMutex);
    gRefCount++;
    pthread_mutex_unlock(&gStateMutex);
    *outInterface = gDriverRef;
    return S_OK;
}

static ULONG AH_AddRef(void* inDriver)
{
    if (inDriver != gDriverRef) return 0;
    pthread_mutex_lock(&gStateMutex);
    ULONG count = ++gRefCount;
    pthread_mutex_unlock(&gStateMutex);
    return count;
}

static ULONG AH_Release(void* inDriver)
{
    if (inDriver != gDriverRef) return 0;
    pthread_mutex_lock(&gStateMutex);
    if (gRefCount > 0) gRefCount--;
    ULONG count = gRefCount;
    pthread_mutex_unlock(&gStateMutex);
    return count;
}

/// The bundle's entry point, named in Info.plist's CFPlugInFactories.
__attribute__((visibility("default")))
void* AgentHardwareAudioFactory(CFAllocatorRef inAllocator, CFUUIDRef inRequestedTypeUUID)
{
    (void)inAllocator;
    if (inRequestedTypeUUID == NULL || !CFEqual(inRequestedTypeUUID, kAudioServerPlugInTypeUUID)) return NULL;
    return gDriverRef;
}
