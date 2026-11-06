#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <stdatomic.h>
#import <math.h>

typedef struct {
    uint64_t revision;
    double x, y, width_points, height_points;
    uint32_t width, height;
} OinkVideoGeometry;
typedef void (*OinkVideoFrame)(void *, const uint8_t *, size_t, uint32_t,
                              const uint8_t *, size_t, uint64_t, uint64_t,
                              OinkVideoGeometry);
typedef void (*OinkVideoError)(void *, const char *);

static void set_error(char **out, NSString *message) {
    if (out) *out = strdup((message ?: @"window capture failed").UTF8String);
}
static char *json_string(id value, char **error) {
    NSError *failure = nil;
    NSData *data = [NSJSONSerialization dataWithJSONObject:value options:0 error:&failure];
    if (!data) { set_error(error, failure.localizedDescription); return NULL; }
    char *result = malloc(data.length + 1);
    if (!result) { set_error(error, @"window capture allocation failed"); return NULL; }
    memcpy(result, data.bytes, data.length);
    result[data.length] = 0;
    return result;
}
static BOOL valid_rect(CGRect rect) {
    return isfinite(rect.origin.x) && isfinite(rect.origin.y)
        && isfinite(rect.size.width) && isfinite(rect.size.height)
        && rect.size.width > 1 && rect.size.height > 1
        && rect.size.width <= 32768 && rect.size.height <= 32768
        && fabs(rect.origin.x) <= 1000000 && fabs(rect.origin.y) <= 1000000;
}
static NSDictionary *rect_object(CGRect rect) {
    return @{ @"x": @(rect.origin.x), @"y": @(rect.origin.y),
              @"width": @(rect.size.width), @"height": @(rect.size.height) };
}
static NSString *bounded_string(NSString *value, NSUInteger maximumBytes) {
    NSString *result = value ?: @"";
    if ([result lengthOfBytesUsingEncoding:NSUTF8StringEncoding] <= maximumBytes) return result;
    // Metadata is only a display label. Truncate at Unicode character boundaries.
    while (result.length && [result lengthOfBytesUsingEncoding:NSUTF8StringEncoding] > maximumBytes) {
        NSRange last = [result rangeOfComposedCharacterSequenceAtIndex:result.length - 1];
        result = [result substringToIndex:last.location];
    }
    return result;
}
static BOOL shareable(SCWindow *window) {
    SCRunningApplication *app = window.owningApplication;
    return window.windowID != 0 && window.windowLayer == 0 && valid_rect(window.frame)
        && app.processID > 0 && app.processID != getpid()
        && ![app.bundleIdentifier hasPrefix:@"com.hachiwii.oink"];
}

@interface OinkContentResult : NSObject
@property dispatch_semaphore_t done;
@property SCShareableContent *content;
@property NSError *error;
@end
@implementation OinkContentResult
@end

static SCShareableContent *get_content(char **error) {
    if ([NSThread isMainThread]) {
        set_error(error, @"window capture must run outside the main thread");
        return nil;
    }
    if (!CGPreflightScreenCaptureAccess()) {
        set_error(error, @"screen_recording_permission_required: allow Oink in System Settings > Privacy & Security > Screen Recording");
        return nil;
    }
    OinkContentResult *result = [OinkContentResult new];
    result.done = dispatch_semaphore_create(0);
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:NO
        completionHandler:^(SCShareableContent *content, NSError *failure) {
            result.content = content;
            result.error = failure;
            dispatch_semaphore_signal(result.done);
        }];
    if (dispatch_semaphore_wait(result.done, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC)) != 0) {
        set_error(error, @"window enumeration timed out");
        return nil;
    }
    if (!result.content) set_error(error, result.error.localizedDescription ?: @"window enumeration failed");
    return result.content;
}

char *oink_video_windows(char **error) {
    @autoreleasepool {
        SCShareableContent *content = get_content(error);
        if (!content) return NULL;
        NSMutableArray *windows = [NSMutableArray array];
        for (SCWindow *window in content.windows) {
            if (!shareable(window)) continue;
            [windows addObject:@{ @"id": @(window.windowID), @"pid": @(window.owningApplication.processID),
                @"app_name": bounded_string(window.owningApplication.applicationName, 1024),
                @"title": bounded_string(window.title, 4096), @"rect": rect_object(window.frame) }];
            if (windows.count == 256) break;
        }
        return json_string(windows, error);
    }
}

