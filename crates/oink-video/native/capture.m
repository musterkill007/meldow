#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <stdatomic.h>
#import <math.h>
#import <dlfcn.h>
#import <errno.h>
#import <mach/mach_time.h>
#import <signal.h>

typedef struct {
    uint64_t revision;
    double x, y, width_points, height_points;
    uint32_t width, height;
} OinkVideoGeometry;
typedef void (*OinkVideoFrame)(void *, const uint8_t *, size_t, uint32_t,
                              const uint8_t *, size_t, uint64_t, uint64_t,
                              OinkVideoGeometry, uint32_t);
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
static BOOL shareable_owner(pid_t pid, NSString *bundleID) {
    return pid > 0 && pid != getpid()
        && ![bundleID isEqualToString:@"app.meldow.test"]
        && ![bundleID hasPrefix:@"app.meldow.test."];
}
// A window as a person opens it. A question or a file dialog that stops its whole application stands
// on a layer of its own, above the others.
static BOOL window_layer(NSInteger layer) {
    return layer == kCGNormalWindowLevel || layer == kCGModalPanelWindowLevel;
}
static BOOL on_window_layer(NSDictionary *record) {
    return window_layer([record[(id)kCGWindowLayer] integerValue]);
}
static BOOL ordinary(SCWindow *window) {
    pid_t pid = window.owningApplication.processID;
    return window.windowID != 0 && window_layer(window.windowLayer) && valid_rect(window.frame) && pid > 0 && pid != getpid();
}
static BOOL shareable(SCWindow *window) {
    SCRunningApplication *app = window.owningApplication;
    return ordinary(window) && shareable_owner(app.processID, app.bundleIdentifier);
}

@interface OinkContentResult : NSObject
@property dispatch_semaphore_t done;
@property SCShareableContent *content;
@property NSError *error;
@end
@implementation OinkContentResult
@end

// access.rs: the current Screen Recording grant, never a prompt.
extern bool oink_video_recording_allowed(void);
extern bool oink_video_refresh_recording_allowed(void);
static NSString *const RECORDING_REQUIRED =
    @"screen_recording_permission_required: allow Meldow in System Settings > Privacy & Security > Screen Recording";
static NSString *const RECORDING_NEEDS_REOPEN =
    @"screen_recording_reopen_required: reopen Meldow to use the Screen Recording permission";

static SCShareableContent *get_content(char **error) {
    if ([NSThread isMainThread]) {
        set_error(error, @"window capture must run outside the main thread");
        return nil;
    }
    // Asking ScreenCaptureKit without the grant can show the system's prompt.
    if (!oink_video_recording_allowed()) { set_error(error, RECORDING_REQUIRED); return nil; }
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
    if (!result.content) {
        BOOL declined = [result.error.domain isEqualToString:SCStreamErrorDomain]
            && result.error.code == SCStreamErrorUserDeclined;
        // The switch was turned off, or this process has to start again to use it.
        if (declined) set_error(error, oink_video_refresh_recording_allowed() ? RECORDING_NEEDS_REOPEN : RECORDING_REQUIRED);
        else set_error(error, result.error.localizedDescription ?: @"window enumeration failed");
    }
    return result.content;
}

static NSDictionary<NSNumber *, NSValue *> *ax_window_frames(pid_t pid);
static NSDictionary *window_record(CGWindowID windowID);
static BOOL transparent(NSDictionary *record);
static BOOL extension_display(CGDirectDisplayID id);
static CGDirectDisplayID window_display(CGRect frame);

// Lists windows that sharing can actually take: ScreenCaptureKit also reports
// windows no application exposes for control (for example a browser's offscreen
// helper strips), which the share would then reject. With Accessibility, keep
// exactly the windows the owning process exposes by window id, wherever they
// are (background, minimized, Stage Manager strip), and report their real frame
// rather than a strip thumbnail's; full-screen windows stay listed because the
// share explains how to make them movable. Without Accessibility the share itself asks
// for the permission, so the list stays unfiltered. Never offered is a window that its
// application has made transparent in place of closing it.
// `standing` lists what can move when the displays change instead: also the windows
// of Meldow's own interface, but none on an extended display.
static char *listed_windows(BOOL standing, char **error) {
    @autoreleasepool {
        SCShareableContent *content = get_content(error);
        if (!content) return NULL;
        NSMutableArray *windows = [NSMutableArray array];
        NSMutableDictionary<NSNumber *, id> *controllable = [NSMutableDictionary dictionary];
        for (SCWindow *window in content.windows) {
            if (!(standing ? ordinary(window) : shareable(window)) || transparent(window_record(window.windowID))) continue;
            NSNumber *pid = @(window.owningApplication.processID);
            if (!controllable[pid]) controllable[pid] = ax_window_frames(pid.intValue) ?: (id)[NSNull null];
            CGRect frame = window.frame;
            if ([controllable[pid] isKindOfClass:NSDictionary.class]) {
                NSValue *axFrame = ((NSDictionary *)controllable[pid])[@(window.windowID)];
                if (!axFrame) continue;
                frame = axFrame.rectValue;
            }
            if (standing && extension_display(window_display(frame))) continue;
            [windows addObject:@{ @"id": @(window.windowID), @"pid": pid,
                @"app_name": bounded_string(window.owningApplication.applicationName, 1024),
                @"title": bounded_string(window.title, 4096), @"rect": rect_object(frame) }];
            if (windows.count == 256) break;
        }
        return json_string(windows, error);
    }
}
char *oink_video_windows(char **error) { return listed_windows(NO, error); }
char *oink_video_standing_windows(char **error) { return listed_windows(YES, error); }

// Where the monitors of this Mac stand, without any extended display.
char *oink_video_monitors(void) {
    @autoreleasepool {
        CGDirectDisplayID ids[32];
        uint32_t count = 0;
        NSMutableArray *monitors = [NSMutableArray array];
        if (CGGetOnlineDisplayList(32, ids, &count) != kCGErrorSuccess) return NULL;
        for (uint32_t i = 0; i < count; i++) {
            if (!extension_display(ids[i])) [monitors addObject:rect_object(CGDisplayBounds(ids[i]))];
        }
        return json_string(monitors, NULL);
    }
}

// Also of a window that is on no screen: minimized, or of a hidden application.
static NSDictionary *window_record(CGWindowID windowID) {
    const void *number = (const void *)(uintptr_t)windowID;
    CFArrayRef numbers = CFArrayCreate(NULL, &number, 1, NULL);
    NSArray *windows = CFBridgingRelease(CGWindowListCreateDescriptionFromArray(numbers));
    CFRelease(numbers);
    for (NSDictionary *window in windows) {
        if ([window[(id)kCGWindowNumber] unsignedIntValue] == windowID) return window;
    }
    return nil;
}
static BOOL record_rect(NSDictionary *record, CGRect *rect) {
    NSDictionary *bounds = record[(id)kCGWindowBounds];
    return bounds && CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, rect) && valid_rect(*rect);
}
// The windows that are on a screen now, front to back.
static NSArray<NSDictionary *> *visible_windows(void) {
    return CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
}
static BOOL transparent(NSDictionary *record) {
    NSNumber *alpha = record[(id)kCGWindowAlpha];
    return alpha && alpha.doubleValue <= 0;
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
    AXUIElementCopyAttributeValue(app, kAXFocusedWindowAttribute, &focused);
    // A sheet has the focus in place of its window, and a question over that sheet in place of both.
    for (int level = 0; level < 4 && focused && CFGetTypeID(focused) == AXUIElementGetTypeID()
             && !CFEqual(focused, window); level++) {
        CFTypeRef parent = NULL;
        AXUIElementCopyAttributeValue(focused, kAXParentAttribute, &parent);
        CFRelease(focused);
        focused = parent;
    }
    active = focused && CFEqual(focused, window);
    if (focused) CFRelease(focused);
    return active;
}

// ───────────── Window placement (Accessibility) ─────────────

// Error messages start with a stable code the UI maps to localized guidance.
#define WINDOW_UNAVAILABLE @"window_unavailable: the shared window is no longer available"
#define WINDOW_NOT_CONTROLLABLE @"window_not_controllable: the shared window cannot be controlled through Accessibility"

// The AX window's CG window id. Resolved at run time: without the SPI, window
// identity falls back to the CG record, frame and title.
typedef AXError (*OinkGetWindow)(AXUIElementRef, CGWindowID *);
static OinkGetWindow window_id_function(void) {
    static OinkGetWindow function = NULL;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ function = (OinkGetWindow)dlsym(RTLD_DEFAULT, "_AXUIElementGetWindow"); });
    return function;
}

static AXUIElementRef copy_ax_application(pid_t pid) {
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    // A hung application must not stall the picker or the share.
    AXUIElementSetMessagingTimeout(app, 1.0f);
    return app;
}

static CFArrayRef copy_ax_windows(AXUIElementRef app) {
    CFTypeRef value = NULL;
    AXError status = AXUIElementCopyAttributeValue(app, kAXWindowsAttribute, &value);
    if (status != kAXErrorSuccess || !value || CFGetTypeID(value) != CFArrayGetTypeID()) {
        if (value) CFRelease(value);
        return NULL;
    }
    return (CFArrayRef)value;
}

// A window sharing can take: its frame is readable and its position settable.
// The picker and the share use this same test, so the list never offers a
// window the share would then refuse.
static BOOL ax_movable_frame(AXUIElementRef window, CGRect *frame) {
    Boolean settable = false;
    return ax_rect(window, frame)
        && AXUIElementIsAttributeSettable(window, kAXPositionAttribute, &settable) == kAXErrorSuccess && settable;
}

// The mark that the system puts on a shared window belongs to its application and calls itself a dialog.
static BOOL ax_sharing_mark(AXUIElementRef window, CGRect frame) {
    if (frame.size.width >= 100 && frame.size.height >= 60) return NO;
    CFTypeRef subrole = NULL;
    AXUIElementCopyAttributeValue(window, kAXSubroleAttribute, &subrole);
    BOOL dialog = subrole && CFEqual(subrole, kAXDialogSubrole);
    if (subrole) CFRelease(subrole);
    return dialog;
}

// Window id -> AX frame for every window `pid` exposes for control, or nil when
// controllability cannot be determined (no Accessibility trust or no SPI).
static NSDictionary<NSNumber *, NSValue *> *ax_window_frames(pid_t pid) {
    OinkGetWindow getWindow = window_id_function();
    if (!getWindow || !AXIsProcessTrusted() || pid <= 0) return nil;
    NSMutableDictionary<NSNumber *, NSValue *> *frames = [NSMutableDictionary dictionary];
    AXUIElementRef app = copy_ax_application(pid);
    CFArrayRef windows = copy_ax_windows(app);
    for (id candidate in (__bridge NSArray *)windows) {
        CGWindowID windowID = 0;
        if (getWindow((__bridge AXUIElementRef)candidate, &windowID) != kAXErrorSuccess || windowID == 0) continue;
        CGRect frame = CGRectZero;
        if (!ax_movable_frame((__bridge AXUIElementRef)candidate, &frame)
            || ax_sharing_mark((__bridge AXUIElementRef)candidate, frame)) continue;
        frames[@(windowID)] = [NSValue valueWithRect:frame];
    }
    if (windows) CFRelease(windows);
    CFRelease(app);
    return frames;
}

// Locates exactly the AX window behind `windowID` in process `expectedPID`.
// Never substitutes another window. On success the caller owns (and releases)
// *appOut and *windowOut; *frameOut is the window's AX frame. A window whose
// place cannot be set, in full screen for example, is only found without it.
static BOOL copy_ax_window(CGWindowID windowID, pid_t expectedPID, AXUIElementRef *appOut,
                           AXUIElementRef *windowOut, CGRect *frameOut, char **error) {
    if (!AXIsProcessTrusted()) {
        set_error(error, @"accessibility_permission_required: allow Meldow to control this Mac in System Settings > Privacy & Security");
        return NO;
    }
    if (windowID == 0 || expectedPID <= 0 || expectedPID == getpid()) { set_error(error, WINDOW_UNAVAILABLE); return NO; }
    AXUIElementRef app = copy_ax_application(expectedPID);
    CFArrayRef windows = copy_ax_windows(app);
    if (!windows) {
        CFRelease(app);
        // A process that exited has no windows left to share.
        set_error(error, kill(expectedPID, 0) == 0 || errno == EPERM ? WINDOW_NOT_CONTROLLABLE : WINDOW_UNAVAILABLE);
        return NO;
    }
    AXUIElementRef target = NULL;
    OinkGetWindow getWindow = window_id_function();
    if (getWindow) {
        // Window ids are unique, so a missing id means the chosen window is gone
        // (or never was controllable); stage and minimize state do not matter.
        for (id candidate in (__bridge NSArray *)windows) {
            CGWindowID candidateID = 0;
            if (getWindow((__bridge AXUIElementRef)candidate, &candidateID) == kAXErrorSuccess && candidateID == windowID) {
                target = (__bridge AXUIElementRef)candidate; break;
            }
        }
        if (!target) { CFRelease(windows); CFRelease(app); set_error(error, WINDOW_UNAVAILABLE); return NO; }
    } else {
        // Without the SPI: the window's own CG record, then one AX window with
        // the same frame and title in the same process.
        NSDictionary *record = window_record(windowID);
        CGRect expected = CGRectZero;
        if (!record_rect(record, &expected) || [record[(id)kCGWindowOwnerPID] intValue] != expectedPID) {
            CFRelease(windows); CFRelease(app); set_error(error, WINDOW_UNAVAILABLE); return NO;
        }
        NSString *title = record[(id)kCGWindowName] ?: @"";
        NSUInteger matches = 0;
        for (id candidate in (__bridge NSArray *)windows) {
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
            CFRelease(windows); CFRelease(app);
            set_error(error, matches ? @"window_ambiguous: the shared window cannot be identified unambiguously" : WINDOW_NOT_CONTROLLABLE);
            return NO;
        }
    }
    if (frameOut && !ax_movable_frame(target, frameOut)) {
        CFRelease(windows); CFRelease(app); set_error(error, WINDOW_NOT_CONTROLLABLE); return NO;
    }
    CFRetain(target);
    CFRelease(windows);
    *appOut = app;
    *windowOut = target;
    return YES;
}

static BOOL ax_bool(AXUIElementRef element, CFStringRef attribute) {
    CFTypeRef value = NULL;
    AXUIElementCopyAttributeValue(element, attribute, &value);
    BOOL result = value && CFGetTypeID(value) == CFBooleanGetTypeID() && CFBooleanGetValue(value);
    if (value) CFRelease(value);
    return result;
}

// Nobody sees the window until a person asks for it again.
static BOOL ax_away(AXUIElementRef app, AXUIElementRef window) {
    return ax_bool(window, kAXMinimizedAttribute) || ax_bool(app, kAXHiddenAttribute);
}

static AXError ax_set_point(AXUIElementRef window, CGPoint point) {
    AXValueRef value = AXValueCreate(kAXValueCGPointType, &point);
    AXError status = AXUIElementSetAttributeValue(window, kAXPositionAttribute, value);
    CFRelease(value);
    return status;
}

static AXError ax_set_size(AXUIElementRef window, CGSize size) {
    AXValueRef value = AXValueCreate(kAXValueCGSizeType, &size);
    AXError status = AXUIElementSetAttributeValue(window, kAXSizeAttribute, value);
    CFRelease(value);
    return status;
}

// Applications clamp a new size to the screen that currently holds the window,
// so move first, resize on the destination, then settle the final origin. A
// question of an application refuses every size, even the one it has.
static BOOL ax_set_frame(AXUIElementRef window, CGRect frame) {
    AXError a = ax_set_point(window, frame.origin);
    AXError b = ax_set_size(window, frame.size);
    AXError c = ax_set_point(window, frame.origin);
    CGRect now;
    BOOL sized = b == kAXErrorSuccess || b == kAXErrorAttributeUnsupported
        || (ax_rect(window, &now) && CGSizeEqualToSize(now.size, frame.size));
    return a == kAXErrorSuccess && c == kAXErrorSuccess && sized;
}

// Full screen has a Space of its own. The window can be placed again once it has left that.
// Returns whether it was there.
static BOOL ax_leave_full_screen(AXUIElementRef window) {
    CGRect frame;
    if (!ax_bool(window, CFSTR("AXFullScreen"))) return NO;
    AXUIElementSetAttributeValue(window, CFSTR("AXFullScreen"), kCFBooleanFalse);
    for (int attempt = 0; attempt < 60 && !ax_movable_frame(window, &frame); attempt++) [NSThread sleepForTimeInterval:0.05];
    return YES;
}

