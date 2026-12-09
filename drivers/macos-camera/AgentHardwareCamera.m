// agent-hardware's camera extension: a CoreMediaIO camera extension (CMIOExtension.h, macOS
// 12.3+) that vends two cameras, "agent-hardware Camera 1" and "2", to every app that lists
// cameras (AVFoundation, and through it browsers, FaceTime, Zoom, Photo Booth).
//
// macOS has no API for a process to make a camera: a camera extension is a system extension,
// which runs sandboxed as _cmiodalassistants, so it shares no file or memory with the daemon.
// The way in is CoreMediaIO's own: each camera has two streams, a source stream apps read and
// a sink stream a client writes sample buffers into (CMIOStreamCopyBufferQueue on the client
// side), which CoreMediaIO carries between the processes as IOSurfaces.
//
// So a camera is a slot: the extension's devices exist from activation on, showing black,
// and a daemon's camera is a helper process of the daemon (`agent-hardware __cmio feed`)
// feeding one slot's sink stream. The camera shows the newest frame the helper sent; a slot
// takes one feeder at a time (`authorizedToStartStreamForClient:` refuses a second), and when
// the feeder goes, by unplug or by dying, CoreMediaIO disconnects it and the slot shows black
// again: a daemon's camera lives exactly as long as the daemon (DESIGN.md, principle 7).
//
// Frames are YUYV ('yuvs', kCVPixelFormatType_422YpCbCr8_yuvs), the layout agent-hardware's
// frames already have. The source stream offers three sizes at 30 fps; the helper reads which
// one apps chose (kCMIOStreamPropertyFormatDescription) and scales its frames to it, so a
// frame of the wrong size never arrives (one that does is dropped, black shown instead).
//
// Two custom device properties tell the daemon what apps do, in CoreMediaIO's spelling for an
// extension's own property ("4cc_<selector>_<scope>_<element>"): 'vwrs', how many apps have
// the camera open, and 'feed', the pid of the process feeding it (0: none). The helper reads
// them with CMIOObjectGetPropertyData.
//
// Nothing here may crash: macOS relaunches a crashed extension in a loop, and that takes the
// camera stack down machine-wide. Failures are logged and leave a slot black.

#import <CoreMediaIO/CMIOExtension.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <os/log.h>

#define SLOTS 2
#define FPS 30
/// How long the newest fed frame stands in for the next: the daemon sends at least one frame
/// per second (a still picture is sent again), so a feeder silent longer is gone.
#define FRESH_SECONDS 2.0
/// IOAudioTypes.h's kIOAudioDeviceTransportTypeVirtual ('virt'), which CoreMediaIO reuses
/// for kCMIODevicePropertyTransportType; spelled here to keep IOKit out of the extension.
#define TRANSPORT_VIRTUAL 0x76697274

/// Fixed identities, so an app that remembers its camera finds it again, and the helper finds
/// a slot by its device UID. In step with SLOT_UIDS in crates/agent-hardware-macos/src/cmio.rs.
static NSString *const kDeviceUIDs[SLOTS] = {@"D7A6981E-89E8-40D6-A005-A0547AEE341B", @"22A24A15-D8A5-4C59-8133-912A1C769934"};
static NSString *const kSourceUIDs[SLOTS] = {@"EB1E39FF-819D-4CDA-B2D2-3B3F60CD239D", @"78119E43-79A1-4558-836B-0A4438FED0DD"};
static NSString *const kSinkUIDs[SLOTS] = {@"D54A077A-6C21-4E85-9103-7C624923ECB6", @"7B4E77FB-C1A8-4E54-830D-53EAEFF9A479"};
/// The stream names, which the helper also checks (in step with cmio.rs).
static NSString *const kSourceName = @"agent-hardware.video";
static NSString *const kSinkName = @"agent-hardware.video.sink";

/// The sizes apps can pick, smallest first (the first is the default).
static const int32_t kSizes[][2] = {{640, 480}, {1280, 720}, {1920, 1080}};
#define SIZES (sizeof kSizes / sizeof kSizes[0])