static NSDictionary *window_record(CGWindowID windowID) {
    NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, windowID));
    for (NSDictionary *window in windows) {
        if ([window[(id)kCGWindowNumber] unsignedIntValue] == windowID) return window;
    }
    return nil;
}
static BOOL record_rect(NSDictionary *record, CGRect *rect) {
    NSDictionary *bounds = record[(id)kCGWindowBounds];
    return bounds && CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, rect) && valid_rect(*rect);
}
static BOOL ax_rect(AXUIElementRef window, CGRect *rect) {
    CFTypeRef position = NULL, size = NULL;
    CGPoint origin = CGPointZero;
    CGSize dimensions = CGSizeZero;
    AXError a = AXUIElementCopyAttributeValue(window, kAXPositionAttribute, &position);
    AXError b = AXUIElementCopyAttributeValue(window, kAXSizeAttribute, &size);
    BOOL ok = a == kAXErrorSuccess && b == kAXErrorSuccess
        && position && size && CFGetTypeID(position) == AXValueGetTypeID() && CFGetTypeID(size) == AXValueGetTypeID()
        && AXValueGetValue((AXValueRef)position, kAXValueCGPointType, &origin)
        && AXValueGetValue((AXValueRef)size, kAXValueCGSizeType, &dimensions);
    if (position) CFRelease(position);
    if (size) CFRelease(size);
    *rect = CGRectMake(origin.x, origin.y, dimensions.width, dimensions.height);
    return ok && valid_rect(*rect);
}

static BOOL ax_is_focused(AXUIElementRef app, AXUIElementRef window) {
    CFTypeRef frontmost = NULL;
    AXError status = AXUIElementCopyAttributeValue(app, kAXFrontmostAttribute, &frontmost);
    BOOL active = status == kAXErrorSuccess && frontmost
        && CFGetTypeID(frontmost) == CFBooleanGetTypeID() && CFBooleanGetValue(frontmost);
    if (frontmost) CFRelease(frontmost);
    if (!active) return NO;
    CFTypeRef focused = NULL;
    status = AXUIElementCopyAttributeValue(app, kAXFocusedWindowAttribute, &focused);
    active = status == kAXErrorSuccess && focused && CFEqual(focused, window);
    if (focused) CFRelease(focused);
    return active;
}