// Brings the window's application to the front and raises the window, which
// also puts it on the current Stage Manager stage of the display holding it.
static BOOL ax_raise(AXUIElementRef app, AXUIElementRef window) {
    AXError status = AXUIElementSetAttributeValue(app, kAXFrontmostAttribute, kCFBooleanTrue);
    if (status == kAXErrorSuccess) status = AXUIElementPerformAction(window, kAXRaiseAction);
    if (status == kAXErrorSuccess) (void)AXUIElementSetAttributeValue(window, kAXMainAttribute, kCFBooleanTrue);
    BOOL active = NO;
    for (int attempt = 0; status == kAXErrorSuccess && attempt < 20 && !active; attempt++) {
        active = ax_is_focused(app, window);
        if (!active) [NSThread sleepForTimeInterval:0.01];
    }
    return active;
}

static BOOL ax_activate(AXUIElementRef app, AXUIElementRef window) {
    return ax_is_focused(app, window) || ax_raise(app, window);
}

static NSArray *ax_children(id element) {
    CFTypeRef value = NULL;
    AXUIElementCopyAttributeValue((__bridge AXUIElementRef)element, kAXChildrenAttribute, &value);
    id children = CFBridgingRelease(value);
    return [children isKindOfClass:NSArray.class] ? children : @[];
}

// Under Stage Manager a display shows the windows of one application. Those of the others stand
// at its side, where they draw nothing more, and their pictures stand still. The system's own
// action puts each of `windows` that stands at the side of this display beside the shown ones.
// Returns how many.
uint32_t oink_windows_onto_stage(const uint32_t *windows, uint32_t count, double x, double y, double width, double height) {
    @autoreleasepool {
        NSRunningApplication *manager =
            [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.WindowManager"].firstObject;
        if (!count || !manager || !AXIsProcessTrusted()) return 0;
        id app = CFBridgingRelease(copy_ax_application(manager.processIdentifier));
        uint32_t moved = 0;
        for (id display in ax_children(app)) {
            CGRect frame;
            if (!ax_rect((__bridge AXUIElementRef)display, &frame) || !CGRectEqualToRect(frame, CGRectMake(x, y, width, height))) continue;
            for (id side in ax_children(display)) for (id thumbnail in ax_children(side)) {
                CFTypeRef value = NULL;
                AXUIElementCopyAttributeValue((__bridge AXUIElementRef)thumbnail, CFSTR("AXWindowsIDs"), &value);
                id shown = CFBridgingRelease(value);
                BOOL wanted = NO;
                for (uint32_t i = 0; i < count && !wanted && [shown isKindOfClass:NSArray.class]; i++)
                    wanted = [shown containsObject:@(windows[i])];
                if (wanted && AXUIElementPerformAction((__bridge AXUIElementRef)thumbnail, CFSTR("AXAddToStage")) == kAXErrorSuccess)
                    moved++;
            }
        }
        return moved;
    }
}

static BOOL rect_inside(CGRect inner, CGRect outer) {
    return CGRectContainsRect(CGRectInset(outer, -1, -1), inner);
}

// Query the pointer only during a left-button drag. Quartz event and window
// coordinates both use global points, including displays above or left of main.
bool oink_window_left_drag_point(double *x, double *y) {
    if (!CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState, kCGMouseButtonLeft)) return false;
    CGEventRef event = CGEventCreate(NULL);
    if (!event) return false;
    CGPoint point = CGEventGetLocation(event);
    CFRelease(event);
    *x = point.x;
    *y = point.y;
    return isfinite(*x) && isfinite(*y);
}

// Presence alone never grants a frame or permission to send input.
static NSDictionary *owned_window_record(CGWindowID windowID, pid_t expectedPID) {
    if (!windowID || expectedPID <= 0 || expectedPID == getpid()) return nil;
    NSDictionary *record = window_record(windowID);
    return [record[(id)kCGWindowOwnerPID] intValue] == expectedPID ? record : nil;
}

enum { OinkWindowUnclear, OinkWindowAway, OinkWindowClosed, OinkWindowHidden };

// Why nobody sees the window. That stays unclear while its application is busy. Many applications
// keep a window that was closed. They no longer name it, or have only made it transparent. Nor do
// they name one whose display shows another Space, see `oink_leave_full_screen`.
int32_t oink_window_absence(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        NSDictionary *record = owned_window_record(windowID, expectedPID);
        if (!record) return OinkWindowClosed;
        AXUIElementRef app = NULL, window = NULL;
        char *problem = NULL;
        if (copy_ax_window(windowID, expectedPID, &app, &window, NULL, &problem)) {
            BOOL away = ax_away(app, window);
            CFRelease(window); CFRelease(app);
            return away ? OinkWindowAway : transparent(record) ? OinkWindowHidden : OinkWindowUnclear;
        }
        BOOL named = problem && ![@(problem) isEqualToString:WINDOW_UNAVAILABLE];
        free(problem);
        return named || [record[(id)kCGWindowIsOnscreen] boolValue] ? OinkWindowUnclear : OinkWindowClosed;
    }
}

typedef NS_ENUM(NSInteger, OinkWindowFrameSource) {
    OinkServerFrame,
    OinkPreferApplicationFrame,
    OinkRequireApplicationFrame,
};

static BOOL shareable_record(NSDictionary *record) {
    pid_t pid = [record[(id)kCGWindowOwnerPID] intValue];
    if (pid <= 0 || !on_window_layer(record)) return NO;
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    return app && shareable_owner(pid, app.bundleIdentifier);
}

// Render only the selected application's own icon. No window image,
// document thumbnail or filesystem path crosses the picker boundary.
static char *icon_png(NSImage *image, uint32_t edge) {
    if (!image || edge < 16 || edge > 256) return NULL;
    NSRect proposed = NSMakeRect(0, 0, edge, edge);
    CGImageRef source = [image CGImageForProposedRect:&proposed context:nil hints:nil];
    if (!source) return NULL;
    CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (!rgb) return NULL;
    CGContextRef context = CGBitmapContextCreate(NULL, edge, edge, 8, edge * 4, rgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
    CGColorSpaceRelease(rgb);
    if (!context) return NULL;
    CGContextSetInterpolationQuality(context, kCGInterpolationHigh);
    CGContextDrawImage(context, CGRectMake(0, 0, edge, edge), source);
    CGImageRef scaled = CGBitmapContextCreateImage(context);
    CGContextRelease(context);
    if (!scaled) return NULL;
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:scaled];
    CGImageRelease(scaled);
    NSData *data = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    if (!data.length || data.length > 32768) return NULL;
    return strdup([data base64EncodedStringWithOptions:0].UTF8String);
}

char *oink_window_icon_png(uint32_t windowID, int32_t expectedPID, uint32_t edge) {
    @autoreleasepool {
        NSDictionary *record = owned_window_record(windowID, expectedPID);
        if (!shareable_record(record)) return NULL;
        NSRunningApplication *owner = [NSRunningApplication runningApplicationWithProcessIdentifier:expectedPID];
        return icon_png(owner.icon, edge);
    }
}

static NSDictionary *window_object(NSDictionary *record, CGRect frame) {
    return @{ @"id": record[(id)kCGWindowNumber], @"pid": record[(id)kCGWindowOwnerPID],
        @"app_name": bounded_string(record[(id)kCGWindowOwnerName], 1024),
        @"title": bounded_string(record[(id)kCGWindowName], 4096),
        @"rect": rect_object(frame) };
}

// WindowServer snapshots are cheap enough to poll during a drag. Do not
// enumerate every application's AX windows or restart a shareable-content
// enumeration on the input path. Capture rechecks both IDs with ScreenCaptureKit.
static char *window_json(NSDictionary *record, OinkWindowFrameSource source) {
    pid_t pid = [record[(id)kCGWindowOwnerPID] intValue];
    CGWindowID wid = [record[(id)kCGWindowNumber] unsignedIntValue];
    CGRect frame;
    if (!wid || !on_window_layer(record)) return NULL;
    if (source != OinkRequireApplicationFrame && !record_rect(record, &frame)) return NULL;
    // WindowServer reports a Stage Manager thumbnail for a shelved
    // window. Preserve the actual document size and return position.
    if (source != OinkServerFrame) {
        AXUIElementRef owner = NULL, target = NULL;
        CGRect document;
        if (copy_ax_window(wid, pid, &owner, &target, &document, NULL)) {
            // A minimized or a transparent window keeps its frame, but nobody sees it.
            BOOL away = source == OinkRequireApplicationFrame && (transparent(record) || ax_away(owner, target));
            frame = document;
            CFRelease(target);
            CFRelease(owner);
            if (away) return NULL;
        } else if (source == OinkRequireApplicationFrame) {
            // Never mistake a Stage Manager thumbnail for a user drag home.
            return NULL;
        }
    }
    return json_string(window_object(record, frame), NULL);
}

char *oink_window_info(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        NSDictionary *record = owned_window_record(windowID, expectedPID);
        return shareable_record(record) ? window_json(record, OinkPreferApplicationFrame) : NULL;
    }
}

char *oink_window_observed(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        return window_json(owned_window_record(windowID, expectedPID), OinkRequireApplicationFrame);
    }
}

// Where the window stands on the screen, without asking its application.
char *oink_window_shown(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        return window_json(owned_window_record(windowID, expectedPID), OinkServerFrame);
    }
}

// The focused AX object can be a different proxy on every query. Compare the
// actual window number in the verified process, without activating that process.
static BOOL phone_focus(AXUIElementRef app, OinkGetWindow getWindow, CGWindowID wid) {
    if (!ax_bool(app, kAXFrontmostAttribute)) return NO;
    CFTypeRef focused = NULL;
    AXUIElementCopyAttributeValue(app, kAXFocusedWindowAttribute, &focused);
    CGWindowID current = 0;
    BOOL matches = focused && CFGetTypeID(focused) == AXUIElementGetTypeID()
        && getWindow(focused, &current) == kAXErrorSuccess && current == wid;
    if (focused) CFRelease(focused);
    return matches;
}

bool oink_phone_window_focused(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        OinkGetWindow getWindow = window_id_function();
        NSDictionary *record = owned_window_record(windowID, expectedPID);
        if (!getWindow || !AXIsProcessTrusted() || ![record[(id)kCGWindowIsOnscreen] boolValue]
            || transparent(record) || !on_window_layer(record)) return false;
        AXUIElementRef app = AXUIElementCreateApplication(expectedPID);
        AXUIElementSetMessagingTimeout(app, 0.04f);
        BOOL focused = phone_focus(app, getWindow, windowID);
        CFRelease(app);
        return focused;
    }
}

// WindowServer can report the Stage Manager thumbnail instead of the original
// document. A different Space can lack an on-screen flag altogether. Neither
// means that the person has minimized the window or hidden the app.
enum { OinkPhoneWait, OinkPhoneServer, OinkPhoneDocument };
uint32_t oink_phone_frame_source(bool onScreen, bool canInspect, bool focused, bool hidden) {
    if (hidden) return OinkPhoneWait;
    if (onScreen && (focused || !canInspect)) return OinkPhoneServer;
    return canInspect ? OinkPhoneDocument : OinkPhoneWait;
}

// Query only the selected process, off the main thread. A busy app must not
// tie up the phone's control channel or cause a resize to a strip thumbnail.
static BOOL phone_document(AXUIElementRef app, OinkGetWindow getWindow, CGWindowID wid, CGRect *frame) {
    NSTimeInterval deadline = NSProcessInfo.processInfo.systemUptime + 0.08;
    CFArrayRef windows = copy_ax_windows(app);
    BOOL found = NO;
    for (id candidate in (__bridge NSArray *)windows) {
        if (NSProcessInfo.processInfo.systemUptime >= deadline) break;
        AXUIElementRef window = (__bridge AXUIElementRef)candidate;
        AXUIElementSetMessagingTimeout(window, 0.04f);
        CGWindowID number = 0;
        if (getWindow(window, &number) != kAXErrorSuccess || number != wid) continue;
        found = !ax_away(app, window) && ax_rect(window, frame);
        break;
    }
    if (windows) CFRelease(windows);
    return found;
}

char *oink_phone_window(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        NSDictionary *record = owned_window_record(windowID, expectedPID);
        if (!record || !on_window_layer(record) || transparent(record)) return NULL;
        NSRunningApplication *owner = [NSRunningApplication runningApplicationWithProcessIdentifier:expectedPID];
        if (!owner || !shareable_owner(expectedPID, owner.bundleIdentifier)) return NULL;
        BOOL shown = [record[(id)kCGWindowIsOnscreen] boolValue];
        OinkGetWindow getWindow = window_id_function();
        AXUIElementRef app = getWindow && AXIsProcessTrusted() ? AXUIElementCreateApplication(expectedPID) : NULL;
        if (app) AXUIElementSetMessagingTimeout(app, 0.04f);
        BOOL focused = shown && app && phone_focus(app, getWindow, windowID);
        uint32_t source = oink_phone_frame_source(shown, app != NULL, focused, owner.hidden);
        CGRect frame = CGRectZero;
        BOOL document = source == OinkPhoneDocument && phone_document(app, getWindow, windowID, &frame);
        if (app) CFRelease(app);
        if (source == OinkPhoneServer) return window_json(record, OinkServerFrame);
        return document ? json_string(window_object(record, frame), NULL) : NULL;
    }
}

// The windows of applications that stand on the display rectangle right now,
// also their dialogs and pop-ups. No application is asked.
char *oink_windows_on(double x, double y, double width, double height) {
    @autoreleasepool {
        CGRect display = CGRectMake(x, y, width, height);
        NSMutableArray *windows = [NSMutableArray array];
        for (NSDictionary *record in visible_windows()) {
            CGRect frame;
            if (record_rect(record, &frame) && !transparent(record)
                && CGRectContainsPoint(display, CGPointMake(CGRectGetMidX(frame), CGRectGetMidY(frame)))
                && shareable_record(record)) [windows addObject:window_object(record, frame)];
        }
        return json_string(windows, NULL);
    }
}

// A window that a person opens and closes, or one that asks a question. A sheet, a menu, a list of
// suggestions or a palette is part of the window it is used in, and so is the sharing mark.
bool oink_window_stands_alone(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        AXUIElementRef app = NULL, window = NULL;
        CGRect frame;
        // Accessibility names neither menus nor sheets among the windows of an application.
        if (!copy_ax_window(windowID, expectedPID, &app, &window, &frame, NULL)) return false;
        CFTypeRef subrole = NULL;
        AXUIElementCopyAttributeValue(window, kAXSubroleAttribute, &subrole);
        BOOL alone = subrole && !ax_sharing_mark(window, frame)
            && (CFEqual(subrole, kAXStandardWindowSubrole) || CFEqual(subrole, kAXDialogSubrole));
        if (subrole) CFRelease(subrole);
        CFRelease(window); CFRelease(app);
        return alone;
    }
}

// A transparent status overlay can cover the whole display in the Quartz
// list even though it ignores clicks. Ask accessibility for the actual hit.
// A menu, popup or another process must never select the window behind it.
static CGWindowID hit_window(CGPoint point, pid_t *owner) {
    OinkGetWindow identify = window_id_function();
    if (!identify || !AXIsProcessTrusted()) return 0;
    AXUIElementRef system = AXUIElementCreateSystemWide();
    AXUIElementSetMessagingTimeout(system, 0.15f);
    AXUIElementRef hit = NULL;
    AXUIElementCopyElementAtPosition(system, point.x, point.y, &hit);
    CFRelease(system);
    if (!hit) return 0;
    CFTypeRef window = NULL;
    AXUIElementGetPid(hit, owner);
    AXUIElementCopyAttributeValue(hit, kAXWindowAttribute, &window);
    CGWindowID wid = 0;
    AXUIElementRef target = window && CFGetTypeID(window) == AXUIElementGetTypeID()
        ? (AXUIElementRef)window : hit;
    if (identify(target, &wid) != kAXErrorSuccess) wid = 0;
    if (window) CFRelease(window);
    CFRelease(hit);
    return wid;
}

// The topmost window at the point. One of the process `own` counts at any level.
static NSDictionary *record_at(CGPoint point, pid_t own) {
    for (NSDictionary *record in visible_windows()) {
        CGRect frame;
        if (!record_rect(record, &frame) || !CGRectContainsPoint(frame, point) || transparent(record)) continue;
        if (on_window_layer(record) || [record[(id)kCGWindowOwnerPID] intValue] == own) return record;
        pid_t owner = 0;
        CGWindowID wid = hit_window(point, &owner);
        if (!wid || owner <= 0) return nil;
        NSDictionary *target = window_record(wid);
        return [target[(id)kCGWindowOwnerPID] intValue] == owner && record_rect(target, &frame)
            && CGRectContainsPoint(frame, point) ? target : nil;
    }
    return nil;
}

char *oink_window_at_point(double x, double y) {
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y)) return NULL;
        NSDictionary *record = record_at(CGPointMake(x, y), 0);
        return shareable_record(record) ? window_json(record, OinkServerFrame) : NULL;
    }
}