static CMIOExtensionProperty const kViewersProperty = @"4cc_vwrs_glob_0000";
static CMIOExtensionProperty const kFeederProperty = @"4cc_feed_glob_0000";

static os_log_t logger(void) {
    static os_log_t log;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ log = os_log_create("dev.agent-hardware.camera", "extension"); });
    return log;
}

static NSDictionary *frameDuration(void) {
    return CFBridgingRelease(CMTimeCopyAsDictionary(CMTimeMake(1, FPS), kCFAllocatorDefault));
}

@class AHSlot;

// MARK: - Streams

/// One stream of a slot: the source apps read, or the sink the helper feeds. Its state is the
/// slot's; this only answers CoreMediaIO.
@interface AHStream : NSObject <CMIOExtensionStreamSource>
@property(nonatomic, readonly) CMIOExtensionStream *stream;
- (instancetype)initWithSlot:(AHSlot *)slot index:(int)index sink:(BOOL)sink;
@end

// MARK: - Slot (one camera)

@interface AHSlot : NSObject <CMIOExtensionDeviceSource>
@property(nonatomic, readonly) CMIOExtensionDevice *device;
@property(nonatomic, readonly) NSArray<CMIOExtensionStreamFormat *> *formats;
- (instancetype)initWithIndex:(int)index;
- (NSInteger)activeFormat;
- (void)setActiveFormat:(NSInteger)index;
- (void)startViewer;
- (void)stopViewer;
- (BOOL)mayFeed:(CMIOExtensionClient *)client;
- (void)startFeeding;
- (void)stopFeeding;
- (void)clientLeft:(CMIOExtensionClient *)client;
@end

@implementation AHSlot {
    int _index;
    AHStream *_source;
    AHStream *_sink;
    /// Everything below is touched only on `_queue`, a serial queue: CoreMediaIO calls in on
    /// its own threads, the timer and the sink's completions on others.
    dispatch_queue_t _queue;
    NSInteger _active;
    uint32_t _viewers;
    dispatch_source_t _timer;
    /// The client authorized to feed, and whether it has started.
    CMIOExtensionClient *_feeder;
    BOOL _feeding;
    /// Bumped on every feeder change, so a completion of an earlier feeder stops re-arming.
    uint64_t _generation;
    CVPixelBufferRef _latest;
    CFAbsoluteTime _latestAt;
    CVPixelBufferRef _black;
}

- (instancetype)initWithIndex:(int)index {
    if (!(self = [super init])) return nil;
    _index = index;
    _queue = dispatch_queue_create("dev.agent-hardware.camera.slot", DISPATCH_QUEUE_SERIAL);
    NSString *name = [NSString stringWithFormat:@"agent-hardware Camera %d", index + 1];
    _device = [CMIOExtensionDevice deviceWithLocalizedName:name
                                                  deviceID:[[NSUUID alloc] initWithUUIDString:kDeviceUIDs[index]]
                                            legacyDeviceID:nil
                                                    source:self];
    NSMutableArray *formats = [NSMutableArray array];
    for (size_t i = 0; i < SIZES; i++) {
        CMVideoFormatDescriptionRef description = NULL;
        OSStatus status = CMVideoFormatDescriptionCreate(kCFAllocatorDefault, kCVPixelFormatType_422YpCbCr8_yuvs, kSizes[i][0], kSizes[i][1], NULL, &description);
        if (status != noErr || !description) {
            os_log_fault(logger(), "slot %d: format %dx%d: %d", index + 1, kSizes[i][0], kSizes[i][1], (int)status);
            continue;
        }
        [formats addObject:[CMIOExtensionStreamFormat streamFormatWithFormatDescription:description
                                                                       maxFrameDuration:CMTimeMake(1, FPS)
                                                                       minFrameDuration:CMTimeMake(1, FPS)
                                                                    validFrameDurations:nil]];
        CFRelease(description);
    }
    _formats = formats;
    _source = [[AHStream alloc] initWithSlot:self index:index sink:NO];
    _sink = [[AHStream alloc] initWithSlot:self index:index sink:YES];
    NSError *error = nil;
    if (formats.count == 0 || ![_device addStream:_source.stream error:&error] || ![_device addStream:_sink.stream error:&error]) {
        os_log_fault(logger(), "slot %d has no streams: %{public}@", index + 1, error);
    }
    return self;
}