char *oink_video_activate(uint32_t windowID, int32_t expectedPID, char **error) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(error, @"accessibility_permission_required: allow Oink to control this Mac in System Settings > Privacy & Security > Accessibility");
            return NULL;
        }
        NSDictionary *record = window_record(windowID);
        CGRect expected = CGRectZero;
        pid_t pid = [record[(id)kCGWindowOwnerPID] intValue];
        if (!record_rect(record, &expected) || pid <= 0 || pid == getpid() || pid != expectedPID) {
            set_error(error, @"the shared window is no longer available"); return NULL;
        }
        NSString *title = record[(id)kCGWindowName] ?: @"";
        AXUIElementRef app = AXUIElementCreateApplication(pid);
        AXUIElementSetMessagingTimeout(app, 1.0f);
        CFTypeRef value = NULL;
        AXError status = AXUIElementCopyAttributeValue(app, kAXWindowsAttribute, &value);
        if (status != kAXErrorSuccess || !value || CFGetTypeID(value) != CFArrayGetTypeID()) {
            if (value) CFRelease(value);
            CFRelease(app);
            set_error(error, @"the application does not expose accessible windows"); return NULL;
        }
        AXUIElementRef target = NULL;
        NSUInteger matches = 0;
        for (id candidate in (__bridge NSArray *)value) {
            AXUIElementRef window = (__bridge AXUIElementRef)candidate;
            CGRect frame = CGRectZero;
            if (!ax_rect(window, &frame) || fabs(frame.origin.x - expected.origin.x) > 2
                || fabs(frame.origin.y - expected.origin.y) > 2 || fabs(frame.size.width - expected.size.width) > 2
                || fabs(frame.size.height - expected.size.height) > 2) continue;
            CFTypeRef axTitle = NULL;
            AXUIElementCopyAttributeValue(window, kAXTitleAttribute, &axTitle);
            BOOL titleMatches = title.length == 0 || (axTitle && CFGetTypeID(axTitle) == CFStringGetTypeID()
                && [title isEqualToString:(__bridge NSString *)axTitle]);
            if (axTitle) CFRelease(axTitle);
            if (titleMatches) { target = window; matches++; }
        }
        if (matches != 1) {
            CFRelease(value); CFRelease(app);
            set_error(error, matches ? @"the shared window cannot be identified unambiguously" : @"the shared window cannot be activated through Accessibility");
            return NULL;
        }
        CFTypeRef minimized = NULL;
        AXUIElementCopyAttributeValue(target, kAXMinimizedAttribute, &minimized);
        BOOL isMinimized = minimized && CFGetTypeID(minimized) == CFBooleanGetTypeID() && CFBooleanGetValue(minimized);
        if (minimized) CFRelease(minimized);
        if (isMinimized) {
            CFRelease(value); CFRelease(app);
            set_error(error, @"restore the shared window on the Mac before controlling it"); return NULL;
        }
        // Most scroll/key events arrive while the intended window is already
        // focused. Verify it without raising it again or adding a polling delay.
        BOOL active = ax_is_focused(app, target);
        if (!active) {
            status = AXUIElementSetAttributeValue(app, kAXFrontmostAttribute, kCFBooleanTrue);
            if (status == kAXErrorSuccess) status = AXUIElementPerformAction(target, kAXRaiseAction);
            if (status == kAXErrorSuccess) {
                // Some applications expose AXMain as read-only. Raising and
                // verifying the focused AX window below is the actual authority.
                (void)AXUIElementSetAttributeValue(target, kAXMainAttribute, kCFBooleanTrue);
            }
            // A matching frame alone is insufficient: confirm that this exact
            // AX object became the focused window before coordinate injection.
            for (int attempt = 0; status == kAXErrorSuccess && attempt < 10 && !active; attempt++) {
                active = ax_is_focused(app, target);
                if (!active) [NSThread sleepForTimeInterval:0.01];
            }
        }
        CFRelease(value); CFRelease(app);
        CGRect current = CGRectZero;
        NSDictionary *currentRecord = window_record(windowID);
        if (!active || [currentRecord[(id)kCGWindowOwnerPID] intValue] != expectedPID || !record_rect(currentRecord, &current)) {
            set_error(error, @"the shared application did not accept window focus"); return NULL;
        }
        return json_string(rect_object(current), error);
    }
}

@class OinkWindowCapture;
typedef struct {
    OinkVideoGeometry geometry;
    uint64_t pts_us;
    uint64_t duration_us;
} OinkFrameContext;

@interface OinkWindowCapture : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    atomic_bool stopping;
    atomic_bool forceKeyframe;
    atomic_uint inFlight;
    atomic_bool failed;
}
@property dispatch_queue_t queue;
@property dispatch_source_t timer;
@property SCStream *stream;
@property SCStreamConfiguration *configuration;
@property NSLock *callbackLock;
@property void *callbackContext;
@property OinkVideoFrame onFrame;
@property OinkVideoError onError;
@property VTCompressionSessionRef encoder;
@property CVPixelBufferRef latest;
@property OinkVideoGeometry geometry;
@property uint32_t windowID;
@property BOOL configuring;
@property BOOL started;
@property CMTime lastPTS;
@property uint64_t lastErrorTime;
- (void)report:(NSString *)message;
- (BOOL)makeEncoder:(NSString **)error;
- (void)encodeLatest;
- (void)cleanup;
- (void)stop;
- (void)encoded:(CMSampleBufferRef)sample status:(OSStatus)status flags:(VTEncodeInfoFlags)flags context:(OinkFrameContext *)context;
@end

static void encoded_callback(void *output, void *source, OSStatus status, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    @autoreleasepool {
        OinkWindowCapture *capture = (__bridge OinkWindowCapture *)output;
        [capture encoded:sample status:status flags:flags context:(OinkFrameContext *)source];
        atomic_fetch_sub(&capture->inFlight, 1);
        free(source);
    }
}