// Whether a click at this point goes to the window or to what has been opened over it, which its
// picture shows as well: a menu, a sheet, the list of an input method. The window has the focus.
bool oink_window_takes(uint32_t windowID, int32_t expectedPID, double x, double y) {
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y)) return false;
        NSDictionary *record = record_at(CGPointMake(x, y), expectedPID);
        CGWindowID wid = [record[(id)kCGWindowNumber] unsignedIntValue];
        if (!record || wid == windowID || !on_window_layer(record)) return record != nil;
        return [record[(id)kCGWindowOwnerPID] intValue] == expectedPID && !oink_window_stands_alone(wid, expectedPID);
    }
}

// Out of the Dock again, without bringing its application to the front.
void oink_window_unminimize(uint32_t windowID, int32_t expectedPID) {
    @autoreleasepool {
        AXUIElementRef app = NULL, window = NULL;
        if (!copy_ax_window(windowID, expectedPID, &app, &window, NULL, NULL)) return;
        if (ax_bool(app, kAXHiddenAttribute)) AXUIElementSetAttributeValue(app, kAXHiddenAttribute, kCFBooleanFalse);
        AXUIElementSetAttributeValue(window, kAXMinimizedAttribute, kCFBooleanFalse);
        CFRelease(window); CFRelease(app);
    }
}

// Ends the full screen on a display, which hides every other window there. Returns whether there
// was one.
bool oink_leave_full_screen(double x, double y, double width, double height) {
    @autoreleasepool {
        CGRect display = CGRectMake(x, y, width, height), frame;
        BOOL left = NO;
        for (NSDictionary *record in visible_windows()) {
            if (!on_window_layer(record) || !record_rect(record, &frame) || !rect_inside(frame, display)
                || fabs(frame.size.width - width) > 1) continue;
            CGWindowID windowID = [record[(id)kCGWindowNumber] unsignedIntValue];
            AXUIElementRef app = NULL, window = NULL;
            if (!copy_ax_window(windowID, [record[(id)kCGWindowOwnerPID] intValue], &app, &window, NULL, NULL)) continue;
            left |= ax_leave_full_screen(window);
            CFRelease(window); CFRelease(app);
        }
        return left;
    }
}

bool oink_window_focus(uint32_t windowID, int32_t expectedPID, bool activate) {
    @autoreleasepool {
        AXUIElementRef app = NULL, window = NULL;
        if (!copy_ax_window(windowID, expectedPID, &app, &window, NULL, NULL)) return false;
        BOOL ok = !ax_bool(window, kAXMinimizedAttribute)
            && (activate ? ax_activate(app, window) : ax_is_focused(app, window));
        CFRelease(window); CFRelease(app);
        return ok;
    }
}

// Validate frame and focus on the same AX object. In particular, scrolling
// must not enumerate the same application's windows for each separate check.
bool oink_window_ensure_focus(uint32_t windowID, int32_t expectedPID,
                              double x, double y, double width, double height) {
    @autoreleasepool {
        CGRect expected = CGRectMake(x, y, width, height), frame;
        if (!valid_rect(expected) || !shareable_record(owned_window_record(windowID, expectedPID))) return false;
        AXUIElementRef app = NULL, window = NULL;
        if (!copy_ax_window(windowID, expectedPID, &app, &window, &frame, NULL)) return false;
        BOOL ok = CGRectEqualToRect(frame, expected) && !ax_bool(window, kAXMinimizedAttribute);
        if (ok && !ax_is_focused(app, window)) {
            // Raising a window can move it between stages. Old coordinates
            // must not become actionable until the owner sends a new revision.
            ok = ax_raise(app, window) && ax_rect(window, &frame) && CGRectEqualToRect(frame, expected);
        }
        CFRelease(window); CFRelease(app);
        return ok;
    }
}

// Use the display containing most of the window, even when a drag overlaps
// displays with different backing scales.
static CGDirectDisplayID window_display(CGRect frame) {
    CGDirectDisplayID ids[32];
    uint32_t n = 0;
    if (CGGetDisplaysWithRect(frame, 32, ids, &n) != kCGErrorSuccess) return 0;
    CGDirectDisplayID best = 0;
    CGFloat area = 0;
    for (uint32_t i = 0; i < n; i++) {
        CGRect shared = CGRectIntersection(frame, CGDisplayBounds(ids[i]));
        CGFloat overlap = shared.size.width * shared.size.height;
        if (overlap > area) { best = ids[i]; area = overlap; }
    }
    return best;
}

double oink_window_scale(double x, double y, double width, double height) {
    CGRect frame = CGRectMake(x, y, width, height);
    if (!valid_rect(frame)) return 0;
    CGDirectDisplayID display = window_display(frame);
    if (!display) return 0;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display);
    if (!mode) return 0;
    size_t points = CGDisplayModeGetWidth(mode);
    double scale = points ? (double)CGDisplayModeGetPixelWidth(mode) / points : 0;
    CGDisplayModeRelease(mode);
    return scale;
}

// The window with this lower right corner and size, as far as it fits below the menu bar.
static CGRect corner_frame(CGPoint corner, CGSize size, CGRect display) {
    double width = fmin(size.width, corner.x - display.origin.x);
    double height = fmin(size.height, corner.y - display.origin.y - 32);
    return CGRectMake(corner.x - width, corner.y - height, width, height);
}

// Where a shared window stands on its display: in the lower right corner, `place` steps away from
// it. macOS keeps menus on the display. Here they stay inside the window too, and its picture holds
// nothing that lies outside. An application stops drawing a window that others cover completely, so
// the owner puts each one as many steps away as there are smaller ones. That leaves a strip of it
// free. In the last rows of the display the pointer would bring the Dock.
static CGRect row_frame(CGSize size, CGRect display, uint32_t place) {
    double away = place * 8.0;
    return corner_frame(CGPointMake(CGRectGetMaxX(display) - away, CGRectGetMaxY(display) - 4 - away), size, display);
}

// An application may take another size, a terminal for example whole lines. The lower right corner
// stands where it was asked for all the same.
static BOOL ax_set_corner_frame(AXUIElementRef window, CGRect frame) {
    if (!valid_rect(frame) || !ax_set_frame(window, frame)) return NO;
    CGRect taken;
    if (ax_rect(window, &taken) && !CGSizeEqualToSize(taken.size, frame.size))
        ax_set_point(window, CGPointMake(CGRectGetMaxX(frame) - taken.size.width, CGRectGetMaxY(frame) - taken.size.height));
    return YES;
}

// Returns whether the window had to move.
bool oink_window_park(uint32_t windowID, int32_t expectedPID, uint32_t place) {
    @autoreleasepool {
        AXUIElementRef app = NULL, window = NULL;
        CGRect now;
        if (!copy_ax_window(windowID, expectedPID, &app, &window, &now, NULL)) return false;
        BOOL moved = NO;
        CGDirectDisplayID display = window_display(now);
        if (display && !ax_bool(window, CFSTR("AXFullScreen")) && !ax_bool(window, kAXMinimizedAttribute)) {
            CGRect target = row_frame(now.size, CGDisplayBounds(display), place);
            moved = !CGRectEqualToRect(now, target) && ax_set_corner_frame(window, target);
        }
        CFRelease(window); CFRelease(app);
        return moved;
    }
}

bool oink_window_resize(uint32_t windowID, int32_t expectedPID, double width, double height) {
    @autoreleasepool {
        if (!valid_rect(CGRectMake(0, 0, width, height))) return false;
        AXUIElementRef app = NULL, window = NULL;
        CGRect before;
        if (!copy_ax_window(windowID, expectedPID, &app, &window, &before, NULL)) return false;
        BOOL ok = NO;
        CGDirectDisplayID display = window_display(before);
        if (display && !ax_bool(window, CFSTR("AXFullScreen")) && !ax_bool(window, kAXMinimizedAttribute)) {
            // The window keeps its corner. The owner reads back the accepted frame.
            CGPoint corner = CGPointMake(CGRectGetMaxX(before), CGRectGetMaxY(before));
            ok = ax_set_corner_frame(window, corner_frame(corner, CGSizeMake(width, height), CGDisplayBounds(display)));
        }
        CFRelease(window); CFRelease(app);
        return ok;
    }
}

// Moves one window onto the display rectangle (global points), keeps its size
// unless it does not fit and returns its previous frame. One from another
// display is activated there.
char *oink_window_move_to_display(uint32_t windowID, int32_t expectedPID, double x, double y,
                                  double width, double height, char **error) {
    @autoreleasepool {
        CGRect display = CGRectMake(x, y, width, height);
        if (!valid_rect(display)) { set_error(error, @"invalid virtual display bounds"); return NULL; }
        AXUIElementRef app = NULL, window = NULL;
        CGRect original = CGRectZero;
        // AX reports the real frame even for a Stage Manager thumbnail.
        if (!copy_ax_window(windowID, expectedPID, &app, &window, &original, error)) return NULL;
        char *result = NULL;
        do {
            if (ax_bool(window, CFSTR("AXFullScreen"))) {
                set_error(error, @"window_full_screen: exit full screen on the Mac before sharing this window"); break;
            }
            if (ax_bool(window, kAXMinimizedAttribute)) {
                AXUIElementSetAttributeValue(window, kAXMinimizedAttribute, kCFBooleanFalse);
                [NSThread sleepForTimeInterval:0.3];
            }
            if (!ax_set_corner_frame(window, row_frame(original.size, display, 0))) {
                ax_set_frame(window, original);
                set_error(error, @"window_move_failed: the shared window could not be moved"); break;
            }
            CGRect placed = CGRectZero;
            BOOL moved = NO;
            for (int attempt = 0; attempt < 50 && !moved; attempt++) {
                [NSThread sleepForTimeInterval:0.02];
                moved = ax_rect(window, &placed) && rect_inside(placed, display);
            }
            if (!moved) {
                ax_set_frame(window, original);
                set_error(error, @"window_move_failed: the shared window did not move to the extended display"); break;
            }
            // Stage Manager shelves a window that just changed displays until its
            // application is activated there.
            if (!rect_inside(original, display)) ax_activate(app, window);
            result = json_string(rect_object(original), error);
        } while (0);
        CFRelease(window); CFRelease(app);
        return result;
    }
}

// Restores a window to a previous frame. Missing windows are not an error:
// they may have been closed during the share.
bool oink_window_restore(uint32_t windowID, int32_t expectedPID, double x, double y, double width, double height) {
    @autoreleasepool {
        CGRect frame = CGRectMake(x, y, width, height);
        if (!valid_rect(frame)) return false;
        AXUIElementRef app = NULL, window = NULL;
        if (!copy_ax_window(windowID, expectedPID, &app, &window, NULL, NULL)) return false;
        ax_leave_full_screen(window);
        // The monitor that it stood on is gone, or the screen that nobody sees has taken its place.
        CGDirectDisplayID display = window_display(frame);
        if (!display || extension_display(display)) frame.origin = CGPointZero;
        BOOL ok = ax_set_frame(window, frame);
        CFRelease(window); CFRelease(app);
        return ok;
    }
}

// ───────────── Virtual display (private CoreGraphics API) ─────────────

@class CGVirtualDisplay;
@interface CGVirtualDisplayDescriptor : NSObject
@property (retain, nonatomic) dispatch_queue_t queue;
@property (retain, nonatomic) NSString *name;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int vendorID;
@end
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(NSUInteger)width height:(NSUInteger)height refreshRate:(CGFloat)refreshRate;
@end
@interface CGVirtualDisplaySettings : NSObject
@property (retain, nonatomic) NSArray *modes;
@property (nonatomic) unsigned int hiDPI;
@end
@interface CGVirtualDisplay : NSObject
@property (readonly, nonatomic) CGDirectDisplayID displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@end

typedef struct { double x, y, width, height; } OinkRect;

static const uint32_t OinkMinPoints[2] = { 640, 400 };
static const uint32_t OinkMaxSide = 4096;
static const uint32_t OinkDefaultFps = 60;

static bool valid_fps(uint32_t fps) {
    return fps >= 30 && fps <= 240;
}

// A zero rate is unknown on some macOS versions. It may keep the legacy 60 Hz
// configuration usable, but cannot establish support for a different rate.
bool oink_video_refresh_matches(double reported, uint32_t requested) {
    if (!valid_fps(requested)) return false;
    if (reported == 0) return requested == OinkDefaultFps;
    return isfinite(reported) && round(reported) == requested;
}

// Portrait and ultrawide displays share the 4K pixel budget. Include partially
// filled H.264 macroblocks in both of the level 5.2 limits at 60 Hz.
bool oink_video_valid_pixels(uint32_t width, uint32_t height) {
    if (width < 2 || height < 2 || width > OinkMaxSide || height > OinkMaxSide
        || width * height > 3840 * 2160) return false;
    uint32_t blocks = ((width + 15) / 16) * ((height + 15) / 16);
    return blocks <= 36864 && blocks * 60 <= 2073600;
}

static BOOL mode_matches(CGDisplayModeRef mode, uint32_t width, uint32_t height, uint32_t density, uint32_t hz) {
    return mode && CGDisplayModeGetWidth(mode) == width && CGDisplayModeGetHeight(mode) == height
        && CGDisplayModeGetPixelWidth(mode) == width * density && CGDisplayModeGetPixelHeight(mode) == height * density
        && oink_video_refresh_matches(CGDisplayModeGetRefreshRate(mode), hz);
}

// CoreGraphics refreshes display modes and bounds for this process through the
// main run loop; configuration and mode queries therefore run there. Never
// blocks forever: a busy main thread degrades to the 1x fallback.
static BOOL on_main(double seconds, dispatch_block_t block) {
    if ([NSThread isMainThread]) { block(); return YES; }
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    dispatch_async(dispatch_get_main_queue(), ^{ block(); dispatch_semaphore_signal(done); });
    return dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * NSEC_PER_SEC))) == 0;
}

@interface OinkVirtualScreen : NSObject
@property (strong) CGVirtualDisplay *display;
@property CGDirectDisplayID displayID;
/// Committed mode, independent of the video encoder's rate.
@property uint32_t refreshRate;
/// Keeps the Mac's displays from idle sleep while the extended display exists.
@property IOPMAssertionID awake;
@end
// On a Mac with a 60 Hz built-in panel, verified 90–120 Hz virtual modes
// still produced only 60 window updates/s. At 121 Hz WindowServer switched
// to its faster cadence. Only overclock the virtual source clock; the video
// scheduler remains capped by the viewer and H.264 budget.
uint32_t oink_vdisplay_source_hz(uint32_t fps) {
    return fps > OinkDefaultFps && fps <= 120 ? 121 : fps;
}