- (void)dealloc {
    if (_latest) CVPixelBufferRelease(_latest);
    if (_black) CVPixelBufferRelease(_black);
}

// MARK: Device properties

- (NSSet<CMIOExtensionProperty> *)availableProperties {
    return [NSSet setWithObjects:CMIOExtensionPropertyDeviceTransportType, CMIOExtensionPropertyDeviceModel, kViewersProperty, kFeederProperty, nil];
}

- (CMIOExtensionDeviceProperties *)devicePropertiesForProperties:(NSSet<CMIOExtensionProperty> *)properties error:(NSError **)outError {
    CMIOExtensionDeviceProperties *p = [CMIOExtensionDeviceProperties devicePropertiesWithDictionary:@{}];
    if ([properties containsObject:CMIOExtensionPropertyDeviceTransportType]) p.transportType = @(TRANSPORT_VIRTUAL);
    if ([properties containsObject:CMIOExtensionPropertyDeviceModel]) p.model = @"agent-hardware Camera";
    __block uint32_t viewers = 0;
    __block pid_t feeder = 0;
    dispatch_sync(_queue, ^{
        viewers = self->_viewers;
        feeder = self->_feeding ? self->_feeder.pid : 0;
    });
    if ([properties containsObject:kViewersProperty]) [p setPropertyState:[CMIOExtensionPropertyState propertyStateWithValue:@(viewers)] forProperty:kViewersProperty];
    if ([properties containsObject:kFeederProperty]) [p setPropertyState:[CMIOExtensionPropertyState propertyStateWithValue:@(feeder)] forProperty:kFeederProperty];
    return p;
}

- (BOOL)setDeviceProperties:(CMIOExtensionDeviceProperties *)deviceProperties error:(NSError **)outError {
    return YES;
}

/// Tell watchers the counts changed; called on `_queue`.
- (void)announce {
    pid_t feeder = _feeding ? _feeder.pid : 0;
    [_device notifyPropertiesChanged:@{
        kViewersProperty: [CMIOExtensionPropertyState propertyStateWithValue:@(_viewers)],
        kFeederProperty: [CMIOExtensionPropertyState propertyStateWithValue:@(feeder)],
    }];
}

// MARK: Format

- (NSInteger)activeFormat {
    __block NSInteger active = 0;
    dispatch_sync(_queue, ^{ active = self->_active; });
    return active;
}

- (void)setActiveFormat:(NSInteger)index {
    if (index < 0 || index >= (NSInteger)_formats.count) {
        os_log_error(logger(), "slot %d: format %ld does not exist", _index + 1, (long)index);
        return;
    }
    dispatch_sync(_queue, ^{ self->_active = index; });
}

// MARK: Viewers

- (void)startViewer {
    dispatch_sync(_queue, ^{
        self->_viewers++;
        [self announce];
        if (self->_timer) return;
        dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, DISPATCH_TIMER_STRICT, self->_queue);
        dispatch_source_set_timer(timer, dispatch_time(DISPATCH_TIME_NOW, 0), NSEC_PER_SEC / FPS, 2 * NSEC_PER_MSEC);
        __weak AHSlot *weak = self;
        dispatch_source_set_event_handler(timer, ^{ [weak emit]; });
        self->_timer = timer;
        dispatch_resume(timer);
    });
}

- (void)stopViewer {
    dispatch_sync(_queue, ^{
        if (self->_viewers > 0) self->_viewers--;
        // The timer runs only while an app reads the camera: an idle camera costs nothing.
        if (self->_viewers == 0 && self->_timer) {
            dispatch_source_cancel(self->_timer);
            self->_timer = nil;
        }
        [self announce];
    });
}

// MARK: Feeding