static void fit_size(CGRect rect, uint32_t *width, uint32_t *height) {
    double scale = fmin(1.0, fmin(1280.0 / rect.size.width, 720.0 / rect.size.height));
    *width = MAX(2, (uint32_t)(floor(rect.size.width * scale / 2.0) * 2.0));
    *height = MAX(2, (uint32_t)(floor(rect.size.height * scale / 2.0) * 2.0));
}
static BOOL sample_rect(id value, CGRect *rect) {
    if ([value isKindOfClass:NSDictionary.class])
        return CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)value, rect) && valid_rect(*rect);
    if ([value isKindOfClass:NSValue.class]) { *rect = [value rectValue]; return valid_rect(*rect); }
    return NO;
}

// Also exercised by the Rust native timing regression without capturing a screen.
uint64_t oink_video_frame_duration(uint64_t pts_us, uint64_t previous_us) {
    if (previous_us == 0 || pts_us <= previous_us || pts_us - previous_us > 1000000) return 33333;
    return pts_us - previous_us;
}

@implementation OinkWindowCapture
- (instancetype)init {
    self = [super init];
    if (self) {
        atomic_init(&stopping, false); atomic_init(&forceKeyframe, true); atomic_init(&inFlight, 0); atomic_init(&failed, false);
        _queue = dispatch_queue_create("com.hachiwii.oink.window-capture", DISPATCH_QUEUE_SERIAL);
        _callbackLock = [NSLock new];
        _lastPTS = kCMTimeInvalid;
    }
    return self;
}
- (void)report:(NSString *)message {
    if (atomic_exchange(&failed, true)) return;
    [self.callbackLock lock];
    if (self.onError && !atomic_load(&stopping)) self.onError(self.callbackContext, message.UTF8String);
    [self.callbackLock unlock];
}
- (void)clearLatest {
    if (self.latest) { CVPixelBufferRelease(self.latest); self.latest = NULL; }
}
- (void)pauseFrames {
    [self clearLatest];
    self.lastPTS = kCMTimeInvalid;
    atomic_store(&forceKeyframe, true);
}
- (void)clearEncoder {
    if (self.encoder) {
        VTCompressionSessionCompleteFrames(self.encoder, kCMTimeInvalid);
        VTCompressionSessionInvalidate(self.encoder);
        CFRelease(self.encoder);
        self.encoder = NULL;
    }
}
- (BOOL)makeEncoder:(NSString **)error {
    [self clearEncoder];
    NSDictionary *specification = @{ (id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES };
    VTCompressionSessionRef encoder = NULL;
    OSStatus status = VTCompressionSessionCreate(kCFAllocatorDefault, self.geometry.width, self.geometry.height,
        kCMVideoCodecType_H264, (__bridge CFDictionaryRef)specification, NULL, NULL,
        encoded_callback, (__bridge void *)self, &encoder);
    if (status != noErr || !encoder) {
        *error = [NSString stringWithFormat:@"hardware H.264 encoder is unavailable (%d)", (int)status]; return NO;
    }
    NSDictionary *properties = @{
        (id)kVTCompressionPropertyKey_RealTime: @YES,
        (id)kVTCompressionPropertyKey_AllowFrameReordering: @NO,
        // Baseline_3_1 does not require the constrained-baseline constraint
        // flags used by WebRTC. Request the explicit constrained profile; the
        // actual SPS below must still remain at or below level 3.1.
        (id)kVTCompressionPropertyKey_ProfileLevel: (id)kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel,
        (id)kVTCompressionPropertyKey_ExpectedFrameRate: @30,
        (id)kVTCompressionPropertyKey_MaxKeyFrameInterval: @30,
        (id)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: @1,
        (id)kVTCompressionPropertyKey_AverageBitRate: @4000000,
    };
    for (NSString *key in properties) {
        status = VTSessionSetProperty(encoder, (__bridge CFStringRef)key, (__bridge CFTypeRef)properties[key]);
        if (status != noErr) break;
    }
    if (status == noErr) status = VTCompressionSessionPrepareToEncodeFrames(encoder);
    if (status != noErr) {
        VTCompressionSessionInvalidate(encoder); CFRelease(encoder);
        *error = [NSString stringWithFormat:@"H.264 encoder configuration failed (%d)", (int)status]; return NO;
    }
    self.encoder = encoder;
    atomic_store(&forceKeyframe, true);
    return YES;
}
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (atomic_load(&stopping) || atomic_load(&failed) || type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSDictionary *info = attachments.firstObject;
    NSNumber *status = info[SCStreamFrameInfoStatus];
    if (!status) return;
    switch (status.integerValue) {
        case SCFrameStatusIdle: return; // The retained frame remains current.
        case SCFrameStatusBlank:
        case SCFrameStatusSuspended:
        case SCFrameStatusStopped:
            [self pauseFrames];
            return;
        case SCFrameStatusStarted:
        case SCFrameStatusComplete: break;
        default: return;
    }
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image) return;
    CGRect rect = CGRectZero;
    // ScreenRect belongs to this captured frame. Never combine a new desktop
    // position queried later with pixels from an earlier geometry generation.
    if (!sample_rect(info[SCStreamFrameInfoScreenRect], &rect)) {
        [self pauseFrames];
        [self report:@"capture did not include window screen coordinates"];
        return;
    }
    OinkVideoGeometry geometry = self.geometry;
    if (geometry.x != rect.origin.x || geometry.y != rect.origin.y || geometry.width_points != rect.size.width || geometry.height_points != rect.size.height) {
        geometry.revision++;
        geometry.x = rect.origin.x; geometry.y = rect.origin.y;
        geometry.width_points = rect.size.width; geometry.height_points = rect.size.height;
        fit_size(rect, &geometry.width, &geometry.height);
        self.geometry = geometry;
        [self clearLatest];
    }
    if (self.configuring) return;
    if (self.configuration.width != geometry.width || self.configuration.height != geometry.height) {
        self.configuring = YES;
        [self pauseFrames];
        [self clearEncoder];
        self.configuration.width = geometry.width;
        self.configuration.height = geometry.height;
        [self.stream updateConfiguration:self.configuration completionHandler:^(NSError *failure) {
            dispatch_async(self.queue, ^{
                self.configuring = NO;
                if (failure && !atomic_load(&self->stopping)) [self report:failure.localizedDescription];
            });
        }];
        return;
    }
    if (CVPixelBufferGetWidth(image) != geometry.width || CVPixelBufferGetHeight(image) != geometry.height) return;
    if (!self.encoder) {
        NSString *failure = nil;
        if (![self makeEncoder:&failure]) { [self report:failure]; return; }
    }
    CVPixelBufferRetain(image);
    [self clearLatest];
    self.latest = image;
}
- (void)encodeLatest {
    if (atomic_load(&stopping) || atomic_load(&failed) || !self.latest || !self.encoder || self.configuring) return;
    // A bounded encoder backlog drops raw frames, never a reference P-frame.
    if (atomic_load(&inFlight) >= 2) return;
    CMTime pts = CMClockGetTime(CMClockGetHostTimeClock());
    if (!CMTIME_IS_NUMERIC(pts) || (CMTIME_IS_VALID(self.lastPTS) && CMTimeCompare(pts, self.lastPTS) <= 0)) return;
    uint64_t pts_us = (uint64_t)CMTimeConvertScale(pts, 1000000, kCMTimeRoundingMethod_Default).value;
    uint64_t previous_us = CMTIME_IS_VALID(self.lastPTS)
        ? (uint64_t)CMTimeConvertScale(self.lastPTS, 1000000, kCMTimeRoundingMethod_Default).value : 0;
    uint64_t duration_us = oink_video_frame_duration(pts_us, previous_us);
    CMTime duration = CMTimeMake((int64_t)duration_us, 1000000);
    // Sleep, a suspended capture or a stalled encoder starts a fresh keyframe
    // cadence. A multi-second pause is not the duration of the resumed frame.
    if (previous_us == 0 || pts_us - previous_us > 1000000) {
        atomic_store(&forceKeyframe, true);
    }
    OinkFrameContext *context = calloc(1, sizeof(*context));
    if (!context) { [self report:@"capture frame allocation failed"]; return; }
    context->geometry = self.geometry;
    context->pts_us = pts_us;
    context->duration_us = duration_us;
    BOOL keyframe = atomic_exchange(&forceKeyframe, false);
    NSDictionary *options = keyframe ? @{ (id)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES } : nil;
    atomic_fetch_add(&inFlight, 1);
    OSStatus status = VTCompressionSessionEncodeFrame(self.encoder, self.latest, pts, duration,
        (__bridge CFDictionaryRef)options, context, NULL);
    if (status != noErr) {
        atomic_fetch_sub(&inFlight, 1); free(context);
        atomic_store(&forceKeyframe, true);
        [self report:[NSString stringWithFormat:@"H.264 frame encoding failed (%d)", (int)status]];
    } else { self.lastPTS = pts; }
}
- (void)encoded:(CMSampleBufferRef)sample status:(OSStatus)status flags:(VTEncodeInfoFlags)flags context:(OinkFrameContext *)context {
    if (atomic_load(&stopping)) return;
    if (status != noErr || !sample || (flags & kVTEncodeInfo_FrameDropped) || !CMSampleBufferDataIsReady(sample)) {
        atomic_store(&forceKeyframe, true);
        if (status != noErr) [self report:[NSString stringWithFormat:@"H.264 output failed (%d)", (int)status]];
        return;
    }
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    size_t parameterCount = 0;
    int nalLength = 0;
    const uint8_t *first = NULL; size_t firstLength = 0;
    status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, &first, &firstLength, &parameterCount, &nalLength);
    // RFC 6184 constrained-baseline compatibility, at or below SDP level 3.1.
    // Validate the actual SPS rather than assuming the VT profile constant did it.
    if (status != noErr || !first || firstLength < 4 || (first[0] & 31) != 7
        || first[1] != 0x42 || (first[2] & 0x4f) != 0x40 || first[3] > 0x1f
        || !((nalLength == 1) || (nalLength == 2) || (nalLength == 4))) {
        NSString *profile = first && firstLength >= 4 ? [NSString stringWithFormat:@"%02x", first[1]] : @"unavailable";
        NSString *constraints = first && firstLength >= 4 ? [NSString stringWithFormat:@"%02x", first[2]] : @"unavailable";
        NSString *level = first && firstLength >= 4 ? [NSString stringWithFormat:@"%02x", first[3]] : @"unavailable";
        [self report:[NSString stringWithFormat:
            @"hardware encoder output does not match negotiated constrained-baseline H.264 (profile=%@, constraints=%@, level=%@, nal_length=%d)",
            profile, constraints, level, nalLength]];
        return;
    }
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    BOOL sync = ![attachments.firstObject[(id)kCMSampleAttachmentKey_NotSync] boolValue];
    NSMutableData *parameters = [NSMutableData data];
    if (sync) {
        static const uint8_t startCode[] = { 0, 0, 0, 1 };
        if (parameterCount > 16) { [self report:@"invalid H.264 parameter set count"]; return; }
        for (size_t i = 0; i < parameterCount; i++) {
            const uint8_t *parameter = NULL; size_t length = 0;
            status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, i, &parameter, &length, NULL, NULL);
            if (status != noErr || !parameter || length == 0 || parameters.length + length + 4 > 65536) {
                [self report:@"invalid H.264 parameter set"]; return;
            }
            [parameters appendBytes:startCode length:4];
            [parameters appendBytes:parameter length:length];
        }
    }
    CMBlockBufferRef buffer = CMSampleBufferGetDataBuffer(sample);
    size_t length = buffer ? CMBlockBufferGetDataLength(buffer) : 0;
    if (length == 0 || length > 8 * 1024 * 1024) { [self report:@"invalid H.264 encoded frame size"]; return; }
    NSMutableData *data = [NSMutableData dataWithLength:length];
    status = CMBlockBufferCopyDataBytes(buffer, 0, length, data.mutableBytes);
    if (status != noErr) { [self report:@"could not copy H.264 encoded frame"]; return; }
    [self.callbackLock lock];
    if (self.onFrame && !atomic_load(&stopping)) self.onFrame(self.callbackContext,
        data.bytes, data.length, (uint32_t)nalLength, parameters.bytes, parameters.length,
        context->pts_us, context->duration_us, context->geometry);
    [self.callbackLock unlock];
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    [self report:error.localizedDescription ?: @"window capture stopped"];
    dispatch_async(self.queue, ^{ [self pauseFrames]; });
}
- (void)cleanup {
    if (self.timer) { dispatch_source_cancel(self.timer); self.timer = nil; }
    [self clearLatest];
    [self clearEncoder];
    if (self.stream) {
        NSError *ignored = nil;
        [self.stream removeStreamOutput:self type:SCStreamOutputTypeScreen error:&ignored];
        self.stream = nil;
    }
}
- (void)stop {
    atomic_store(&stopping, true);
    // Once this lock is acquired, all Rust callbacks have returned. Revoking
    // the pointers makes even a late framework callback safe for Rust Drop.
    [self.callbackLock lock];
    self.onFrame = NULL; self.onError = NULL; self.callbackContext = NULL;
    [self.callbackLock unlock];
    if (self.started) {
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [self.stream stopCaptureWithCompletionHandler:^(__unused NSError *error) { dispatch_semaphore_signal(done); }];
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    }
    dispatch_sync(self.queue, ^{ [self cleanup]; });
}
@end