@implementation OinkVirtualScreen
// Idle display sleep turns the extended display off with the Mac's own screens,
// which ends its capture ("no display or window to capture") and the session,
// while someone may be watching it on the other computer without touching the
// Mac. Putting the Mac or its displays to sleep on purpose still ends it.
- (BOOL)keepAwake {
    if (self.awake != kIOPMNullAssertionID) return YES;
    IOPMAssertionID awake = kIOPMNullAssertionID;
    if (IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleDisplaySleep, kIOPMAssertionLevelOn,
            CFSTR("Meldow extended display"), &awake) != kIOReturnSuccess) return NO;
    self.awake = awake;
    return YES;
}
- (void)allowSleep {
    IOPMAssertionID awake = self.awake;
    self.awake = kIOPMNullAssertionID;
    if (awake != kIOPMNullAssertionID) IOPMAssertionRelease(awake);
}
- (void)dealloc {
    [self allowSleep];
}
- (CGVirtualDisplaySettings *)settingsWidth:(uint32_t)width height:(uint32_t)height hiDPI:(BOOL)hiDPI hz:(uint32_t)hz {
    Class settingsClass = NSClassFromString(@"CGVirtualDisplaySettings");
    Class modeClass = NSClassFromString(@"CGVirtualDisplayMode");
    CGVirtualDisplaySettings *settings = [settingsClass new];
    settings.hiDPI = hiDPI ? 1 : 0;
    NSMutableArray *modes = [NSMutableArray array];
    for (int scale = hiDPI ? 2 : 1; scale >= 1; scale--) {
        CGVirtualDisplayMode *mode = [[modeClass alloc] initWithWidth:width * scale height:height * scale refreshRate:hz];
        if (!mode) return nil;
        [modes addObject:mode];
    }
    settings.modes = modes;
    return settings;
}
// Main thread only. Re-commits the display at its current origin, which makes
// CoreGraphics publish the display's new mode list to this process.
// Never move a virtual display from the process that owns it: WindowServer then
// waits on this process's main thread, which is blocked inside the transaction,
// and a display released in that state stays registered until logout.
- (void)publishModes {
    CGRect own = CGDisplayBounds(self.displayID);
    if (own.size.width <= 0) return;
    CGDisplayConfigRef config = NULL;
    if (CGBeginDisplayConfiguration(&config) != kCGErrorSuccess) return;
    CGConfigureDisplayOrigin(config, self.displayID, (int32_t)lround(own.origin.x), (int32_t)lround(own.origin.y));
    CGCompleteDisplayConfiguration(config, kCGConfigureForSession);
}
// Main thread only. Select by both logical and backing dimensions.
- (BOOL)selectWidth:(uint32_t)width height:(uint32_t)height density:(uint32_t)density hz:(uint32_t)hz {
    NSDictionary *options = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
    CFArrayRef all = CGDisplayCopyAllDisplayModes(self.displayID, (__bridge CFDictionaryRef)options);
    CGDisplayModeRef pick = NULL;
    for (CFIndex i = 0; all && i < CFArrayGetCount(all); i++) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(all, i);
        if (mode_matches(mode, width, height, density, hz)) {
            pick = mode; break;
        }
    }
    BOOL ok = NO;
    if (pick) {
        CGDisplayConfigRef config = NULL;
        if (CGBeginDisplayConfiguration(&config) == kCGErrorSuccess) {
            CGConfigureDisplayWithDisplayMode(config, self.displayID, pick, NULL);
            ok = CGCompleteDisplayConfiguration(config, kCGConfigureForSession) == kCGErrorSuccess;
        }
    }
    if (all) CFRelease(all);
    return ok;
}
- (BOOL)matchesWidth:(uint32_t)width height:(uint32_t)height density:(uint32_t)density hz:(uint32_t)hz {
    CGRect bounds = CGDisplayBounds(self.displayID);
    if (lround(bounds.size.width) != width || lround(bounds.size.height) != height) return NO;
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(self.displayID);
    BOOL matches = mode_matches(mode, width, height, density, hz);
    if (mode) CGDisplayModeRelease(mode);
    return matches;
}
// Even a single 1x mode can produce several scaled system modes. A 2560x1384
// request, for instance, can default to 1280x692 until explicitly selected.
- (BOOL)setWidth:(uint32_t)width height:(uint32_t)height density:(uint32_t)density hz:(uint32_t)hz {
    CGVirtualDisplaySettings *settings = [self settingsWidth:width height:height hiDPI:density == 2 hz:hz];
    if (!settings || ![self.display applySettings:settings]) return NO;
    int attempts = hz == OinkDefaultFps ? 30 : 10;
    for (int attempt = 0; attempt < attempts; attempt++) {
        [NSThread sleepForTimeInterval:0.1];
        __block BOOL selected = NO;
        if (!on_main(2.0, ^{
            [self publishModes];
            selected = [self matchesWidth:width height:height density:density hz:hz];
            if (!selected && [self selectWidth:width height:height density:density hz:hz])
                selected = [self matchesWidth:width height:height density:density hz:hz];
        })) return NO;
        if (selected) {
            self.refreshRate = hz;
            return YES;
        }
    }
    return NO;
}
- (uint32_t)applyWidth:(uint32_t)width height:(uint32_t)height density:(uint32_t)density hz:(uint32_t)hz error:(char **)error {
    if (density == 2 && !oink_video_valid_pixels(width * 2, height * 2)) density = 1;
    uint32_t sourceHz = oink_vdisplay_source_hz(hz);
    if (sourceHz != hz && [self setWidth:width height:height density:density hz:sourceHz]) return density;
    // Keep HiDPI at 60 Hz in preference to falling back to a 1x desktop.
    if (hz != OinkDefaultFps && [self setWidth:width height:height density:density hz:hz]) return density;
    if (density == 2 && [self setWidth:width height:height density:2 hz:OinkDefaultFps]) return 2;
    if ([self setWidth:width height:height density:1 hz:OinkDefaultFps]) return 1;
    set_error(error, @"virtual display did not reach its resolution");
    return 0;
}
@end

// A different vendor/product pair gives Meldow its own stable display UUIDs.
static const uint32_t OinkDisplayVendor = 0x4d454c; // MEL
static const uint32_t MeldowDisplayModel = 0x5753; // WS

// Never acquire an upstream screen. A previous owner stuck in a display
// transaction can still block Quartz, and is not a destination for windows.
static BOOL extension_display(CGDirectDisplayID id) {
    uint32_t vendor = CGDisplayVendorNumber(id);
    uint32_t model = CGDisplayModelNumber(id);
    return (vendor == OinkDisplayVendor && model == MeldowDisplayModel)
        || (vendor == 0x4f494e && model == 0x5653);
}

// An extension display left online by a process that died mid-configuration cannot be
// removed until logout, and display transactions touching it never complete.
// Do not treat a different product’s active session as a stale display.
typedef enum { ScreenCheckFailed, ScreenFree, ScreenOccupied, ScreenStale } ScreenStatus;
static ScreenStatus virtual_display_status(void) {
    __block ScreenStatus status = ScreenCheckFailed;
    BOOL done = on_main(2.0, ^{
        CGDirectDisplayID ids[32];
        uint32_t n = 0;
        if (CGGetOnlineDisplayList(32, ids, &n) != kCGErrorSuccess) return;
        ScreenStatus found = ScreenFree;
        for (uint32_t i = 0; i < n; i++) {
            if (!extension_display(ids[i])) continue;
            if (CGDisplayVendorNumber(ids[i]) == OinkDisplayVendor) {
                found = ScreenStale;
                break;
            }
            found = ScreenOccupied;
        }
        status = found;
    });
    return done ? status : ScreenCheckFailed;
}

static BOOL valid_points(uint32_t width, uint32_t height) {
    return width >= OinkMinPoints[0] && height >= OinkMinPoints[1] && oink_video_valid_pixels(width, height);
}

// macOS picks the initial position. Subsequent changes use a separate Quartz writer.
void *oink_vdisplay_create(uint32_t serial, uint32_t width, uint32_t height, uint32_t *displayID, char **error) {
    @autoreleasepool {
        if ([NSThread isMainThread]) { set_error(error, @"virtual displays must be created outside the main thread"); return NULL; }
        Class descriptorClass = NSClassFromString(@"CGVirtualDisplayDescriptor");
        Class displayClass = NSClassFromString(@"CGVirtualDisplay");
        if (!descriptorClass || !displayClass || !NSClassFromString(@"CGVirtualDisplaySettings")
            || !NSClassFromString(@"CGVirtualDisplayMode")) {
            set_error(error, @"virtual_display_unavailable: this macOS version does not support extended displays");
            return NULL;
        }
        if (!valid_points(width, height) || !displayID) {
            set_error(error, @"invalid virtual display request"); return NULL;
        }
        ScreenStatus status = virtual_display_status();
        if (status != ScreenFree) {
            if (status == ScreenOccupied) {
                set_error(error, @"extended_display_in_use_by_other_app: stop the extended display in the other app first");
            } else if (status == ScreenStale) {
                set_error(error, @"stale_extended_display: an earlier extended display is still registered; restart the Mac to clear it");
            } else {
                set_error(error, @"extended_display_busy: the Mac did not respond while preparing the extended display");
            }
            return NULL;
        }
        CGVirtualDisplayDescriptor *descriptor = [descriptorClass new];
        descriptor.queue = dispatch_queue_create("app.meldow.test.virtual-display", DISPATCH_QUEUE_SERIAL);
        descriptor.name = @"Meldow Virtual Display";
        descriptor.maxPixelsWide = OinkMaxSide;
        descriptor.maxPixelsHigh = OinkMaxSide;
        // About 110 points per inch: macOS uses the physical size for its default scaling.
        descriptor.sizeInMillimeters = CGSizeMake(width * 25.4 / 110.0, height * 25.4 / 110.0);
        descriptor.vendorID = OinkDisplayVendor;
        descriptor.productID = MeldowDisplayModel;
        // A stable serial per peer keeps the display UUID, and its per-screen state, stable.
        descriptor.serialNum = serial;
        CGVirtualDisplay *display = [[displayClass alloc] initWithDescriptor:descriptor];
        if (!display || display.displayID == 0) { set_error(error, @"the extended display could not be created"); return NULL; }
        OinkVirtualScreen *screen = [OinkVirtualScreen new];
        screen.display = display;
        screen.displayID = display.displayID;
        if (![screen applyWidth:width height:height density:1 hz:OinkDefaultFps error:error]) {
            screen.display = nil;
            return NULL;
        }
        [screen keepAwake];
        *displayID = screen.displayID;
        return (__bridge_retained void *)screen;
    }
}

uint32_t oink_vdisplay_resize(void *handle, uint32_t width, uint32_t height, uint32_t density, uint32_t hz, char **error) {
    @autoreleasepool {
        OinkVirtualScreen *screen = (__bridge OinkVirtualScreen *)handle;
        if (!screen || !valid_points(width, height) || (density != 1 && density != 2) || !valid_fps(hz)) {
            set_error(error, @"invalid virtual display mode"); return 0;
        }
        __block BOOL matches = NO;
        uint32_t sourceHz = oink_vdisplay_source_hz(hz);
        if (screen.refreshRate == sourceHz
            && on_main(2.0, ^{ matches = [screen matchesWidth:width height:height density:density hz:sourceHz]; }) && matches)
            return density;
        return [screen applyWidth:width height:height density:density hz:hz error:error];
    }
}

uint32_t oink_vdisplay_refresh_rate(void *handle) {
    OinkVirtualScreen *screen = (__bridge OinkVirtualScreen *)handle;
    return screen ? screen.refreshRate : 0;
}

bool oink_vdisplay_keeps_awake(void *handle) {
    OinkVirtualScreen *screen = (__bridge OinkVirtualScreen *)handle;
    return screen && screen.awake != kIOPMNullAssertionID;
}

OinkRect oink_vdisplay_bounds(void *handle) {
    __block OinkRect result = { 0, 0, 0, 0 };
    OinkVirtualScreen *screen = (__bridge OinkVirtualScreen *)handle;
    if (!screen) return result;
    on_main(2.0, ^{
        CGRect b = CGDisplayBounds(screen.displayID);
        result = (OinkRect){ b.origin.x, b.origin.y, b.size.width, b.size.height };
    });
    return result;
}

#define NOT_DEDICATED @"extended_display_not_dedicated: the extended display is mirrored or overlaps another screen; turn off mirroring for it in System Settings > Displays"

// The extended display's rectangle shares no area with any other screen's;
// a mirror has the same rectangle as the screen it mirrors.
bool oink_vdisplay_rect_clear(OinkRect own, const OinkRect *others, uint32_t count) {
    CGRect mine = CGRectMake(own.x, own.y, own.width, own.height);
    for (uint32_t i = 0; i < count; i++) {
        CGRect shared = CGRectIntersection(mine, CGRectMake(others[i].x, others[i].y, others[i].width, others[i].height));
        if (!CGRectIsNull(shared) && shared.size.width > 0 && shared.size.height > 0) return false;
    }
    return true;
}

// Whether a window's current frame still belongs to the extended display.
bool oink_vdisplay_window_on(OinkRect window, OinkRect display) {
    return CGRectContainsPoint(CGRectMake(display.x, display.y, display.width, display.height),
                               CGPointMake(window.x + window.width / 2, window.y + window.height / 2));
}

// Main thread only. True only for Meldow’s own extended display while it shows
// nothing but itself: not mirrored either way and not overlapping another
// screen. Anything else could put the real desktop in the picture, or make
// "windows on the extended display" include windows on a physical screen.
static BOOL display_dedicated(CGDirectDisplayID display) {
    if (display == 0 || CGDisplayVendorNumber(display) != OinkDisplayVendor || CGDisplayModelNumber(display) != MeldowDisplayModel
        || !CGDisplayIsOnline(display) || !CGDisplayIsActive(display) || CGDisplayIsInMirrorSet(display)
        || CGDisplayMirrorsDisplay(display) != kCGNullDirectDisplay) return NO;
    CGRect own = CGDisplayBounds(display);
    if (!valid_rect(own)) return NO;
    CGDirectDisplayID ids[32];
    uint32_t n = 0, count = 0;
    if (CGGetOnlineDisplayList(32, ids, &n) != kCGErrorSuccess) return NO;
    OinkRect others[32];
    for (uint32_t i = 0; i < n; i++) {
        if (ids[i] == display) continue;
        if (CGDisplayMirrorsDisplay(ids[i]) == display) return NO;
        CGRect b = CGDisplayBounds(ids[i]);
        others[count++] = (OinkRect){ b.origin.x, b.origin.y, b.size.width, b.size.height };
    }
    return oink_vdisplay_rect_clear((OinkRect){ own.origin.x, own.origin.y, own.size.width, own.size.height }, others, count);
}

// Off the main thread. An unanswered check counts as not dedicated. The block
// writes only storage it owns, so a late run after the timeout is harmless.
bool oink_vdisplay_is_dedicated(uint32_t displayID) {
    __block bool dedicated = false;
    return on_main(2.0, ^{ dedicated = display_dedicated(displayID); }) && dedicated;
}

// Where the display stands. 1 while it is dedicated and 0 once it is so no longer. -1 is no answer:
// the main thread of a busy Mac can hang for some seconds.
int32_t oink_vdisplay_place(uint32_t displayID, OinkRect *place) {
    __block BOOL dedicated = NO;
    __block CGRect own = CGRectZero;
    if (!on_main(2.0, ^{ dedicated = display_dedicated(displayID); own = CGDisplayBounds(displayID); })) return -1;
    *place = (OinkRect){ own.origin.x, own.origin.y, own.size.width, own.size.height };
    return dedicated ? 1 : 0;
}

// A cursor snapshot never includes a position on another display, including
// during a reconfiguration while the source still holds its previous bounds.
// -1 means unreadable, 0 means hidden, and 1 means the position was written.
int oink_video_cursor_position(uint32_t display, OinkVideoGeometry geometry, double *x, double *y) {
    CGRect bounds = CGDisplayBounds(display);
    CGRect expected = CGRectMake(geometry.x, geometry.y, geometry.width_points, geometry.height_points);
    if (!CGDisplayIsActive(display) || CGDisplayIsInMirrorSet(display) || !CGRectEqualToRect(bounds, expected)) return 0;
    CGEventRef event = CGEventCreate(NULL);
    if (!event) return -1;
    CGPoint point = CGEventGetLocation(event);
    CFRelease(event);
    if (!isfinite(point.x) || !isfinite(point.y)) return -1;
    if (!CGRectContainsPoint(bounds, point)) return 0;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    // An application hid the cursor. The caller does not ask at all while a
    // KVM handoff keeps the Mac cursor hidden.
    if (!CGCursorIsVisible()) return 0;
#pragma clang diagnostic pop
    *x = point.x;
    *y = point.y;
    return 1;
}

// currentCursor is specific to this process. The system query also returns
// cursor images set by the applications displayed on the extended screen.
static NSCursor *system_cursor(void) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    return [NSCursor currentSystemCursor];
#pragma clang diagnostic pop
}

bool oink_video_cursor_available(void) {
    @autoreleasepool {
        NSImage *image = system_cursor().image;
        return image.isValid && [image CGImageForProposedRect:NULL context:nil hints:nil] != NULL;
    }
}

bool oink_video_cursor_bitmap(double scale, uint8_t *pixels, size_t capacity,
                              uint16_t *width, uint16_t *height, uint16_t *hot_x, uint16_t *hot_y) {
    @autoreleasepool {
        NSCursor *cursor = system_cursor();
        NSImage *image = cursor.image;
        NSSize size = image.size;
        NSPoint hotspot = cursor.hotSpot;
        if (!image.isValid || !isfinite(size.width) || !isfinite(size.height) || size.width <= 0 || size.height <= 0
            || !isfinite(hotspot.x) || !isfinite(hotspot.y) || !isfinite(scale) || scale <= 0) return false;

        const double max_dimension = 64.0;
        scale = fmin(scale, max_dimension / fmax(size.width, size.height));
        uint16_t w = (uint16_t)fmax(1.0, fmin(max_dimension, ceil(size.width * scale)));
        uint16_t h = (uint16_t)fmax(1.0, fmin(max_dimension, ceil(size.height * scale)));
        size_t stride = (size_t)w * 4;
        if (capacity < stride * h) return false;
        NSRect proposed = NSMakeRect(0, 0, w, h);
        CGImageRef bitmap = [image CGImageForProposedRect:&proposed context:nil hints:nil];
        if (!bitmap) return false;

        CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        if (!srgb) return false;
        CGContextRef context = CGBitmapContextCreate(pixels, w, h, 8, stride, srgb,
            kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little);
        CGColorSpaceRelease(srgb);
        if (!context) return false;
        CGRect rect = CGRectMake(0, 0, w, h);
        CGContextClearRect(context, rect);
        CGContextSetInterpolationQuality(context, kCGInterpolationHigh);
        CGContextDrawImage(context, rect, bitmap);
        CGContextRelease(context);
        *width = w;
        *height = h;
        *hot_x = (uint16_t)fmin(w - 1, fmax(0, round(hotspot.x * scale)));
        *hot_y = (uint16_t)fmin(h - 1, fmax(0, round(hotspot.y * scale)));
        return true;
    }
}