- (BOOL)mayFeed:(CMIOExtensionClient *)client {
    __block BOOL may = NO;
    dispatch_sync(_queue, ^{
        // One feeder a slot: a second client is refused, so its helper tries the next slot.
        if (self->_feeding && self->_feeder.pid != client.pid) return;
        self->_feeder = client;
        may = YES;
    });
    return may;
}

- (void)startFeeding {
    dispatch_sync(_queue, ^{
        if (!self->_feeder) {
            os_log_error(logger(), "slot %d: sink started with no authorized client", self->_index + 1);
            return;
        }
        self->_feeding = YES;
        uint64_t generation = ++self->_generation;
        os_log_info(logger(), "slot %d: fed by pid %d", self->_index + 1, self->_feeder.pid);
        [self announce];
        [self consume:self->_feeder generation:generation];
    });
}

- (void)stopFeeding {
    dispatch_sync(_queue, ^{ [self dropFeeder]; });
}

- (void)clientLeft:(CMIOExtensionClient *)client {
    // A feeder that died never stops its stream: its disconnection is the unplug.
    dispatch_sync(_queue, ^{
        if (self->_feeder && self->_feeder.pid == client.pid) [self dropFeeder];
    });
}

/// On `_queue`.
- (void)dropFeeder {
    if (!_feeder && !_feeding) return;
    os_log_info(logger(), "slot %d: feeder gone", _index + 1);
    _feeder = nil;
    _feeding = NO;
    _generation++;
    // Black at once, not after FRESH_SECONDS: the camera was unplugged.
    if (_latest) {
        CVPixelBufferRelease(_latest);
        _latest = NULL;
    }
    [self announce];
}

/// Take one buffer from the feeder, keep it as the newest frame, and ask for the next. Called
/// on `_queue`; the completion comes on another thread.
- (void)consume:(CMIOExtensionClient *)client generation:(uint64_t)generation {
    __weak AHSlot *weak = self;
    [_sink.stream consumeSampleBufferFromClient:client
                              completionHandler:^(CMSampleBufferRef sample, uint64_t sequence, CMIOExtensionStreamDiscontinuityFlags discontinuity, BOOL more, NSError *error) {
        AHSlot *slot = weak;
        if (!slot) return;
        if (sample) {
            CVImageBufferRef image = CMSampleBufferGetImageBuffer(sample);
            if (image) CVPixelBufferRetain(image);
            uint64_t host = (uint64_t)(CMTimeGetSeconds(CMClockGetTime(CMClockGetHostTimeClock())) * NSEC_PER_SEC);
            [slot->_sink.stream notifyScheduledOutputChanged:[CMIOExtensionScheduledOutput scheduledOutputWithSequenceNumber:sequence hostTimeInNanoseconds:host]];
            dispatch_async(slot->_queue, ^{
                if (slot->_generation != generation) {
                    if (image) CVPixelBufferRelease(image);
                    return;
                }
                if (image) {
                    if (slot->_latest) CVPixelBufferRelease(slot->_latest);
                    slot->_latest = image;
                    slot->_latestAt = CFAbsoluteTimeGetCurrent();
                }
                [slot consume:client generation:generation];
            });
        } else {
            if (error) os_log_debug(logger(), "slot %d: consume: %{public}@", slot->_index + 1, error);
            // Nothing yet, or an error: ask again shortly rather than spin.
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC), slot->_queue, ^{
                if (slot->_generation == generation) [slot consume:client generation:generation];
            });
        }
    }];
}

// MARK: Frames