void *oink_video_start(uint32_t windowID, int32_t expectedPID, void *context, OinkVideoFrame onFrame, OinkVideoError onError, char **error) {
    @autoreleasepool {
        SCShareableContent *content = get_content(error);
        if (!content) return NULL;
        SCWindow *selected = nil;
        for (SCWindow *window in content.windows) if (window.windowID == windowID
            && window.owningApplication.processID == expectedPID && shareable(window)) { selected = window; break; }
        if (!selected) { set_error(error, @"the selected window is no longer shareable"); return NULL; }
        OinkWindowCapture *capture = [OinkWindowCapture new];
        capture.windowID = windowID;
        capture.callbackContext = context; capture.onFrame = onFrame; capture.onError = onError;
        CGRect rect = selected.frame;
        OinkVideoGeometry geometry = { .revision = 1, .x = rect.origin.x, .y = rect.origin.y,
            .width_points = rect.size.width, .height_points = rect.size.height };
        fit_size(rect, &geometry.width, &geometry.height);
        capture.geometry = geometry;
        SCStreamConfiguration *configuration = [SCStreamConfiguration new];
        configuration.width = geometry.width; configuration.height = geometry.height;
        configuration.minimumFrameInterval = CMTimeMake(1, 30);
        configuration.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        configuration.colorSpaceName = kCGColorSpaceITUR_709;
        configuration.queueDepth = 3;
        configuration.scalesToFit = YES;
        configuration.preservesAspectRatio = NO;
        configuration.ignoreShadowsSingleWindow = YES;
        configuration.ignoreGlobalClipSingleWindow = YES;
        configuration.shouldBeOpaque = YES;
        configuration.showsCursor = NO;
        configuration.capturesAudio = NO;
        configuration.streamName = @"Oink Window Sharing";
        capture.configuration = configuration;
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:selected];
        capture.stream = [[SCStream alloc] initWithFilter:filter configuration:configuration delegate:capture];
        NSError *failure = nil;
        if (![capture.stream addStreamOutput:capture type:SCStreamOutputTypeScreen sampleHandlerQueue:capture.queue error:&failure]) {
            [capture stop]; set_error(error, failure.localizedDescription); return NULL;
        }
        dispatch_semaphore_t started = dispatch_semaphore_create(0);
        __block NSError *startFailure = nil;
        [capture.stream startCaptureWithCompletionHandler:^(NSError *problem) {
            startFailure = problem;
            dispatch_semaphore_signal(started);
        }];
        // A dedicated blocking worker owns startup; no main-queue wait or UI
        // run-loop dependency is introduced here.
        dispatch_semaphore_wait(started, DISPATCH_TIME_FOREVER);
        if (startFailure) { [capture stop]; set_error(error, startFailure.localizedDescription); return NULL; }
        capture.started = YES;
        dispatch_sync(capture.queue, ^{
            capture.timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, capture.queue);
            dispatch_source_set_timer(capture.timer, DISPATCH_TIME_NOW, NSEC_PER_SEC / 30, 2 * NSEC_PER_MSEC);
            __weak OinkWindowCapture *weakCapture = capture;
            dispatch_source_set_event_handler(capture.timer, ^{ [weakCapture encodeLatest]; });
            dispatch_resume(capture.timer);
        });
        return (__bridge_retained void *)capture;
    }
}
void oink_video_keyframe(void *handle) {
    OinkWindowCapture *capture = (__bridge OinkWindowCapture *)handle;
    if (capture) atomic_store(&capture->forceKeyframe, true);
}
void oink_video_stop(void *handle) {
    @autoreleasepool {
        OinkWindowCapture *capture = (__bridge_transfer OinkWindowCapture *)handle;
        [capture stop];
    }
}
void oink_video_free(char *value) { free(value); }