// Where a window from the extended display lands in the destination's visible
// area: the same offset from the top-left corner, shrunk and pulled in to fit.
OinkRect oink_vdisplay_return_frame(OinkRect window, OinkRect from, OinkRect to) {
    double width = fmin(window.width, to.width), height = fmin(window.height, to.height);
    double dx = fmax(0, fmin(window.x - from.x, to.width - width));
    double dy = fmax(0, fmin(window.y - from.y, to.height - height));
    return (OinkRect){ to.x + dx, to.y + dy, width, height };
}

// The extended display's rectangle and the main display's area below the menu
// bar and beside the Dock, in global points (another physical display if the
// extended one was made main). Only while the extended display is dedicated.
// The main-thread block fills its own storage; the caller copies it out only
// after the block has finished, never after a timeout.
static BOOL return_plan(CGDirectDisplayID source, CGRect *from, CGRect *to) {
    __block CGRect own = CGRectNull, visible = CGRectNull;
    __block BOOL ready = NO;
    BOOL done = on_main(1.0, ^{
        if (!display_dedicated(source)) return;
        CGDirectDisplayID ids[32];
        uint32_t n = 0;
        if (CGGetOnlineDisplayList(32, ids, &n) != kCGErrorSuccess) return;
        CGDirectDisplayID target = CGMainDisplayID();
        if (extension_display(target)) {
            target = 0;
            for (uint32_t i = 0; i < n && !target; i++)
                if (!extension_display(ids[i]) && CGDisplayIsActive(ids[i])) target = ids[i];
        }
        if (!target) return;
        own = CGDisplayBounds(source);
        visible = CGDisplayBounds(target);
        NSArray<NSScreen *> *screens = NSScreen.screens;
        double primary = screens.count ? screens[0].frame.size.height : 0;
        for (NSScreen *screen in screens) {
            if ([screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue] != target) continue;
            NSRect area = screen.visibleFrame;
            visible = CGRectMake(area.origin.x, primary - area.origin.y - area.size.height, area.size.width, area.size.height);
        }
        ready = valid_rect(own) && valid_rect(visible);
    });
    if (!done || !ready) return NO;
    *from = own;
    *to = visible;
    return YES;
}

// Accessibility messaging limits while windows return. Timeouts apply per
// element (an application's does not carry over to its windows), so each one
// gets its own; the whole pass has a budget, after which the display is
// released anyway and macOS relocates what is left.
static const float OinkReturnElementTimeout = 0.25f;
static const CFAbsoluteTime OinkReturnBudget = 3.0;

enum { OinkReturnDone = 0, OinkReturnNotDedicated = 1, OinkReturnOutOfTime = 2, OinkReturnSkipped = 3 };

// Brings ordinary windows on the extended display back to the main display
// before it is removed. Best effort: windows Accessibility cannot move (full
// screen, panels, no permission, unresponsive applications) are left to macOS,
// which relocates whatever remains when the display goes away. Oink's own
// windows are left to macOS too: messaging this process from here could wait on
// it. Never runs on the main thread, where an unresponsive application would
// stall the interface.
int32_t oink_vdisplay_return_windows(void *handle, uint32_t *moved, uint32_t *left) {
    @autoreleasepool {
        *moved = 0; *left = 0;
        OinkVirtualScreen *screen = (__bridge OinkVirtualScreen *)handle;
        OinkGetWindow getWindow = window_id_function();
        if ([NSThread isMainThread] || !screen || !getWindow || !AXIsProcessTrusted()) return OinkReturnSkipped;
        CFAbsoluteTime deadline = CFAbsoluteTimeGetCurrent() + OinkReturnBudget;
        CGRect from = CGRectZero, to = CGRectZero;
        if (!return_plan(screen.displayID, &from, &to)) return OinkReturnNotDedicated;
        NSArray *records = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
        NSMutableDictionary<NSNumber *, NSMutableSet<NSNumber *> *> *byProcess = [NSMutableDictionary dictionary];
        for (NSDictionary *record in records) {
            CGRect frame = CGRectZero;
            pid_t pid = [record[(id)kCGWindowOwnerPID] intValue];
            if ([record[(id)kCGWindowLayer] intValue] != 0 || pid <= 0 || pid == getpid() || !record_rect(record, &frame)
                || !CGRectContainsPoint(from, CGPointMake(CGRectGetMidX(frame), CGRectGetMidY(frame)))) continue;
            NSMutableSet *ids = byProcess[@(pid)] ?: (byProcess[@(pid)] = [NSMutableSet set]);
            [ids addObject:record[(id)kCGWindowNumber]];
        }
        OinkRect source = { from.origin.x, from.origin.y, from.size.width, from.size.height };
        OinkRect destination = { to.origin.x, to.origin.y, to.size.width, to.size.height };
        int32_t outcome = OinkReturnDone;
        for (NSNumber *pid in byProcess) {
            NSMutableSet<NSNumber *> *ids = byProcess[pid];
            // The arrangement may have changed since the snapshot: once the
            // display is mirrored or overlaps a screen, touch nothing more.
            if (outcome == OinkReturnDone && CFAbsoluteTimeGetCurrent() >= deadline) outcome = OinkReturnOutOfTime;
            if (outcome == OinkReturnDone && !return_plan(screen.displayID, &from, &to)) outcome = OinkReturnNotDedicated;
            if (outcome != OinkReturnDone) { *left += (uint32_t)ids.count; continue; }
            // Judge and place this application's windows with the arrangement just read.
            source = (OinkRect){ from.origin.x, from.origin.y, from.size.width, from.size.height };
            destination = (OinkRect){ to.origin.x, to.origin.y, to.size.width, to.size.height };
            AXUIElementRef app = AXUIElementCreateApplication(pid.intValue);
            AXUIElementSetMessagingTimeout(app, OinkReturnElementTimeout);
            CFArrayRef windows = copy_ax_windows(app);
            for (id candidate in (__bridge NSArray *)windows) {
                if (CFAbsoluteTimeGetCurrent() >= deadline) { outcome = OinkReturnOutOfTime; break; }
                AXUIElementRef window = (__bridge AXUIElementRef)candidate;
                AXUIElementSetMessagingTimeout(window, OinkReturnElementTimeout);
                CGWindowID windowID = 0;
                if (getWindow(window, &windowID) != kAXErrorSuccess || ![ids containsObject:@(windowID)]) continue;
                [ids removeObject:@(windowID)];
                CGRect frame = CGRectZero;
                if (ax_bool(window, CFSTR("AXFullScreen")) || !ax_movable_frame(window, &frame)) { (*left)++; continue; }
                // The snapshot is only a candidate list: a window dragged back to
                // a physical screen since then stays exactly where it is.
                OinkRect current = { frame.origin.x, frame.origin.y, frame.size.width, frame.size.height };
                if (!oink_vdisplay_window_on(current, source)) continue;
                OinkRect target = oink_vdisplay_return_frame(current, source, destination);
                if (ax_set_frame(window, CGRectMake(target.x, target.y, target.width, target.height))) (*moved)++;
                else (*left)++;
            }
            *left += (uint32_t)ids.count;
            if (windows) CFRelease(windows);
            CFRelease(app);
        }
        return outcome;
    }
}

static BOOL display_listed(CGDirectDisplayID id) {
    CGDirectDisplayID ids[32];
    uint32_t n = 0;
    // An error says nothing about the display.
    if (CGGetOnlineDisplayList(32, ids, &n) != kCGErrorSuccess) return YES;
    for (uint32_t i = 0; i < n; i++) if (ids[i] == id) return YES;
    return NO;
}

// Returns whether the display has gone.
bool oink_vdisplay_destroy(void *handle) {
    @autoreleasepool {
        OinkVirtualScreen *screen = (__bridge_transfer OinkVirtualScreen *)handle;
        [screen allowSleep];
        // Releasing the last reference removes the display; macOS moves any
        // remaining windows to another display.
        screen.display = nil;
        // It is gone some 60 ms later. Just before, the windows stand in their new places already and
        // the other displays still in the old ones. CGDisplayIsOnline says yes for seconds.
        for (int look = 0; look < 100; look++) {
            if (!display_listed(screen.displayID)) return true;
            usleep(10000);
        }
        return false;
    }
}

// ───────────── Display capture and encoding ─────────────

typedef struct {
    OinkVideoGeometry geometry;
    uint64_t pts_us;
    uint64_t duration_us;
} OinkFrameContext;

// Capture and encode independently of the virtual display's refresh. A static
// screen repeats its last picture at a low rate so the receiver stays live.
static const uint64_t OinkIdleRepeatUs = 250000;

// Geometry and frame rate can arrive as two ordered configuration changes.
// Keep even the intermediate combination within level 5.2.
uint32_t oink_video_capped_fps(uint32_t width, uint32_t height, uint32_t fps) {
    if (!valid_fps(fps) || !oink_video_valid_pixels(width, height)) return 0;
    uint32_t blocks = ((width + 15) / 16) * ((height + 15) / 16);
    uint32_t limit = 2073600 / blocks;
    return fps < limit ? fps : limit;
}

// Admit slightly early arrivals while keeping the established 2.5 ms allowance
// at 60 Hz. The allowance scales down to 625 us at 240 Hz.
static uint64_t min_frame_us(uint32_t fps) {
    return 1000000 / fps - 150000 / fps;
}

static CMTime capture_interval(uint32_t fps) {
    return CMTimeMake(2, (int32_t)fps * 3);
}

// Cumulative, monotonic counts; Rust turns them into per-window rates.
typedef struct {
    uint64_t screen_frames;   // new screen pictures accepted from ScreenCaptureKit
    uint64_t submitted;       // pictures handed to the encoder (includes repeats)
    uint64_t repeated;        // idle repeats of an unchanged picture
    uint64_t encoded;         // encoded frames delivered to the sender
    uint64_t encoder_dropped; // frames the encoder dropped or failed
    uint64_t encoder_busy;    // new pictures that waited because two were in flight
    uint64_t sps_level;       // level_idc of the latest encoded SPS (0 before the first)
    uint64_t target_bps;      // current AverageBitRate accepted by VideoToolbox
    uint64_t target_fps;      // cadence of the stream, independent of the display
    uint64_t encode_time_us;  // submission to output, for delivered frames
} OinkVideoCounters;

@interface OinkDisplayCapture : NSObject <SCStreamOutput, SCStreamDelegate> {
@public
    atomic_bool stopping;
    atomic_bool forceKeyframe;
    atomic_uint inFlight;
    atomic_bool failed;
    /// Frames are dropped while the display arrangement changes and until it
    /// is confirmed that the captured display is still a dedicated extended one.
    atomic_bool held;
    atomic_bool windowHidden;
    atomic_bool checking;
    atomic_bool configuring, changingFormat;
    /// The stream is on its way to show something else, see showOver.
    atomic_bool switching;
    atomic_uint_fast64_t screenFrames, submitted, repeated, encodedFrames, encoderDropped, encoderBusy, spsLevel;
    atomic_uint_fast64_t targetBps, targetFps, encodeTimeUs;
}
@property dispatch_queue_t queue;
@property dispatch_queue_t configurationQueue;
/// Published by the main-thread display guard. A reader on the input path
/// must never dispatch synchronously to AppKit during a layout transaction.
@property (atomic, assign) CGRect confirmedBounds;
@property dispatch_source_t timer;
@property SCStream *stream;
@property SCStreamConfiguration *configuration;
@property NSLock *callbackLock;
@property void *callbackContext;
@property OinkVideoFrame onFrame;
@property OinkVideoError onError;
@property VTCompressionSessionRef encoder;
/// Owned by the capture queue. Survives encoder replacement on a resize.
@property uint32_t bitratePercent;
@property uint32_t requestedFps;
/// Largest cadence for which this encoder and its SPS were configured.
@property uint32_t encoderCeiling;
@property CVPixelBufferRef latest;
@property OinkVideoGeometry geometry;
@property BOOL started;
/// A cursor-mode change also invalidates frames already queued by ScreenCaptureKit.
@property uint64_t earliestDisplayTime;
@property CMTime lastPTS;
/// Last reserved slot for a new picture. Keepalives only advance lastPTS.
@property uint64_t freshSlotUs;
/// At most one retry can be pending on the serial capture queue.
@property BOOL retryPending;
/// A new screen picture that has not been handed to the encoder yet.
@property BOOL fresh;
/// The fresh picture was already counted as waiting for the encoder.
@property BOOL waited;
@property CGDirectDisplayID displayID;
/// A window stream has no display guard, cadence timer or embedded cursor.
@property BOOL independentWindow;
/// A temporary loss of window content must not retire its last valid image.
@property BOOL interruptedWindow;
/// The shared window, and how ScreenCaptureKit shows it alone: the filter and
/// the part of it, which is not set. The rest belongs to the configuration queue.
@property SCWindow *window;
@property SCContentFilter *alone;
@property CGRect whole;
@property SCShareableContent *content;
/// Processes that ScreenCaptureKit does not know.
@property NSMutableSet<NSNumber *> *strangers;
/// Who has something over the window that the stream shows now, where the
/// window stands and which others are left out. Nil while it shows the window alone.
@property NSSet<NSNumber *> *owners;
@property CGRect place;
@property NSSet<NSNumber *> *without;
@property BOOL looking;
@property NSTimeInterval lookUntil;
@property NSUInteger ticks;
/// Registered for display reconfiguration; kept alive by its unregistration.
@property id displayGuard;
- (void)report:(NSString *)message;
- (void)holdFrames;
- (void)verifyDisplay:(BOOL)release;
- (BOOL)makeEncoder:(NSString **)error;
- (void)encodeLatest;
- (NSString *)configureGeometry:(const OinkVideoGeometry *)geometry embeddedCursor:(NSNumber *)embeddedCursor fps:(uint32_t)fps;
- (void)cleanup;
- (void)stop;
- (void)encoded:(CMSampleBufferRef)sample status:(OSStatus)status flags:(VTEncodeInfoFlags)flags context:(OinkFrameContext *)context;
@end

static void encoded_callback(void *output, void *source, OSStatus status, VTEncodeInfoFlags flags, CMSampleBufferRef sample) {
    @autoreleasepool {
        OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)output;
        [capture encoded:sample status:status flags:flags context:(OinkFrameContext *)source];
        unsigned pending = atomic_fetch_sub(&capture->inFlight, 1);
        free(source);
        // No idle timer for a window. Retry its latest picture if the encoder
        // was full, or a recovery request arrived while a frame was in flight.
        if (capture.independentWindow && (pending == 2 || atomic_load(&capture->forceKeyframe))
            && !atomic_load(&capture->stopping)) {
            dispatch_async(capture.queue, ^{ [capture encodeLatest]; });
        }
    }
}

// Also exercised by the Rust native timing regression without capturing a screen.
uint64_t oink_video_frame_duration(uint64_t pts_us, uint64_t previous_us, uint32_t fps) {
    if (!valid_fps(fps)) return 0;
    if (previous_us == 0 || pts_us <= previous_us || pts_us - previous_us > 1000000) return 1000000 / fps;
    return pts_us - previous_us;
}

// Reserve one slot per refresh. An early picture may borrow from the next
// interval, but the allowance cannot accumulate into a sustained rate above target.
// Return zero to wait. Timestamps delivered to the codec always use real time.
uint64_t oink_video_fresh_slot(uint64_t pts_us, uint64_t previous_slot_us, uint32_t fps) {
    if (!valid_fps(fps)) return 0;
    // Keep a phase across ordinary callback jitter. Re-anchoring to every
    // late callback permanently shifts all future deadlines into the next
    // refresh. Never catch up after a genuine pause.
    uint64_t interval = 1000000 / fps;
    uint64_t late = 300000 / fps;
    uint64_t next = previous_slot_us + interval;
    if (!previous_slot_us || pts_us >= next + interval) return pts_us;
    if (pts_us < previous_slot_us + min_frame_us(fps)) return 0;
    return pts_us > next + late ? pts_us - late : next;
}

bool oink_video_repeat_due(uint64_t elapsed_us, uint32_t in_flight, bool keyframe, bool independent) {
    return !in_flight && (keyframe || (!independent && elapsed_us >= OinkIdleRepeatUs));
}

// Keep this formula in sync with src/capture/windows/rate.rs.
// Preserve the 60 fps desktop budget. Additional inter frames have less
// motion between them, so charge half the per-frame budget above 60 fps.
int64_t oink_video_bitrate(uint32_t width, uint32_t height, uint32_t percent, uint32_t fps) {
    if (percent < 50 || percent > 100 || !valid_fps(fps)) return 0;
    double weighted = fps > 60 ? 60 + (fps - 60) * 0.5 : fps;
    double bits = (double)width * (double)height * weighted / 8;
    double ceiling = fps > 60 ? fmin(60000000.0, 45000000.0 + (fps - 60) * 250000.0) : 45000000.0;
    int64_t full = (int64_t)fmin(ceiling, fmax(6000000.0, bits));
    return full * percent / 100;
}