/// A black frame of the active size, made once per size.
- (CVPixelBufferRef)blackFrame:(int32_t)width height:(int32_t)height {
    if (_black && (int32_t)CVPixelBufferGetWidth(_black) == width && (int32_t)CVPixelBufferGetHeight(_black) == height) return _black;
    if (_black) CVPixelBufferRelease(_black);
    _black = NULL;
    NSDictionary *attributes = @{(id)kCVPixelBufferIOSurfacePropertiesKey: @{}};
    if (CVPixelBufferCreate(kCFAllocatorDefault, width, height, kCVPixelFormatType_422YpCbCr8_yuvs, (__bridge CFDictionaryRef)attributes, &_black) != kCVReturnSuccess) {
        _black = NULL;
        return NULL;
    }
    CVPixelBufferLockBaseAddress(_black, 0);
    uint8_t *base = CVPixelBufferGetBaseAddress(_black);
    size_t stride = CVPixelBufferGetBytesPerRow(_black);
    for (int32_t y = 0; base && y < height; y++) {
        uint8_t *row = base + y * stride;
        // BT.601 limited-range black: Y 16, Cb and Cr 128.
        for (int32_t x = 0; x < width * 2; x += 2) {
            row[x] = 16;
            row[x + 1] = 128;
        }
    }
    CVPixelBufferUnlockBaseAddress(_black, 0);
    return _black;
}

/// Send apps the next frame: the newest fed one if it is fresh and the active size, else
/// black. On `_queue`, from the timer.
- (void)emit {
    int32_t width = kSizes[_active][0], height = kSizes[_active][1];
    CVPixelBufferRef frame = NULL;
    if (_latest && CFAbsoluteTimeGetCurrent() - _latestAt < FRESH_SECONDS && (int32_t)CVPixelBufferGetWidth(_latest) == width &&
        (int32_t)CVPixelBufferGetHeight(_latest) == height && CVPixelBufferGetPixelFormatType(_latest) == kCVPixelFormatType_422YpCbCr8_yuvs) {
        frame = _latest;
    } else {
        frame = [self blackFrame:width height:height];
    }
    if (!frame) return;
    CMVideoFormatDescriptionRef format = NULL;
    if (CMVideoFormatDescriptionCreateForImageBuffer(kCFAllocatorDefault, frame, &format) != noErr) return;
    CMTime now = CMClockGetTime(CMClockGetHostTimeClock());
    CMSampleTimingInfo timing = {.duration = CMTimeMake(1, FPS), .presentationTimeStamp = now, .decodeTimeStamp = kCMTimeInvalid};
    CMSampleBufferRef sample = NULL;
    OSStatus status = CMSampleBufferCreateForImageBuffer(kCFAllocatorDefault, frame, true, NULL, NULL, format, &timing, &sample);
    CFRelease(format);
    if (status != noErr || !sample) return;
    [_source.stream sendSampleBuffer:sample discontinuity:CMIOExtensionStreamDiscontinuityFlagNone hostTimeInNanoseconds:(uint64_t)(CMTimeGetSeconds(now) * NSEC_PER_SEC)];
    CFRelease(sample);
}

@end

// MARK: - Streams

@implementation AHStream {
    __weak AHSlot *_slot;
    BOOL _sink;
}

- (instancetype)initWithSlot:(AHSlot *)slot index:(int)index sink:(BOOL)sink {
    if (!(self = [super init])) return nil;
    _slot = slot;
    _sink = sink;
    NSString *uid = sink ? kSinkUIDs[index] : kSourceUIDs[index];
    _stream = [CMIOExtensionStream streamWithLocalizedName:sink ? kSinkName : kSourceName
                                                  streamID:[[NSUUID alloc] initWithUUIDString:uid]
                                                 direction:sink ? CMIOExtensionStreamDirectionSink : CMIOExtensionStreamDirectionSource
                                                 clockType:CMIOExtensionStreamClockTypeHostTime
                                                    source:self];
    return self;
}

- (NSArray<CMIOExtensionStreamFormat *> *)formats {
    return _slot.formats;
}

- (NSSet<CMIOExtensionProperty> *)availableProperties {
    NSMutableSet *set = [NSMutableSet setWithObjects:CMIOExtensionPropertyStreamActiveFormatIndex, CMIOExtensionPropertyStreamFrameDuration, nil];
    if (_sink) {
        [set addObject:CMIOExtensionPropertyStreamSinkBufferQueueSize];
        [set addObject:CMIOExtensionPropertyStreamSinkBuffersRequiredForStartup];
    }
    return set;
}