static BOOL valid_geometry(OinkVideoGeometry g) {
    return g.revision > 0 && valid_rect(CGRectMake(g.x, g.y, g.width_points, g.height_points))
        && oink_video_valid_pixels(g.width, g.height) && g.width % 2 == 0 && g.height % 2 == 0;
}

// Display reconfiguration callbacks hold the capture as soon as a change
// begins (before mirroring or a move can reach the picture) and verify the
// display once it completes. The guard only weakly refers to the capture.
@interface OinkDisplayGuard : NSObject
@property (weak) OinkDisplayCapture *capture;
@end
@implementation OinkDisplayGuard
@end
static void display_reconfigured(__unused CGDirectDisplayID display, CGDisplayChangeSummaryFlags flags, void *info) {
    OinkDisplayCapture *capture = ((__bridge OinkDisplayGuard *)info).capture;
    if (!capture) return;
    if (flags & kCGDisplayBeginConfigurationFlag) { [capture holdFrames]; return; }
    __weak OinkDisplayCapture *weak = capture;
    dispatch_block_t verify = ^{ [weak verifyDisplay:YES]; };
    if ([NSThread isMainThread]) verify(); else dispatch_async(dispatch_get_main_queue(), verify);
}

// A desktop-independent SCStream can flag every refresh as Complete even
// when an occluding window is the only thing that changed. The invalidation
// rectangles need not describe changes to this window's own pixels. Compare
// the actual coded area of both planes, never row padding or a sparse hash.
bool oink_window_plane_equal(const uint8_t *a, size_t aStride, const uint8_t *b, size_t bStride,
                             size_t bytes, size_t rows) {
    if (!a || !b || !bytes || !rows || aStride < bytes || bStride < bytes) return false;
    if (aStride == bytes && bStride == bytes) return memcmp(a, b, bytes * rows) == 0;
    for (size_t y = 0; y < rows; y++) {
        if (memcmp(a + y * aStride, b + y * bStride, bytes)) return false;
    }
    return true;
}

static BOOL same_window_picture(CVPixelBufferRef current, CVPixelBufferRef previous) {
    if (!previous || current == previous
        || CVPixelBufferGetPixelFormatType(current) != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        || CVPixelBufferGetPixelFormatType(previous) != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        || CVPixelBufferGetWidth(previous) != CVPixelBufferGetWidth(current)
        || CVPixelBufferGetHeight(previous) != CVPixelBufferGetHeight(current)) return NO;
    // The capture queue keeps a single preceding sample alive. Compare in
    // place and fail open on a lock failure: a one-pixel change still matters.
    CVPixelBufferLockFlags flags = kCVPixelBufferLock_ReadOnly;
    if (CVPixelBufferLockBaseAddress(current, flags) != kCVReturnSuccess) return NO;
    BOOL same = NO;
    if (CVPixelBufferLockBaseAddress(previous, flags) == kCVReturnSuccess) {
        same = YES;
        for (size_t i = 0; i < 2 && same; i++) {
            same = oink_window_plane_equal(CVPixelBufferGetBaseAddressOfPlane(current, i),
                                           CVPixelBufferGetBytesPerRowOfPlane(current, i),
                                           CVPixelBufferGetBaseAddressOfPlane(previous, i),
                                           CVPixelBufferGetBytesPerRowOfPlane(previous, i),
                                           CVPixelBufferGetWidth(current), CVPixelBufferGetHeight(current) >> i);
        }
        CVPixelBufferUnlockBaseAddress(previous, flags);
    }
    CVPixelBufferUnlockBaseAddress(current, flags);
    return same;
}

enum {
    OinkSkipSample,
    OinkClearPicture,
    OinkHoldWindow,
    OinkCachePicture,
    OinkUsePicture,
};

// ScreenCaptureKit sends status notifications as well as pictures. A display
// must drop its buffer on a blank or suspension. A desktop-independent window
// can retain its own last good buffer for a restore or keyframe request.
uint32_t oink_video_sample_action(int32_t status, bool window, bool configuring, bool emptyContent) {
    switch (status) {
        case SCFrameStatusBlank:
        case SCFrameStatusSuspended:
            return window ? OinkHoldWindow : OinkClearPicture;
        case SCFrameStatusStopped:
            return OinkClearPicture;
        case SCFrameStatusStarted:
        case SCFrameStatusComplete:
            if (window && emptyContent) return OinkHoldWindow;
            return configuring ? OinkCachePicture : OinkUsePicture;
        default:
            return OinkSkipSample;
    }
}

// Some transitions have a full-sized surface but no window in it. Check
// explicit content metadata only. A white document is a valid picture.
static BOOL empty_window_content(id value) {
    CGRect rect;
    if ([value isKindOfClass:NSDictionary.class]) {
        if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)value, &rect)) return NO;
    } else if ([value isKindOfClass:NSValue.class] && !strcmp([value objCType], @encode(CGRect))) {
        rect = [value rectValue];
    } else {
        return NO;
    }
    return CGRectIsEmpty(rect);
}

// Whether a window in front of the one that stands at `place` has been opened over it: a menu, the
// list of an input method, a sheet that reaches beyond its window. A picture of the window alone
// lacks the first two, and it shrinks to hold the third.
static BOOL opened_over(NSDictionary *record, BOOL own, CGRect place) {
    CGRect frame;
    if (transparent(record) || !record_rect(record, &frame) || !CGRectIntersectsRect(frame, place)) return NO;
    // An overlay of another program covers a whole display and shows nothing.
    if (!own) return !CGRectContainsRect(frame, place);
    return !on_window_layer(record) || !CGRectContainsRect(place, frame);
}

// The processes that have something open over the window, and where it stands. Nil when it is on no
// screen. What lies over a window in front of it belongs to that one: one of another application, or
// one of the `others` that are shared as well.
static NSSet<NSNumber *> *owners_over(SCWindow *window, NSArray<SCWindow *> *others, CGRect *place) {
    NSNumber *application = @(window.owningApplication.processID);
    NSMutableArray<NSDictionary *> *over = [NSMutableArray array];
    for (NSDictionary *record in visible_windows()) {
        CGWindowID number = [record[(id)kCGWindowNumber] unsignedIntValue];
        BOOL own = [record[(id)kCGWindowOwnerPID] isEqual:application];
        if (number == window.windowID) {
            if (!record_rect(record, place)) return nil;
            NSMutableSet<NSNumber *> *owners = [NSMutableSet set];
            for (NSDictionary *other in over) {
                NSNumber *owner = other[(id)kCGWindowOwnerPID];
                if (opened_over(other, [owner isEqual:application], *place)) [owners addObject:owner];
            }
            return owners;
        }
        BOOL inFront = !own && on_window_layer(record);
        for (SCWindow *other in others) inFront |= number == other.windowID;
        if (inFront) [over removeAllObjects]; else [over addObject:record];
    }
    return nil;
}

// Whether something of this other program can belong to a window it covers. The Dock only shows how
// one goes into it, and the system, which has no name, its menu bar.
static BOOL opens_windows(SCRunningApplication *application) {
    NSString *name = application.bundleIdentifier;
    return name.length && ![name isEqualToString:@"com.apple.dock"] && ![name isEqualToString:@"com.apple.WindowServer"];
}

static NSSet<NSNumber *> *window_numbers(NSArray<SCWindow *> *windows) {
    NSMutableSet<NSNumber *> *numbers = [NSMutableSet set];
    for (SCWindow *window in windows) [numbers addObject:@(window.windowID)];
    return numbers;
}

// The captures of single windows in this process.
static NSHashTable<OinkDisplayCapture *> *window_captures(void) {
    static NSHashTable<OinkDisplayCapture *> *captures = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ captures = [NSHashTable weakObjectsHashTable]; });
    return captures;
}

@implementation OinkDisplayCapture
- (instancetype)init {
    self = [super init];
    if (self) {
        atomic_init(&stopping, false); atomic_init(&forceKeyframe, true); atomic_init(&inFlight, 0); atomic_init(&failed, false);
        // Held until the display is confirmed dedicated after the reconfiguration
        // callback is registered; no sample reaches the encoder before that.
        atomic_init(&held, true); atomic_init(&checking, false);
        atomic_init(&windowHidden, false);
        atomic_init(&configuring, false); atomic_init(&changingFormat, false); atomic_init(&switching, false);
        atomic_init(&screenFrames, 0); atomic_init(&submitted, 0); atomic_init(&repeated, 0);
        atomic_init(&encodedFrames, 0); atomic_init(&encoderDropped, 0); atomic_init(&encoderBusy, 0); atomic_init(&spsLevel, 0);
        atomic_init(&targetBps, 0);
        atomic_init(&targetFps, OinkDefaultFps);
        atomic_init(&encodeTimeUs, 0);
        _requestedFps = OinkDefaultFps;
        _bitratePercent = 100;
        _queue = dispatch_queue_create("app.meldow.test.display-capture", DISPATCH_QUEUE_SERIAL);
        _configurationQueue = dispatch_queue_create("app.meldow.test.display-configuration", DISPATCH_QUEUE_SERIAL);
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
- (void)holdFrames {
    atomic_store(&held, true);
    dispatch_async(self.queue, ^{ [self pauseFrames]; });
}
// Main thread only. A display that is no longer dedicated ends the capture;
// only the end of a reconfiguration may release a hold set at its beginning.
- (void)verifyDisplay:(BOOL)release {
    if (atomic_load(&stopping) || atomic_load(&failed)) return;
    if (display_dedicated(self.displayID)) {
        self.confirmedBounds = CGDisplayBounds(self.displayID);
        if (release) atomic_store(&held, false);
        return;
    }
    [self holdFrames];
    [self report:NOT_DEDICATED];
}
- (void)clearLatest {
    if (self.latest) { CVPixelBufferRelease(self.latest); self.latest = NULL; }
}
- (void)pauseFrames {
    [self clearLatest];
    self.interruptedWindow = NO;
    self.fresh = NO;
    self.lastPTS = kCMTimeInvalid;
    self.freshSlotUs = 0;
    atomic_store(&forceKeyframe, true);
}
- (void)clearEncoder {
    if (self.encoder) {
        VTCompressionSessionCompleteFrames(self.encoder, kCMTimeInvalid);
        VTCompressionSessionInvalidate(self.encoder);
        CFRelease(self.encoder);
        self.encoder = NULL;
        atomic_store(&targetBps, 0);
    }
}
- (BOOL)prepareEncoderWithLowLatency:(BOOL)lowLatency error:(NSString **)error {
    NSMutableDictionary *specification = [@{
        (id)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: @YES
    } mutableCopy];
    if (lowLatency) specification[(id)kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = @YES;
    VTCompressionSessionRef encoder = NULL;
    OSStatus status = VTCompressionSessionCreate(kCFAllocatorDefault, self.geometry.width, self.geometry.height,
        kCMVideoCodecType_H264, (__bridge CFDictionaryRef)specification, NULL, NULL,
        encoded_callback, (__bridge void *)self, &encoder);
    if (status != noErr || !encoder) {
        *error = [NSString stringWithFormat:@"hardware H.264 encoder is unavailable (%d)", (int)status]; return NO;
    }
    uint32_t fps = (uint32_t)atomic_load(&targetFps);
    int64_t bitrate = oink_video_bitrate(self.geometry.width, self.geometry.height, self.bitratePercent, fps);
    NSDictionary *properties = @{
        (id)kVTCompressionPropertyKey_RealTime: @YES,
        (id)kVTCompressionPropertyKey_AllowFrameReordering: @NO,
        // WebRTC's constrained-baseline flags; the level follows the frame size
        // and the SPS check below bounds it.
        (id)kVTCompressionPropertyKey_ProfileLevel: (id)kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel,
        (id)kVTCompressionPropertyKey_ExpectedFrameRate: @(fps),
        // Keyframes only on request: the receiver asks for one when it cannot
        // decode, and start, resize and resume force one. At 1600×900 a keyframe
        // measured 155 to 238 KB against 4 KB for the frames around it, so one per
        // second arrived late every second.
        (id)kVTCompressionPropertyKey_MaxKeyFrameInterval: @(INT32_MAX),
        (id)kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: @0,
        (id)kVTCompressionPropertyKey_AverageBitRate: @(bitrate),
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
    self.encoderCeiling = fps;
    atomic_store(&targetBps, bitrate);
    atomic_store(&forceKeyframe, true);
    return YES;
}
- (BOOL)makeEncoder:(NSString **)error {
    [self clearEncoder];
    // Some hardware/size combinations only accept the ordinary real-time
    // configuration. Keep the same H.264 profile and physical resolution.
    NSString *lowLatencyError = nil;
    if ([self prepareEncoderWithLowLatency:YES error:&lowLatencyError]) return YES;
    return [self prepareEncoderWithLowLatency:NO error:error];
}
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (atomic_load(&stopping) || atomic_load(&failed) || atomic_load(&held) || type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSDictionary *info = attachments.firstObject;
    NSNumber *status = info[SCStreamFrameInfoStatus];
    if (!status) return;
    uint32_t action = oink_video_sample_action(status.intValue, self.independentWindow, atomic_load(&configuring),
        self.independentWindow && empty_window_content(info[SCStreamFrameInfoContentRect]));
    if (action == OinkSkipSample) return;
    if (action == OinkClearPicture) { [self pauseFrames]; return; }
    if (action == OinkHoldWindow) { self.interruptedWindow = YES; return; }
    if (!CMSampleBufferDataIsReady(sample)) return;
    NSNumber *displayTime = info[SCStreamFrameInfoDisplayTime];
    if (displayTime && displayTime.unsignedLongLongValue < self.earliestDisplayTime) return;
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image) return;
    // Frames produced before a resize took effect belong to the old geometry.
    if (CVPixelBufferGetWidth(image) != self.geometry.width || CVPixelBufferGetHeight(image) != self.geometry.height) return;
    if (self.interruptedWindow || (self.independentWindow && status.integerValue == SCFrameStatusStarted)) {
        // Even a stationary document needs a new independent frame on resume.
        self.interruptedWindow = NO;
        self.freshSlotUs = 0;
        atomic_store(&forceKeyframe, true);
    }
    if (self.independentWindow && self.encoder && !atomic_load(&windowHidden)
        && same_window_picture(image, self.latest)) {
        // Do not displace a pending update, suppress a recovery, or use an
        // unchanged refresh as a reason to encode another video frame.
        if (self.fresh || atomic_load(&forceKeyframe)) [self encodeLatest];
        return;
    }
    CVPixelBufferRetain(image);
    [self clearLatest];
    self.latest = image;
    self.fresh = YES;
    self.waited = NO;
    atomic_fetch_add(&screenFrames, 1);
    // The only new frame of a static window or screen may precede the
    // configuration completion. Keep it, but publish nothing until the
    // update succeeds.
    if (action == OinkCachePicture || atomic_load(&switching)) return;
    // Encode now: waiting for the next timer tick would add up to one frame of
    // latency and, with two independent 60 Hz clocks, duplicate or skip frames.
    [self encodeLatest];
}
// Capture queue only. Align retries and the guard cadence with the new rate.
- (void)scheduleTimer:(uint32_t)fps {
    if (!self.timer || atomic_load(&stopping) || atomic_load(&failed)) return;
    self.ticks = 0;
    uint64_t leeway = MIN(NSEC_PER_MSEC, NSEC_PER_SEC / (16 * fps));
    dispatch_source_set_timer(self.timer, DISPATCH_TIME_NOW, NSEC_PER_SEC / fps, leeway);
}
// Configuration queue only. Wait outside the capture queue so it can continue
// taking samples until ScreenCaptureKit has applied the change.
- (NSString *)configureGeometry:(const OinkVideoGeometry *)geometry embeddedCursor:(NSNumber *)embeddedCursor fps:(uint32_t)fps {
    if (atomic_load(&stopping) || atomic_load(&failed)) return @"display capture has stopped";
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSString *problem = nil;
    dispatch_sync(self.queue, ^{
        OinkVideoGeometry current = self.geometry;
        OinkVideoGeometry next = geometry ? *geometry : current;
        BOOL showsCursor = !self.independentWindow && (embeddedCursor ? embeddedCursor.boolValue : self.configuration.showsCursor);
        BOOL cursorChanged = showsCursor != self.configuration.showsCursor;
        if (fps) self.requestedFps = fps;
        uint32_t nextFps = oink_video_capped_fps(next.width, next.height, self.requestedFps);
        BOOL rateChanged = nextFps != atomic_load(&self->targetFps);
        BOOL sizeChanged = current.width != next.width || current.height != next.height;
        BOOL formatChanged = cursorChanged || sizeChanged;
        self.geometry = next;
        if (!formatChanged && !rateChanged) {
            // A static window may move without producing a new sample. Anchor
            // the new revision even then, so its viewer can resume input.
            if (self.independentWindow && current.revision != next.revision) {
                atomic_store(&self->forceKeyframe, true);
                [self encodeLatest];
            }
            dispatch_semaphore_signal(done);
            return;
        }
        // Keep the capture clock and codec alive across load-driven changes.
        // Recreating an encoder on every downshift produces a large IDR at
        // exactly the time the receiver needs relief. The scheduler takes
        // the latest available picture at the lower cadence.
        if (!formatChanged && self.encoder && nextFps <= self.encoderCeiling) {
            int64_t bps = oink_video_bitrate(next.width, next.height, self.bitratePercent, nextFps);
            OSStatus changed = VTSessionSetProperty(self.encoder, kVTCompressionPropertyKey_ExpectedFrameRate,
                                                     (__bridge CFNumberRef)@(nextFps));
            if (changed == noErr) {
                changed = VTSessionSetProperty(self.encoder, kVTCompressionPropertyKey_AverageBitRate,
                                                (__bridge CFNumberRef)@(bps));
            }
            if (changed == noErr) {
                atomic_store(&self->targetBps, bps);
                atomic_store(&self->targetFps, nextFps);
                self.freshSlotUs = 0;
                [self scheduleTimer:nextFps];
                dispatch_semaphore_signal(done);
                return;
            }
        }
        atomic_store(&self->changingFormat, formatChanged);
        atomic_store(&self->configuring, true);
        // An FPS-only change can reuse the last static picture for the new
        // encoder's first IDR. A cursor or size change invalidates that picture.
        if (formatChanged) [self pauseFrames];
        else self.freshSlotUs = 0;
        // A change of the cursor alone needs no new encoder. The pictures still
        // inside show the old mode and are dropped while `configuring` is set.
        // The capture interval belongs to the encoder: after a rate was lowered
        // in place, it is still the one that the way back up needs.
        if (sizeChanged || rateChanged) {
            [self clearEncoder];
            self.configuration.minimumFrameInterval = capture_interval(nextFps);
        } else if (self.encoder) {
            VTCompressionSessionCompleteFrames(self.encoder, kCMTimeInvalid);
        }
        self.configuration.width = next.width;
        self.configuration.height = next.height;
        self.configuration.showsCursor = showsCursor;
        // On a static screen the only frame with the new cursor mode may come
        // before or right after the completion. Refuse just those from before
        // the request.
        if (cursorChanged) self.earliestDisplayTime = mach_absolute_time();
        [self.stream updateConfiguration:self.configuration completionHandler:^(NSError *failure) {
            dispatch_async(self.queue, ^{
                if (failure) {
                    problem = failure.localizedDescription ?: @"display capture configuration failed";
                    [self report:problem];
                } else if (rateChanged) {
                    atomic_store(&self->targetFps, nextFps);
                    [self scheduleTimer:nextFps];
                    if (!self.independentWindow && self.latest && !atomic_load(&self->stopping) && !atomic_load(&self->held)) {
                        NSString *error = nil;
                        if (![self makeEncoder:&error]) {
                            problem = error;
                            [self report:error];
                        }
                    }
                }
                atomic_store(&self->configuring, false);
                atomic_store(&self->changingFormat, false);
                if (!failure && self.independentWindow) [self encodeLatest];
                dispatch_semaphore_signal(done);
            });
        }];
    });
    if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) {
        // The framework may still apply the update later. Stop delivering frames
        // so the viewer never combines an unknown cursor mode with its overlay.
        NSString *timeout = @"display capture configuration timed out";
        [self report:timeout];
        return timeout;
    }
    return problem;
}
- (NSArray<SCWindow *> *)otherWindows {
    NSMutableArray<SCWindow *> *others = [NSMutableArray array];
    NSHashTable<OinkDisplayCapture *> *captures = window_captures();
    @synchronized (captures) {
        for (OinkDisplayCapture *other in captures) {
            // A phone can show the same window.
            if (other != self && !atomic_load(&other->stopping) && other.window.windowID != self.window.windowID
                && other.window.owningApplication.processID == self.window.owningApplication.processID)
                [others addObject:other.window];
        }
    }
    return others;
}
// Configuration queue only. A program that has started since is asked for once.
- (SCRunningApplication *)application:(NSNumber *)pid {
    for (int attempt = 0; attempt < 2; attempt++) {
        for (SCRunningApplication *application in self.content.applications)
            if (application.processID == pid.intValue) return application;
        if (attempt || [self.strangers containsObject:pid]) break;
        [self.strangers addObject:pid];
        self.content = get_content(NULL) ?: self.content;
    }
    return nil;
}
// Configuration queue only. The stream goes on with this filter and part. ScreenCaptureKit refuses a
// part that lies outside of what the filter of the moment shows. So the window alone comes last, and
// its display first.
- (BOOL)showFilter:(SCContentFilter *)filter part:(CGRect)part {
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block BOOL changed = NO;
    void (^last)(NSError *) = ^(NSError *problem) {
        changed = !problem;
        dispatch_semaphore_signal(done);
    };
    self.configuration.sourceRect = part;
    if (filter == self.alone) {
        [self.stream updateConfiguration:self.configuration completionHandler:^(NSError *problem) {
            if (problem) last(problem);
            else [self.stream updateContentFilter:filter completionHandler:last];
        }];
    } else {
        [self.stream updateContentFilter:filter completionHandler:^(NSError *problem) {
            if (problem) last(problem);
            else [self.stream updateConfiguration:self.configuration completionHandler:last];
        }];
    }
    return dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) == 0 && changed;
}
// Configuration queue only. Shows the window where it stands on its display, with everything of
// the processes that have something open over it, or alone again without `owners`. Nothing leaves
// before both the filter and the part are in place. A window whose display cannot be shown stays
// alone in its picture until something else is open.
- (void)showOver:(NSSet<NSNumber *> *)owners at:(CGRect)place without:(NSArray<SCWindow *> *)others {
    SCContentFilter *filter = self.alone;
    CGRect part = self.whole;
    if (owners) {
        NSMutableArray<SCRunningApplication *> *shown = [NSMutableArray arrayWithObject:self.window.owningApplication];
        for (NSNumber *owner in owners) {
            SCRunningApplication *application = [self application:owner];
            if (application && application.processID != self.window.owningApplication.processID) [shown addObject:application];
        }
        CGDirectDisplayID standing = window_display(place);
        SCDisplay *display = nil;
        for (SCDisplay *candidate in self.content.displays) if (candidate.displayID == standing) display = candidate;
        if (!display) return;
        filter = [[SCContentFilter alloc] initWithDisplay:display includingApplications:shown exceptingWindows:others];
        CGPoint corner = CGDisplayBounds(standing).origin;
        part = CGRectOffset(place, -corner.x, -corner.y);
    }
    atomic_store(&switching, true);
    if ([self showFilter:filter part:part] || (owners && [self showFilter:self.alone part:self.whole])) {
        self.owners = owners;
        self.place = place;
        self.without = window_numbers(others);
    }
    // The last picture from before can still be on its way.
    [NSThread sleepForTimeInterval:0.02];
    dispatch_async(self.queue, ^{
        atomic_store(&self->switching, false);
        [self encodeLatest];
    });
}
// Configuration queue only. Looks again as long as something is open, or can still be opened.
- (void)look {
    self.looking = NO;
    if (atomic_load(&stopping) || atomic_load(&failed)) return;
    NSArray<SCWindow *> *others = [self otherWindows];
    CGRect place = CGRectNull;
    NSMutableSet<NSNumber *> *owners = [NSMutableSet set];
    NSNumber *own = @(self.window.owningApplication.processID);
    for (NSNumber *owner in owners_over(self.window, others, &place))
        if ([owner isEqual:own] || opens_windows([self application:owner])) [owners addObject:owner];
    if (owners.count) {
        if (![owners isEqual:self.owners] || !CGRectEqualToRect(place, self.place) || ![window_numbers(others) isEqual:self.without])
            [self showOver:owners at:place without:others];
    } else if (self.owners) {
        // Unlike the window alone, its place on a display does not end the stream with it.
        if (!window_record(self.window.windowID)) { [self report:WINDOW_UNAVAILABLE]; return; }
        [self showOver:nil at:CGRectNull without:others];
    }
    if (!owners.count && NSProcessInfo.processInfo.systemUptime >= self.lookUntil) return;
    self.looking = YES;
    __weak OinkDisplayCapture *weak = self;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_MSEC), self.configurationQueue, ^{ [weak look]; });
}
// Capture queue only: on each new screen picture, and from the pacing timer to
// retry a picture that waited for the encoder or to repeat a static screen.
- (void)encodeLatest {
    if (atomic_load(&stopping) || atomic_load(&failed) || atomic_load(&held) || atomic_load(&configuring)
        || atomic_load(&switching) || atomic_load(&windowHidden) || !self.latest) return;
    if (!self.encoder) {
        NSString *failure = nil;
        if (![self makeEncoder:&failure]) { [self report:failure]; return; }
    }
    CMTime pts = CMClockGetTime(CMClockGetHostTimeClock());
    if (!CMTIME_IS_NUMERIC(pts) || (CMTIME_IS_VALID(self.lastPTS) && CMTimeCompare(pts, self.lastPTS) <= 0)) return;
    uint64_t pts_us = (uint64_t)CMTimeConvertScale(pts, 1000000, kCMTimeRoundingMethod_Default).value;
    uint64_t previous_us = CMTIME_IS_VALID(self.lastPTS)
        ? (uint64_t)CMTimeConvertScale(self.lastPTS, 1000000, kCMTimeRoundingMethod_Default).value : 0;
    BOOL repeat = !self.fresh;
    uint32_t fps = (uint32_t)atomic_load(&targetFps);
    uint64_t slot = 0;
    if (repeat) {
        // Leave room for the first update after idle. A recovery request on a
        // static screen must not have to wait for the next keepalive.
        if (!oink_video_repeat_due(pts_us - previous_us, atomic_load(&inFlight), atomic_load(&forceKeyframe),
                                   self.independentWindow)) return;
    } else {
        slot = oink_video_fresh_slot(pts_us, self.freshSlotUs, fps);
        if (!slot) {
            // A periodic tick can miss the entire gap between two pictures.
            // Retry at the first eligible time, without retaining a stale image.
            if (!self.retryPending) {
                self.retryPending = YES;
                uint64_t delayUs = self.freshSlotUs + min_frame_us(fps) - pts_us;
                __weak OinkDisplayCapture *weak = self;
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(delayUs * NSEC_PER_USEC)), self.queue, ^{
                    OinkDisplayCapture *current = weak;
                    current.retryPending = NO;
                    if (current.fresh) [current encodeLatest];
                });
            }
            return;
        }
    }
    // A bounded encoder backlog drops raw frames, never a reference P-frame. A
    // waiting new picture stays fresh; the timer retries it on the next tick.
    if (atomic_load(&inFlight) >= 2) {
        if (!repeat && !self.waited) { self.waited = YES; atomic_fetch_add(&encoderBusy, 1); }
        return;
    }
    uint64_t duration_us = oink_video_frame_duration(pts_us, previous_us, fps);
    CMTime duration = CMTimeMake((int64_t)duration_us, 1000000);
    // A display gap can indicate sleep or a stalled encoder. An independent
    // window often has no updates for seconds: keep its valid prediction chain.
    // A real suspension clears lastPTS and forces a keyframe in either mode.
    if (previous_us == 0 || (!self.independentWindow && pts_us - previous_us > 1000000)) {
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
    } else {
        self.lastPTS = pts;
        if (!repeat) self.freshSlotUs = slot;
        self.fresh = NO;
        atomic_fetch_add(&submitted, 1);
        if (repeat) atomic_fetch_add(&repeated, 1);
    }
}
- (void)encoded:(CMSampleBufferRef)sample status:(OSStatus)status flags:(VTEncodeInfoFlags)flags context:(OinkFrameContext *)context {
    if (atomic_load(&stopping)) return;
    CMTime now = CMClockGetTime(CMClockGetHostTimeClock());
    int64_t callbackUs = CMTimeConvertScale(now, 1000000, kCMTimeRoundingMethod_Default).value;
    // A picture encoded before a hold began must not leave once the display may
    // have changed; the next delivered frame after the hold is a keyframe.
    if (atomic_load(&held) || atomic_load(&failed) || atomic_load(&configuring) || atomic_load(&windowHidden)) {
        atomic_store(&forceKeyframe, true);
        return;
    }
    if (status != noErr || !sample || (flags & kVTEncodeInfo_FrameDropped) || !CMSampleBufferDataIsReady(sample)) {
        atomic_fetch_add(&encoderDropped, 1);
        atomic_store(&forceKeyframe, true);
        if (status != noErr) [self report:[NSString stringWithFormat:@"H.264 output failed (%d)", (int)status]];
        return;
    }
    CMFormatDescriptionRef format = CMSampleBufferGetFormatDescription(sample);
    size_t parameterCount = 0;
    int nalLength = 0;
    const uint8_t *first = NULL; size_t firstLength = 0;
    status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, &first, &firstLength, &parameterCount, &nalLength);
    // RFC 6184 constrained baseline at or below level 5.2. Browsers decode the
    // level the frame size needs; validate the actual SPS, not the VT constant.
    if (status != noErr || !first || firstLength < 4 || (first[0] & 31) != 7
        || first[1] != 0x42 || (first[2] & 0x4f) != 0x40 || first[3] > 0x34
        || !((nalLength == 1) || (nalLength == 2) || (nalLength == 4))) {
        NSString *profile = first && firstLength >= 4 ? [NSString stringWithFormat:@"%02x", first[1]] : @"unavailable";
        NSString *constraints = first && firstLength >= 4 ? [NSString stringWithFormat:@"%02x", first[2]] : @"unavailable";
        NSString *level = first && firstLength >= 4 ? [NSString stringWithFormat:@"%02x", first[3]] : @"unavailable";
        [self report:[NSString stringWithFormat:
            @"hardware encoder output does not match constrained-baseline H.264 (profile=%@, constraints=%@, level=%@, nal_length=%d)",
            profile, constraints, level, nalLength]];
        return;
    }
    atomic_store(&spsLevel, first[3]);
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
    if (self.onFrame && !atomic_load(&stopping) && !atomic_load(&failed) && !atomic_load(&configuring)) {
        if (callbackUs > 0 && (uint64_t)callbackUs >= context->pts_us)
            atomic_fetch_add(&encodeTimeUs, (uint64_t)callbackUs - context->pts_us);
        atomic_fetch_add(&encodedFrames, 1);
        self.onFrame(self.callbackContext,
            data.bytes, data.length, (uint32_t)nalLength, parameters.bytes, parameters.length,
            context->pts_us, context->duration_us, context->geometry, (uint32_t)atomic_load(&targetFps));
    }
    [self.callbackLock unlock];
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    [self report:error.localizedDescription ?: (self.independentWindow ? WINDOW_UNAVAILABLE : @"display capture stopped")];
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
    id displayGuard = self.displayGuard;
    if (displayGuard) {
        self.displayGuard = nil;
        // The block keeps the guard alive until it is unregistered, even if
        // this wait times out; callbacks and unregistration share the main thread.
        on_main(2.0, ^{ CGDisplayRemoveReconfigurationCallback(display_reconfigured, (__bridge void *)displayGuard); });
    }
    // Once this lock is acquired, all Rust callbacks have returned. Revoking
    // the pointers makes even a late framework callback safe for Rust Drop.
    [self.callbackLock lock];
    self.onFrame = NULL; self.onError = NULL; self.callbackContext = NULL;
    [self.callbackLock unlock];
    if (self.independentWindow) {
        // Stop can race a slow reconfiguration. Revoke the Rust callbacks
        // above, then keep only the native owner alive until its queues drain.
        dispatch_semaphore_t drained = dispatch_semaphore_create(0);
        dispatch_async(self.configurationQueue, ^{
            if (self.started) {
                dispatch_semaphore_t stopped = dispatch_semaphore_create(0);
                [self.stream stopCaptureWithCompletionHandler:^(__unused NSError *error) {
                    dispatch_semaphore_signal(stopped);
                }];
                dispatch_semaphore_wait(stopped, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            }
            dispatch_async(self.queue, ^{
                [self cleanup];
                dispatch_semaphore_signal(drained);
            });
        });
        dispatch_semaphore_wait(drained, dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC));
        return;
    }
    dispatch_sync(self.configurationQueue, ^{});
    if (self.started) {
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [self.stream stopCaptureWithCompletionHandler:^(__unused NSError *error) { dispatch_semaphore_signal(done); }];
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    }
    dispatch_sync(self.queue, ^{ [self cleanup]; });
}
@end

// A display created moments ago may take a short while to become shareable.
static SCDisplay *shareable_display(CGDirectDisplayID displayID, char **error) {
    for (int attempt = 0; attempt < 20; attempt++) {
        char *problem = NULL;
        SCShareableContent *content = get_content(&problem);
        if (!content) { if (error) *error = problem; else free(problem); return nil; }
        for (SCDisplay *display in content.displays) if (display.displayID == displayID) return display;
        [NSThread sleepForTimeInterval:0.1];
    }
    set_error(error, @"the extended display is not available for capture");
    return nil;
}