- (CMIOExtensionStreamProperties *)streamPropertiesForProperties:(NSSet<CMIOExtensionProperty> *)properties error:(NSError **)outError {
    CMIOExtensionStreamProperties *p = [CMIOExtensionStreamProperties streamPropertiesWithDictionary:@{}];
    if ([properties containsObject:CMIOExtensionPropertyStreamActiveFormatIndex]) p.activeFormatIndex = @([_slot activeFormat]);
    if ([properties containsObject:CMIOExtensionPropertyStreamFrameDuration]) p.frameDuration = frameDuration();
    // A short queue: only the newest frame is shown, so depth would only add latency.
    if ([properties containsObject:CMIOExtensionPropertyStreamSinkBufferQueueSize]) p.sinkBufferQueueSize = @4;
    if ([properties containsObject:CMIOExtensionPropertyStreamSinkBuffersRequiredForStartup]) p.sinkBuffersRequiredForStartup = @1;
    return p;
}

- (BOOL)setStreamProperties:(CMIOExtensionStreamProperties *)streamProperties error:(NSError **)outError {
    // Apps choose the size on the source stream; the sink follows it, so its own is ignored.
    if (!_sink && streamProperties.activeFormatIndex) [_slot setActiveFormat:streamProperties.activeFormatIndex.integerValue];
    return YES;
}

- (BOOL)authorizedToStartStreamForClient:(CMIOExtensionClient *)client {
    // Any app may read the camera (macOS asks the user for camera access first). Feeding it
    // takes a process on this machine already; a slot takes one feeder at a time.
    return _sink ? [_slot mayFeed:client] : YES;
}

- (BOOL)startStreamAndReturnError:(NSError **)outError {
    if (_sink) {
        [_slot startFeeding];
    } else {
        [_slot startViewer];
    }
    return YES;
}

- (BOOL)stopStreamAndReturnError:(NSError **)outError {
    if (_sink) {
        [_slot stopFeeding];
    } else {
        [_slot stopViewer];
    }
    return YES;
}

@end

// MARK: - Provider

@interface AHProvider : NSObject <CMIOExtensionProviderSource>
@property(nonatomic, readonly) CMIOExtensionProvider *provider;
@end

@implementation AHProvider {
    NSArray<AHSlot *> *_slots;
}

- (instancetype)init {
    if (!(self = [super init])) return nil;
    _provider = [CMIOExtensionProvider providerWithSource:self clientQueue:nil];
    NSMutableArray *slots = [NSMutableArray array];
    for (int i = 0; i < SLOTS; i++) {
        AHSlot *slot = [[AHSlot alloc] initWithIndex:i];
        NSError *error = nil;
        if ([_provider addDevice:slot.device error:&error]) {
            [slots addObject:slot];
        } else {
            os_log_fault(logger(), "slot %d not added: %{public}@", i + 1, error);
        }
    }
    _slots = slots;
    return self;
}

- (BOOL)connectClient:(CMIOExtensionClient *)client error:(NSError **)outError {
    return YES;
}

- (void)disconnectClient:(CMIOExtensionClient *)client {
    for (AHSlot *slot in _slots) [slot clientLeft:client];
}

- (NSSet<CMIOExtensionProperty> *)availableProperties {
    return [NSSet setWithObjects:CMIOExtensionPropertyProviderManufacturer, nil];
}

- (CMIOExtensionProviderProperties *)providerPropertiesForProperties:(NSSet<CMIOExtensionProperty> *)properties error:(NSError **)outError {
    CMIOExtensionProviderProperties *p = [CMIOExtensionProviderProperties providerPropertiesWithDictionary:@{}];
    if ([properties containsObject:CMIOExtensionPropertyProviderManufacturer]) p.manufacturer = @"agent-hardware";
    return p;
}

- (BOOL)setProviderProperties:(CMIOExtensionProviderProperties *)providerProperties error:(NSError **)outError {
    return YES;
}

@end

int main(void) {
    @autoreleasepool {
        // The provider must outlive main's pool: it is the extension.
        static AHProvider *provider;
        provider = [[AHProvider alloc] init];
        [CMIOExtensionProvider startServiceWithProvider:provider.provider];
    }
    CFRunLoopRun();
    return 0;
}