static BOOL start_stream(OinkDisplayCapture *capture, SCContentFilter *filter, OinkVideoGeometry geometry,
                         char **error) {
    capture.geometry = geometry;
    SCStreamConfiguration *configuration = [SCStreamConfiguration new];
    configuration.width = geometry.width; configuration.height = geometry.height;
    // A floor of exactly one 60 Hz period drops every frame that WindowServer
    // delivers slightly early (measured: 56.4 of 58.2 source updates/s kept).
    // Admit early pictures here and pace them in encodeLatest. The capture
    // interval alone is not a reliable rate limit on 120 Hz displays.
    configuration.minimumFrameInterval = capture_interval(OinkDefaultFps);
    configuration.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    configuration.colorSpaceName = kCGColorSpaceITUR_709;
    configuration.queueDepth = 3;
    configuration.capturesAudio = NO;
    configuration.showsCursor = !capture.independentWindow;
    configuration.streamName = capture.independentWindow ? @"Meldow Window" : @"Meldow Extended Display";
    if (capture.independentWindow) {
        configuration.ignoreShadowsSingleWindow = YES;
        configuration.ignoreGlobalClipSingleWindow = YES;
        configuration.shouldBeOpaque = YES;
        // For the window on its display, see showOver.
        configuration.ignoreShadowsDisplay = YES;
        configuration.ignoreGlobalClipDisplay = YES;
        configuration.captureResolution = SCCaptureResolutionBest;
        configuration.scalesToFit = YES;
        configuration.preservesAspectRatio = NO;
        // The exact window was selected before starting capture. A static
        // application may never emit a second complete frame after startup.
        atomic_store(&capture->held, false);
    }
    capture.configuration = configuration;
    capture.stream = [[SCStream alloc] initWithFilter:filter configuration:configuration delegate:capture];
    NSError *failure = nil;
    if (![capture.stream addStreamOutput:capture type:SCStreamOutputTypeScreen sampleHandlerQueue:capture.queue error:&failure]) {
        [capture stop]; set_error(error, failure.localizedDescription); return NO;
    }
    dispatch_semaphore_t started = dispatch_semaphore_create(0);
    __block NSError *startFailure = nil;
    __block BOOL completed = NO, abandoned = NO;
    __weak SCStream *pending = capture.stream;
    [capture.stream startCaptureWithCompletionHandler:^(NSError *problem) {
        BOOL stopLate;
        @synchronized (started) {
            completed = YES;
            startFailure = problem;
            stopLate = abandoned && !problem;
        }
        if (stopLate) [pending stopCaptureWithCompletionHandler:^(__unused NSError *ignored) {}];
        dispatch_semaphore_signal(started);
    }];
    // Only one side of the timeout race is responsible for stopping a
    // successful stream. A late start never touches the Rust callback context.
    dispatch_time_t deadline = capture.independentWindow
        ? dispatch_time(DISPATCH_TIME_NOW, 6 * NSEC_PER_SEC) : DISPATCH_TIME_FOREVER;
    if (dispatch_semaphore_wait(started, deadline) != 0) {
        @synchronized (started) {
            abandoned = YES;
            capture.started = completed && !startFailure;
        }
        [capture stop];
        set_error(error, @"window capture start timed out");
        return NO;
    }
    if (startFailure) { [capture stop]; set_error(error, startFailure.localizedDescription); return NO; }
    capture.started = YES;
    return YES;
}

void *oink_video_start_window(uint32_t windowID, int32_t expectedPID, OinkVideoGeometry geometry, void *context,
                              OinkVideoFrame onFrame, OinkVideoError onError, char **error) {
    @autoreleasepool {
        if (!valid_geometry(geometry)) { set_error(error, @"invalid window capture geometry"); return NULL; }
        SCShareableContent *content = get_content(error);
        if (!content) return NULL;
        SCWindow *selected = nil;
        for (SCWindow *window in content.windows) {
            if (window.windowID == windowID && window.owningApplication.processID == expectedPID && shareable(window)) {
                selected = window;
                break;
            }
        }
        if (!selected) { set_error(error, WINDOW_UNAVAILABLE); return NULL; }
        // Never substitute a display, an application, or another window from
        // the same process. Occlusion on the source must not change the pixels.
        // Only what is open over the window itself is shown with it, see look.
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:selected];
        OinkDisplayCapture *capture = [OinkDisplayCapture new];
        capture.independentWindow = YES;
        capture.window = selected; capture.alone = filter; capture.content = content;
        capture.strangers = [NSMutableSet set];
        capture.callbackContext = context; capture.onFrame = onFrame; capture.onError = onError;
        if (!start_stream(capture, filter, geometry, error)) return NULL;
        capture.whole = capture.configuration.sourceRect;
        NSHashTable<OinkDisplayCapture *> *captures = window_captures();
        @synchronized (captures) { [captures addObject:capture]; }
        return (__bridge_retained void *)capture;
    }
}

void *oink_video_start_display(uint32_t displayID, OinkVideoGeometry geometry, void *context,
                               OinkVideoFrame onFrame, OinkVideoError onError, char **error) {
    @autoreleasepool {
        if (!valid_geometry(geometry)) { set_error(error, @"invalid display capture geometry"); return NULL; }
        // Capture only ever starts on a dedicated Meldow extended display.
        if (!oink_vdisplay_is_dedicated(displayID)) { set_error(error, NOT_DEDICATED); return NULL; }
        SCDisplay *display = shareable_display(displayID, error);
        if (!display) return NULL;
        OinkDisplayCapture *capture = [OinkDisplayCapture new];
        capture.callbackContext = context; capture.onFrame = onFrame; capture.onError = onError;
        capture.displayID = displayID;
        OinkDisplayGuard *displayGuard = [OinkDisplayGuard new];
        displayGuard.capture = capture;
        __block BOOL guarded = NO;
        on_main(2.0, ^{ guarded = CGDisplayRegisterReconfigurationCallback(display_reconfigured, (__bridge void *)displayGuard) == kCGErrorSuccess; });
        if (!guarded) {
            on_main(2.0, ^{ CGDisplayRemoveReconfigurationCallback(display_reconfigured, (__bridge void *)displayGuard); });
            set_error(error, @"extended_display_busy: the Mac did not respond while preparing the extended display");
            return NULL;
        }
        capture.displayGuard = displayGuard;
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
        if (!start_stream(capture, filter, geometry, error)) return NULL;
        // The arrangement may have changed between the first check and the
        // callback registration without a callback for it: confirm the current
        // state before any frame is delivered. Releasing on the main thread
        // keeps this ordered with reconfiguration callbacks.
        __block BOOL confirmed = NO;
        __weak OinkDisplayCapture *confirming = capture;
        BOOL answered = on_main(2.0, ^{
            OinkDisplayCapture *current = confirming;
            if (!current || !display_dedicated(current.displayID)) return;
            current.confirmedBounds = CGDisplayBounds(current.displayID);
            atomic_store(&current->held, false);
            confirmed = YES;
        });
        if (!answered || !confirmed) {
            [capture stop];
            set_error(error, answered ? NOT_DEDICATED
                : @"extended_display_busy: the Mac did not respond while preparing the extended display");
            return NULL;
        }
        dispatch_sync(capture.queue, ^{
            capture.timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, capture.queue);
            [capture scheduleTimer:OinkDefaultFps];
            __weak OinkDisplayCapture *weakCapture = capture;
            dispatch_source_set_event_handler(capture.timer, ^{
                OinkDisplayCapture *strong = weakCapture;
                if (!strong) return;
                [strong encodeLatest];
                // A safety net beside the reconfiguration callback, about twice a
                // second; it never releases a hold, only ends a lost display.
                if (++strong.ticks % (atomic_load(&strong->targetFps) / 2) == 0 && !atomic_exchange(&strong->checking, true)) {
                    dispatch_async(dispatch_get_main_queue(), ^{
                        OinkDisplayCapture *current = weakCapture;
                        if (!current) return;
                        [current verifyDisplay:NO];
                        atomic_store(&current->checking, false);
                    });
                }
            });
            dispatch_resume(capture.timer);
        });
        return (__bridge_retained void *)capture;
    }
}
// Return no rectangle while a move is in progress. CoreGraphics can expose
// new bounds before the main-thread callback has verified they are dedicated.
OinkRect oink_video_confirmed_bounds(void *handle) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture || atomic_load(&capture->held) || atomic_load(&capture->changingFormat)
        || atomic_load(&capture->stopping) || atomic_load(&capture->failed)) return (OinkRect){0};
    CGRect bounds = capture.confirmedBounds;
    if (!CGRectEqualToRect(bounds, CGDisplayBounds(capture.displayID)) || atomic_load(&capture->held))
        return (OinkRect){0};
    return (OinkRect){ bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height };
}
bool oink_video_resize(void *handle, OinkVideoGeometry geometry) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture || !valid_geometry(geometry)) return false;
    dispatch_async(capture.configurationQueue, ^{ [capture configureGeometry:&geometry embeddedCursor:nil fps:0]; });
    return true;
}
bool oink_video_set_frame_rate(void *handle, uint32_t fps) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture || !valid_fps(fps) || atomic_load(&capture->stopping) || atomic_load(&capture->failed)) return false;
    dispatch_async(capture.configurationQueue, ^{ [capture configureGeometry:NULL embeddedCursor:nil fps:fps]; });
    return true;
}
// Adapt in place. Rebuilding the encoder here would induce another IDR burst
// precisely when the receiver is already asking for recovery.
bool oink_video_set_bitrate_percent(void *handle, uint32_t percent, void (*rejected)(uint32_t, int32_t)) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture || percent < 50 || percent > 100 || atomic_load(&capture->stopping)
        || atomic_load(&capture->failed)) return false;
    dispatch_async(capture.queue, ^{
        if (atomic_load(&capture->stopping) || atomic_load(&capture->failed) || capture.bitratePercent == percent) return;
        if (capture.encoder) {
            uint32_t fps = (uint32_t)atomic_load(&capture->targetFps);
            int64_t bitrate = oink_video_bitrate(capture.geometry.width, capture.geometry.height, percent, fps);
            OSStatus status = VTSessionSetProperty(capture.encoder, kVTCompressionPropertyKey_AverageBitRate,
                                                   (__bridge CFNumberRef)@(bitrate));
            if (status != noErr) {
                if (rejected) rejected(percent, status);
                return;
            }
            atomic_store(&capture->targetBps, bitrate);
        }
        // An update between clearEncoder and makeEncoder sets the next initial rate.
        capture.bitratePercent = percent;
    });
    return true;
}
bool oink_video_set_embedded_cursor(void *handle, bool embedded, char **error) {
    @autoreleasepool {
        OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
        if (!capture || [NSThread isMainThread]) {
            set_error(error, @"display capture must be configured outside the main thread");
            return false;
        }
        __block NSString *problem = nil;
        dispatch_sync(capture.configurationQueue, ^{
            problem = [capture configureGeometry:NULL embeddedCursor:@(embedded) fps:0];
        });
        if (problem) set_error(error, problem);
        return problem == nil;
    }
}
void oink_video_counters(void *handle, OinkVideoCounters *out) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture || !out) return;
    *out = (OinkVideoCounters){
        atomic_load(&capture->screenFrames), atomic_load(&capture->submitted), atomic_load(&capture->repeated),
        atomic_load(&capture->encodedFrames), atomic_load(&capture->encoderDropped), atomic_load(&capture->encoderBusy),
        atomic_load(&capture->spsLevel), atomic_load(&capture->targetBps),
        atomic_load(&capture->targetFps), atomic_load(&capture->encodeTimeUs),
    };
}
// Keep consuming changes into the single latest buffer while the viewer
// is minimized. Reopening must refresh even a window that is now static.
void oink_video_set_window_visible(void *handle, bool visible) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture || !capture.independentWindow) return;
    dispatch_async(capture.queue, ^{
        bool wasHidden = atomic_exchange(&capture->windowHidden, !visible);
        if (visible && wasHidden) {
            atomic_store(&capture->forceKeyframe, true);
            [capture encodeLatest];
        }
    });
}
// Something may open over the window from now on, for that many seconds: a menu or a sheet.
void oink_video_look(void *handle, double seconds) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture.window) return;
    dispatch_async(capture.configurationQueue, ^{
        capture.lookUntil = fmax(capture.lookUntil, NSProcessInfo.processInfo.systemUptime + seconds);
        if (!capture.looking) [capture look];
    });
}
void oink_video_keyframe(void *handle) {
    OinkDisplayCapture *capture = (__bridge OinkDisplayCapture *)handle;
    if (!capture) return;
    atomic_store(&capture->forceKeyframe, true);
    if (capture.independentWindow) dispatch_async(capture.queue, ^{ [capture encodeLatest]; });
}
void oink_video_stop(void *handle) {
    @autoreleasepool {
        OinkDisplayCapture *capture = (__bridge_transfer OinkDisplayCapture *)handle;
        [capture stop];
    }
}
void oink_video_free(char *value) { free(value); }

// The screen that `area` lies on. Asking for the screens takes longer than a picture, so the
// answer is kept until a picture of it fails or the screen is no longer where it was. After
// two screens have changed places, the kept one would show the other screen's picture.
// Where a screen is comes from CGDisplayBounds alone: the frame in the answer is as old as
// the answer, and the screens may have changed places while that was on its way.
static SCDisplay *screenshot_display(CGRect area, BOOL again, char **error) {
    static SCDisplay *kept;
    // Where the system had `kept` when it was found.
    static CGRect place;
    CGPoint middle = CGPointMake(CGRectGetMidX(area), CGRectGetMidY(area));
    @synchronized ([SCDisplay class]) {
        BOOL there = kept && CGRectEqualToRect(CGDisplayBounds(kept.displayID), place);
        if (again || !there || !CGRectContainsPoint(place, middle)) {
            kept = nil;
            for (SCDisplay *display in get_content(error).displays)
                if (CGRectContainsPoint(CGDisplayBounds(display.displayID), middle)) kept = display;
            if (kept) place = CGDisplayBounds(kept.displayID);
            else if (error && !*error) set_error(error, @"that screen is not available for a picture");
        }
        return kept;
    }
}

// One picture of the part `area` of the desktop, in global points, for an AI program on a
// paired computer: `width` x `height` pixels of RGB, top row first. Never on the main thread.
bool oink_video_screenshot(OinkRect area, uint32_t width, uint32_t height, uint8_t *rgb, char **error) {
    @autoreleasepool {
        // The permission may have been given in System Settings since the last look.
        if (!oink_video_recording_allowed()) oink_video_refresh_recording_allowed();
        CGRect wanted = CGRectMake(area.x, area.y, area.width, area.height);
        NSString *problem = @"the screen gave no picture";
        for (int attempt = 0; attempt < 2; attempt++) {
            SCDisplay *display = screenshot_display(wanted, attempt > 0, error);
            if (!display) return false;
            SCStreamConfiguration *configuration = [SCStreamConfiguration new];
            CGPoint corner = CGDisplayBounds(display.displayID).origin;
            configuration.sourceRect = CGRectOffset(wanted, -corner.x, -corner.y);
            configuration.width = width; configuration.height = height;
            configuration.scalesToFit = YES; configuration.preservesAspectRatio = NO;
            configuration.showsCursor = NO;
            configuration.colorSpaceName = kCGColorSpaceSRGB;
            SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
            // Holds the picture or the error. Only the handler touches it after a timeout.
            NSMutableArray *result = [NSMutableArray new];
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            [SCScreenshotManager captureImageWithFilter:filter configuration:configuration
                completionHandler:^(CGImageRef picture, NSError *failure) {
                    if (picture) [result addObject:(__bridge id)picture];
                    else if (failure) [result addObject:failure];
                    dispatch_semaphore_signal(done);
                }];
            if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) break;
            id answer = result.firstObject;
            if ([answer isKindOfClass:[NSError class]]) { problem = [answer localizedDescription]; continue; }
            if (!answer) continue;
            CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            NSMutableData *pixels = [NSMutableData dataWithLength:(NSUInteger)width * height * 4];
            CGContextRef context = CGBitmapContextCreate(pixels.mutableBytes, width, height, 8, (size_t)width * 4,
                space, (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
            CGColorSpaceRelease(space);
            if (!context) break;
            CGContextDrawImage(context, CGRectMake(0, 0, width, height), (__bridge CGImageRef)answer);
            CGContextRelease(context);
            const uint8_t *from = pixels.bytes;
            for (size_t n = 0; n < (size_t)width * height; n++) memcpy(rgb + n * 3, from + n * 4, 3);
            return true;
        }
        if (error && !*error) set_error(error, problem);
        return false;
    }
}
