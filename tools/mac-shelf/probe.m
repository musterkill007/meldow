// Throwaway: the product's own native code shares windows of a small application on an unseen screen,
// while that application opens menus, lists, sheets and questions.
#import <Carbon/Carbon.h>
#import <objc/runtime.h>
#include "../../crates/oink-video/native/capture.m"

bool oink_video_recording_allowed(void) { return CGPreflightScreenCaptureAccess(); }
bool oink_video_refresh_recording_allowed(void) { return false; }

static CGDirectDisplayID unseen;
static void *screenHandle;
static CGRect V;
static CFAbsoluteTime mark;

static void pause_ms(int ms) { usleep((useconds_t)ms * 1000); }
static double since(void) { return (CFAbsoluteTimeGetCurrent() - mark) * 1000; }

static NSString *said(CGRect r) {
    if (CGRectIsNull(r)) return @"[none]";
    return [NSString stringWithFormat:@"[%.0f,%.0f %.0fx%.0f]", r.origin.x, r.origin.y, r.size.width, r.size.height];
}

// ---- What accessibility says

static id ax(id element, CFStringRef name) {
    CFTypeRef value = NULL;
    if (!element || AXUIElementCopyAttributeValue((__bridge AXUIElementRef)element, name, &value) != kAXErrorSuccess) return nil;
    return CFBridgingRelease(value);
}

static CGRect ax_frame(id element) {
    CGPoint p = CGPointZero;
    CGSize s = CGSizeZero;
    id position = ax(element, kAXPositionAttribute), size = ax(element, kAXSizeAttribute);
    if (position) AXValueGetValue((__bridge AXValueRef)position, kAXValueTypeCGPoint, &p);
    if (size) AXValueGetValue((__bridge AXValueRef)size, kAXValueTypeCGSize, &s);
    return (CGRect){ p, s };
}

static CGWindowID ax_number(id element) {
    CGWindowID n = 0;
    if (element) window_id_function()((__bridge AXUIElementRef)element, &n);
    return n;
}

static NSString *ax_text(id element, CFStringRef name) {
    id value = ax(element, name);
    return [value isKindOfClass:NSString.class] ? value : @"";
}

static id ax_application(pid_t pid) { return CFBridgingRelease(AXUIElementCreateApplication(pid)); }

static id ax_window(pid_t pid, NSString *title) {
    for (id window in ax(ax_application(pid), kAXWindowsAttribute)) if ([ax_text(window, kAXTitleAttribute) containsString:title]) return window;
    return nil;
}

static id ax_find(id element, NSString *role, NSString *title, int depth) {
    if ([ax_text(element, kAXRoleAttribute) isEqual:role] && (!title || [ax_text(element, kAXTitleAttribute) isEqual:title])) return element;
    if (depth <= 0) return nil;
    for (id child in ax(element, kAXChildrenAttribute)) {
        id found = ax_find(child, role, title, depth - 1);
        if (found) return found;
    }
    return nil;
}

static void tell_windows(pid_t pid) {
    for (NSDictionary *w in visible_windows()) {
        CGRect r;
        if (!record_rect(w, &r) || !CGRectIntersectsRect(r, V)) continue;
        printf("   window %d of %s (%d) layer %d alpha %.1f %s '%s'\n", [w[(id)kCGWindowNumber] intValue],
               [w[(id)kCGWindowOwnerName] UTF8String] ?: "", [w[(id)kCGWindowOwnerPID] intValue], [w[(id)kCGWindowLayer] intValue],
               [w[(id)kCGWindowAlpha] doubleValue], said(r).UTF8String, [w[(id)kCGWindowName] UTF8String] ?: "");
    }
    id application = ax_application(pid), focused = ax(application, kAXFocusedWindowAttribute);
    printf("   focused: %u %s %s '%s'", ax_number(focused), ax_text(focused, kAXRoleAttribute).UTF8String,
           ax_text(focused, kAXSubroleAttribute).UTF8String, ax_text(focused, kAXTitleAttribute).UTF8String);
    for (id parent = ax(focused, kAXParentAttribute); parent; parent = ax(parent, kAXParentAttribute))
        printf(" in %u %s", ax_number(parent), ax_text(parent, kAXRoleAttribute).UTF8String);
    printf("\n");
    for (id window in ax(application, kAXWindowsAttribute)) {
        CGWindowID n = ax_number(window);
        printf("   accessible: %u %s %s modal %d %s '%s' alone %d\n", n, ax_text(window, kAXRoleAttribute).UTF8String,
               ax_text(window, kAXSubroleAttribute).UTF8String, [ax(window, kAXModalAttribute) boolValue], said(ax_frame(window)).UTF8String,
               ax_text(window, kAXTitleAttribute).UTF8String, oink_window_stands_alone(n, pid));
    }
}

// ---- The mouse and the keyboard

static void mouse(CGEventType type, CGPoint at, CGMouseButton button) {
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
    CGEventRef event = CGEventCreateMouseEvent(source, type, at, button);
    if (type != kCGEventMouseMoved) CGEventSetIntegerValueField(event, kCGMouseEventClickState, 1);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    CFRelease(source);
    pause_ms(30);
}

static void key(CGKeyCode code, CGEventFlags flags) {
    for (int down = 1; down >= 0; down--) {
        CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
        CGEventRef event = CGEventCreateKeyboardEvent(source, code, down);
        CGEventSetFlags(event, flags);
        CGEventPost(kCGHIDEventTap, event);
        CFRelease(event);
        CFRelease(source);
        pause_ms(30);
    }
}

// ---- Pictures

static void show(NSString *name, CGImageRef image, CGFloat widest) {
    if (!image) { printf("   no picture %s\n", name.UTF8String); return; }
    CGFloat w = CGImageGetWidth(image), h = CGImageGetHeight(image), k = fmin(1, widest / w);
    CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef context = CGBitmapContextCreate(NULL, (size_t)(w * k), (size_t)(h * k), 8, 0, rgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
    CGColorSpaceRelease(rgb);
    CGContextDrawImage(context, CGRectMake(0, 0, (size_t)(w * k), (size_t)(h * k)), image);
    CGImageRef small = CGBitmapContextCreateImage(context);
    CGContextRelease(context);
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:small];
    CGImageRelease(small);
    NSData *data = [rep representationUsingType:NSBitmapImageFileTypeJPEG properties:@{ NSImageCompressionFactor: @0.5 }];
    printf("PICTURE %s %s\n", name.UTF8String, [data base64EncodedStringWithOptions:0].UTF8String);
}

static void screen(NSString *name) {
    SCShareableContent *all = get_content(NULL);
    SCDisplay *display = nil;
    CGDirectDisplayID which = [name hasPrefix:@"staged"] ? CGMainDisplayID() : unseen;
    for (SCDisplay *d in all.displays) if (d.displayID == which) display = d;
    if (!display) { printf("   no screen for %s\n", name.UTF8String); return; }
    SCStreamConfiguration *c = [SCStreamConfiguration new];
    c.width = (size_t)CGDisplayBounds(which).size.width;
    c.height = (size_t)CGDisplayBounds(which).size.height;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    [SCScreenshotManager captureImageWithFilter:[[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]] configuration:c
                              completionHandler:^(CGImageRef image, NSError *error) {
        if (error) printf("   screenshot: %s\n", error.localizedDescription.UTF8String);
        else show([name stringByAppendingString:@"-screen"], image, 900);
        dispatch_semaphore_signal(done);
    }];
    dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 6 * NSEC_PER_SEC));
}

// ---- A shared window, as the owner in the product keeps it

@interface Shared : NSObject {
@public
    void *handle;
}
@property NSString *name;
@property CGWindowID window;
@property pid_t pid;
@property CGRect frame;
@property uint64_t revision;
@property NSMutableData *stream;
@property BOOL restart;
@property NSUInteger coded, samples;
@property int status;
@property NSMutableArray<NSString *> *notes;
/// What the owner in the product knows of it: when it began to be missing, and when it is looked at again.
@property double missing, next;
@property BOOL gone;
@end
@implementation Shared
@end

static NSMutableArray<Shared *> *sharedWindows;
/// The window that a scene is about. Without one, all count.
static Shared *subject;

// The capture threads ask as well.
static NSArray<Shared *> *all_shared(void) {
    @synchronized (Shared.class) { return [sharedWindows copy]; }
}

static void took(void *context, const uint8_t *data, size_t length, uint32_t nal, const uint8_t *parameters, size_t parametersLength,
                 uint64_t pts, uint64_t duration, OinkVideoGeometry geometry, uint32_t fps) {
    static const uint8_t code[] = { 0, 0, 0, 1 };
    Shared *s = (__bridge Shared *)context;
    @synchronized (s) {
        if (parametersLength && s.restart) {
            s.restart = NO;
            s.coded = 0;
            [s.stream setLength:0];
        }
        if (parametersLength) [s.stream appendBytes:parameters length:parametersLength];
        for (size_t at = 0; at + nal <= length;) {
            size_t size = 0;
            for (uint32_t i = 0; i < nal; i++) size = size << 8 | data[at + i];
            at += nal;
            if (size > length - at) break;
            [s.stream appendBytes:code length:4];
            [s.stream appendBytes:data + at length:size];
            at += size;
        }
        s.coded++;
    }
}
static void refused(void *context, const char *message) {
    printf("   %s ended: %s\n", ((__bridge Shared *)context).name.UTF8String, message);
}

static Shared *owner_of(id capture) {
    for (Shared *s in all_shared()) if (s->handle == (__bridge void *)capture) return s;
    return nil;
}

// Every sample that is out of the ordinary, and every change of what the stream shows.
static IMP plainSample, plainFilter;
static void sampled(id self, SEL selector, SCStream *stream, CMSampleBufferRef sample, SCStreamOutputType type) {
    Shared *s = owner_of(self);
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSDictionary *info = attachments.firstObject;
    CGRect content = CGRectNull;
    if (info[SCStreamFrameInfoContentRect]) CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)info[SCStreamFrameInfoContentRect], &content);
    BOOL switching = atomic_load(&((OinkDisplayCapture *)self)->switching);
    int status = [info[SCStreamFrameInfoStatus] intValue];
    @synchronized (s) {
        s.samples++;
        BOOL changed = status != s.status;
        s.status = status;
        if (switching || changed || status == SCFrameStatusStarted || s.notes.count < 3) {
            [s.notes addObject:[NSString stringWithFormat:@"%.0f ms: status %d%s content %@ scale %.2f %.2f", since(), status,
                switching ? " switching" : "", said(content), [info[SCStreamFrameInfoScaleFactor] doubleValue], [info[SCStreamFrameInfoContentScale] doubleValue]]];
        }
    }
    ((void (*)(id, SEL, SCStream *, CMSampleBufferRef, SCStreamOutputType))plainSample)(self, selector, stream, sample, type);
}
static BOOL filtered(id self, SEL selector, SCContentFilter *filter, CGRect part) {
    double began = since();
    BOOL changed = ((BOOL (*)(id, SEL, SCContentFilter *, CGRect))plainFilter)(self, selector, filter, part);
    Shared *s = owner_of(self);
    @synchronized (s) {
        [s.notes addObject:[NSString stringWithFormat:@"%.0f ms: shows %@ since %.0f ms: %d", began, said(part), since(), changed]];
    }
    return changed;
}

static IMP plainStop;
static void stopped(id self, SEL selector, SCStream *stream, NSError *error) {
    printf("   %.0f ms: the system ended the stream: %s %ld %s\n", since(), error.domain.UTF8String, (long)error.code, error.localizedDescription.UTF8String);
    ((void (*)(id, SEL, SCStream *, NSError *))plainStop)(self, selector, stream, error);
}

static CGRect standing(CGWindowID window, pid_t pid) {
    char *json = oink_window_observed(window, pid);
    if (!json) return CGRectNull;
    NSDictionary *found = [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:json length:strlen(json)] options:0 error:NULL];
    free(json);
    NSDictionary *r = found[@"rect"];
    return r ? CGRectMake([r[@"x"] doubleValue], [r[@"y"] doubleValue], [r[@"width"] doubleValue], [r[@"height"] doubleValue]) : CGRectNull;
}

static OinkVideoGeometry geometry_of(Shared *s, double density) {
    CGRect r = s.frame;
    return (OinkVideoGeometry){ ++s.revision, r.origin.x, r.origin.y, r.size.width, r.size.height,
        (uint32_t)llround(r.size.width * density) & ~1u, (uint32_t)llround(r.size.height * density) & ~1u };
}

// Brings a window to the unseen screen and sends it, with the calls and in the order of the product.
static Shared *share_window(pid_t pid, CGWindowID window, NSString *title, uint32_t place) {
    Shared *s = [Shared new];
    s.name = title;
    s.window = window;
    s.pid = pid;
    s.stream = [NSMutableData data];
    s.notes = [NSMutableArray array];
    char *error = NULL, *original = oink_window_move_to_display(s.window, pid, V.origin.x, V.origin.y, V.size.width, V.size.height, &error);
    printf("== share %s %u: %s %s\n", title.UTF8String, s.window, original ?: "not moved", error ?: "");
    free(original); free(error);
    error = NULL;
    printf("   parked: %d\n", oink_window_park(s.window, pid, place));
    pause_ms(300);
    s.frame = standing(s.window, pid);
    printf("   stands at %s, focused %d\n", said(s.frame).UTF8String, oink_window_focus(s.window, pid, false));
    if (CGRectIsNull(s.frame)) return nil;
    s->handle = oink_video_start_window(s.window, pid, geometry_of(s, oink_window_scale(s.frame.origin.x, s.frame.origin.y, s.frame.size.width, s.frame.size.height)),
                                        (__bridge_retained void *)s, took, refused, &error);
    if (!s->handle) { printf("   not captured: %s\n", error ?: ""); return nil; }
    @synchronized (Shared.class) { [sharedWindows addObject:s]; }
    return s;
}

static Shared *share(pid_t pid, NSString *title, uint32_t place) {
    id window = nil;
    for (int n = 0; n < 200 && !window; n++) { window = ax_window(pid, title); if (!window) pause_ms(100); }
    return share_window(pid, ax_number(window), title, place);
}

// As the owner does once a second: a window of the application that stands alone and is not known yet.
static Shared *take_along(Shared *beside, NSString *name) {
    char *json = oink_windows_on(V.origin.x, V.origin.y, V.size.width, V.size.height);
    printf("   windows on the screen: %s\n", json ?: "");
    NSArray *all = json ? [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:json length:strlen(json)] options:0 error:NULL] : nil;
    free(json);
    for (NSDictionary *w in all) {
        CGWindowID n = [w[@"id"] unsignedIntValue];
        BOOL known = NO;
        for (Shared *s in all_shared()) known |= s.window == n;
        if (!known && [w[@"pid"] intValue] == beside.pid && oink_window_stands_alone(n, beside.pid)) return share_window(beside.pid, n, name, 0);
    }
    printf("   nothing to take along\n");
    return nil;
}

static OinkDisplayCapture *capture_of(Shared *s) { return (__bridge OinkDisplayCapture *)s->handle; }

/// As the owner does twice a second for each window.
static void observe(void) {
    dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0));
    dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, 500 * NSEC_PER_MSEC, 10 * NSEC_PER_MSEC);
    dispatch_source_set_event_handler(timer, ^{
        for (Shared *s in all_shared()) oink_video_look(s->handle, 0);
    });
    dispatch_resume(timer);
    static dispatch_source_t kept;
    kept = timer;
}

static void picture_of(Shared *s, NSString *name) {
    __block CGImageRef image = NULL;
    OinkDisplayCapture *capture = capture_of(s);
    dispatch_sync(capture.queue, ^{ if (capture.latest) VTCreateCGImageFromCVPixelBuffer(capture.latest, NULL, &image); });
    show([NSString stringWithFormat:@"%@-%@", name, s.name], image, 700);
    if (image) CGImageRelease(image);
}

static void begin(void) {
    for (Shared *s in all_shared()) {
        @synchronized (s) { s.restart = YES; s.samples = 0; [s.notes removeAllObjects]; }
        oink_video_keyframe(s->handle);
    }
    pause_ms(150);
    mark = CFAbsoluteTimeGetCurrent();
}

/// Whether input at the point would go through, by the rule of the owner.
static void admitted(Shared *s, NSString *what, CGPoint at) {
    BOOL focus = oink_window_ensure_focus(s.window, s.pid, s.frame.origin.x, s.frame.origin.y, s.frame.size.width, s.frame.size.height);
    printf("   input %s at %.0f,%.0f: focus %d, takes %d\n", what.UTF8String, at.x, at.y, focus, oink_window_takes(s.window, s.pid, at.x, at.y));
}

static void press(Shared *s, CGPoint at, BOOL right) {
    mouse(kCGEventMouseMoved, at, kCGMouseButtonLeft);
    pause_ms(60);
    admitted(s, @"before the press", at);
    mouse(right ? kCGEventRightMouseDown : kCGEventLeftMouseDown, at, right ? kCGMouseButtonRight : kCGMouseButtonLeft);
    oink_video_look(s->handle, 0.5);
    mouse(right ? kCGEventRightMouseUp : kCGEventLeftMouseUp, at, right ? kCGMouseButtonRight : kCGMouseButtonLeft);
    oink_video_look(s->handle, 0.5);
}

static void type(Shared *s, CGKeyCode code, CGEventFlags flags) {
    key(code, flags);
    oink_video_look(s->handle, 0.5);
}

static CGPoint middle(CGRect r) { return CGPointMake(CGRectGetMidX(r), CGRectGetMidY(r)); }

/// A question or a file dialog: shared like a window, answered by a button in its picture.
static void answered(Shared *beside, NSString *name, NSString *button) {
    Shared *question = take_along(beside, name);
    if (!question) return;
    pause_ms(900);
    tell_windows(beside.pid);
    admitted(question, @"on the question", middle(question.frame));
    CGRect a = beside.frame;
    admitted(beside, @"on the window behind it", CGPointMake(a.origin.x + 20, CGRectGetMaxY(a) - 20));
    picture_of(question, @"own");
    id window = nil;
    for (id one in ax(ax_application(question.pid), kAXWindowsAttribute)) if (ax_number(one) == question.window) window = one;
    id found = ax_find(window, NSAccessibilityButtonRole, button, 8);
    printf("   its button %s: %s\n", button.UTF8String, said(ax_frame(found)).UTF8String);
    if (found) press(question, middle(ax_frame(found)), NO);
    pause_ms(900);
    printf("   still there: %d\n", oink_window_absence(question.window, question.pid) != OinkWindowClosed && ax_find(window, NSAccessibilityButtonRole, button, 8));
    @synchronized (Shared.class) { [sharedWindows removeObject:question]; }
    oink_video_stop(question->handle);
}

static void press_button(Shared *s, NSString *title) {
    id button = ax_find(ax_window(s.pid, s.name), NSAccessibilityButtonRole, title, 3);
    if (!button) { printf("   there is no button %s\n", title.UTF8String); return; }
    press(s, middle(ax_frame(button)), NO);
}

static void tell(NSString *name, BOOL whole, BOOL video) {
    for (Shared *s in all_shared()) {
        OinkDisplayCapture *capture = capture_of(s);
        @synchronized (s) {
            printf("   %s: %lu samples, %lu coded, over it: %s at %s\n", s.name.UTF8String, (unsigned long)s.samples, (unsigned long)s.coded,
                   capture.owners ? [[capture.owners.allObjects componentsJoinedByString:@" "] UTF8String] : "nothing", said(capture.owners ? capture.place : CGRectNull).UTF8String);
            for (NSUInteger n = 0; n < s.notes.count; n++) if (n < 14 || n + 4 > s.notes.count) printf("      %s\n", s.notes[n].UTF8String);
            if (video && (!subject || s == subject) && s.stream.length < 2000000)
                printf("H264 %s-%s %s\n", name.UTF8String, s.name.UTF8String, [s.stream base64EncodedStringWithOptions:0].UTF8String);
        }
        if (!subject || s == subject || capture.owners) picture_of(s, name);
    }
    if (whole) screen(name);
}

static void close_window(id window) {
    id button = ax(window, kAXCloseButtonAttribute);
    printf("   closed: %d\n", button ? (int)AXUIElementPerformAction((__bridge AXUIElementRef)button, kAXPressAction) : -1);
}

/// One thing that the application opens and closes again.
static void scene(NSString *name, Shared *s, void (^open)(void), int ms, void (^then)(void), void (^close)(void)) {
    printf("== %s\n", name.UTF8String);
    subject = s;
    begin();
    open();
    pause_ms(ms);
    tell_windows(s.pid);
    if (then) then();
    tell(name, YES, NO);
    close();
    pause_ms(900);
    // Both changes are in this one stream.
    tell([name stringByAppendingString:@"-after"], NO, YES);
    subject = nil;
}

static pid_t running(NSString *bundle) {
    for (int n = 0; n < 100; n++) {
        NSRunningApplication *a = [NSRunningApplication runningApplicationsWithBundleIdentifier:bundle].firstObject;
        if (a) return a.processIdentifier;
        pause_ms(100);
    }
    return 0;
}

/// The first thing of the application over the window, front to back.
static CGRect opened(Shared *s) {
    for (NSDictionary *w in visible_windows()) {
        CGRect r;
        if ([w[(id)kCGWindowNumber] unsignedIntValue] == s.window) break;
        if ([w[(id)kCGWindowOwnerPID] intValue] == s.pid && record_rect(w, &r) && r.size.height > 30) return r;
    }
    return CGRectNull;
}

// ---- The parts

static void menus(void) {
    pid_t pid = running(@"trial.stage");
    Shared *beta = share(pid, @"Beta", 0), *alpha = share(pid, @"Alpha", 1);
    if (!alpha || !beta) return;
    observe();
    oink_window_focus(alpha.window, pid, true);
    pause_ms(800);
    id window = ax_window(pid, @"Alpha");
    CGRect text = ax_frame(ax_find(window, NSAccessibilityTextAreaRole, nil, 4)), a = alpha.frame;
    void (^escape)(void) = ^{ type(alpha, 53, 0); };
    printf("== plain\n");
    begin();
    pause_ms(1200);
    tell_windows(pid);
    tell(@"plain", YES, NO);
    scene(@"menu", alpha, ^{ press(alpha, middle(text), YES); }, 900, ^{
        CGRect m = opened(alpha);
        printf("   the menu is at %s, inside the window: %d\n", said(m).UTF8String, CGRectContainsRect(a, m));
        admitted(alpha, @"on the menu", middle(m));
        mouse(kCGEventMouseMoved, CGPointMake(m.origin.x + 40, m.origin.y + 40), kCGMouseButtonLeft);
        pause_ms(300);
    }, escape);
    scene(@"menu-corner", alpha, ^{ press(alpha, CGPointMake(CGRectGetMaxX(a) - 30, CGRectGetMaxY(text) - 20), YES); }, 900, ^{
        CGRect m = opened(alpha);
        printf("   the menu is at %s, inside the window: %d\n", said(m).UTF8String, CGRectContainsRect(a, m));
    }, escape);
    CGRect list = ax_frame(ax_find(window, NSAccessibilityPopUpButtonRole, nil, 3)), combo = ax_frame(ax_find(window, NSAccessibilityComboBoxRole, nil, 3));
    scene(@"list", alpha, ^{ press(alpha, middle(list), NO); }, 900, ^{
        printf("   the list is at %s\n", said(opened(alpha)).UTF8String);
    }, escape);
    scene(@"combo", alpha, ^{ press(alpha, CGPointMake(CGRectGetMaxX(combo) - 10, CGRectGetMidY(combo)), NO); }, 900, ^{
        CGRect m = opened(alpha);
        printf("   the list is at %s\n", said(m).UTF8String);
        admitted(alpha, @"on the list", middle(m));
    }, escape);
    scene(@"help", alpha, ^{
        id button = ax_find(window, NSAccessibilityButtonRole, @"Open", 3);
        for (int n = 0; n < 6; n++) mouse(kCGEventMouseMoved, CGPointMake(middle(ax_frame(button)).x + n, middle(ax_frame(button)).y), kCGMouseButtonLeft);
    }, 3500, nil, ^{ mouse(kCGEventMouseMoved, middle(text), kCGMouseButtonLeft); });
    scene(@"popover", alpha, ^{ press_button(alpha, @"Popover"); }, 1200, nil, escape);
    scene(@"sheet", alpha, ^{ press_button(alpha, @"Sheet"); }, 1200, ^{
        id sheet = ax_find(window, NSAccessibilitySheetRole, nil, 1);
        CGRect r = ax_frame(sheet);
        printf("   the sheet is %u at %s\n", ax_number(sheet), said(r).UTF8String);
        admitted(alpha, @"on the sheet", CGPointMake(r.origin.x + 60, CGRectGetMidY(r)));
        admitted(alpha, @"beside the sheet", CGPointMake(a.origin.x + 20, CGRectGetMaxY(a) - 20));
        press(alpha, middle(ax_frame(ax_find(sheet, NSAccessibilityButtonRole, @"Again", 2))), NO);
        pause_ms(1200);
        tell_windows(pid);
        id again = ax_find(sheet, NSAccessibilitySheetRole, nil, 1);
        printf("   the question over it is %u at %s\n", ax_number(again), said(ax_frame(again)).UTF8String);
        admitted(alpha, @"on the question", middle(ax_frame(again)));
        type(alpha, 36, 0);
        pause_ms(900);
    }, escape);
    scene(@"wide", alpha, ^{ press_button(alpha, @"Wide"); }, 1200, ^{
        printf("   the window stands at %s\n", said(standing(alpha.window, pid)).UTF8String);
        printf("   parked again: %d\n", oink_window_park(alpha.window, pid, 1));
        for (int n = 0; n < 3; n++) {
            pause_ms(400);
            printf("   the window stands at %s, the sheet at %s\n", said(standing(alpha.window, pid)).UTF8String,
                   said(ax_frame(ax_find(window, NSAccessibilitySheetRole, nil, 1))).UTF8String);
        }
    }, escape);
    printf("   parked after the wide sheet: %d\n", oink_window_park(alpha.window, pid, 1));
    scene(@"alert", alpha, ^{ press_button(alpha, @"Alert"); }, 1500, ^{ answered(alpha, @"Question", @"Yes"); }, ^{});
    oink_window_focus(alpha.window, pid, true);
    scene(@"panel", alpha, ^{ press_button(alpha, @"Panel"); }, 1200, ^{ admitted(alpha, @"on the panel", middle(opened(alpha))); }, ^{ close_window(ax_window(pid, @"Palette")); });
    scene(@"fresh", alpha, ^{ press_button(alpha, @"Fresh"); }, 1200, ^{
        admitted(alpha, @"beside the new window", CGPointMake(a.origin.x + 20, CGRectGetMaxY(a) - 20));
    }, ^{ close_window(ax_window(pid, @"Fresh")); });
    scene(@"open", alpha, ^{ press_button(alpha, @"Open"); }, 3000, ^{ answered(alpha, @"Files", @"Cancel"); }, ^{});
    // The mark of the system in the title bar, under the pointer and pressed.
    oink_window_focus(alpha.window, pid, true);
    scene(@"mark", alpha, ^{ mouse(kCGEventMouseMoved, CGPointMake(a.origin.x + 20, a.origin.y + 14), kCGMouseButtonLeft); }, 1200, nil, ^{});
    scene(@"mark-pressed", alpha, ^{ press(alpha, CGPointMake(a.origin.x + 20, a.origin.y + 14), NO); }, 1500, nil, escape);
    if (!ax_window(pid, @"Alpha")) { printf("   the window is closed\n"); return; }
    // Pictures of something that moves, alone and with a menu over it.
    press_button(alpha, @"Moves");
    pause_ms(500);
    begin();
    pause_ms(2000);
    printf("   moving alone:\n");
    tell(@"moving", NO, NO);
    press(alpha, middle(text), YES);
    pause_ms(600);
    begin();
    pause_ms(2000);
    printf("   moving with a menu:\n");
    tell(@"moving-menu", NO, NO);
    escape();
    pause_ms(500);
    press_button(alpha, @"Moves");
    pause_ms(500);
    // The screen takes the mode of a monitor with two pixels for each point.
    char *error = NULL;
    uint32_t density = oink_vdisplay_resize(screenHandle, 1280, 800, 2, 60, &error);
    pause_ms(1500);
    V = CGDisplayBounds(unseen);
    printf("== density %u %s %s\n", density, error ?: "", said(V).UTF8String);
    for (Shared *s in all_shared()) {
        oink_window_park(s.window, s.pid, s == alpha);
        pause_ms(300);
        s.frame = standing(s.window, s.pid);
        printf("   %s stands at %s: %d\n", s.name.UTF8String, said(s.frame).UTF8String, oink_video_resize(s->handle, geometry_of(s, density)));
    }
    oink_window_focus(alpha.window, pid, true);
    pause_ms(800);
    text = ax_frame(ax_find(window, NSAccessibilityTextAreaRole, nil, 4));
    scene(@"dense", alpha, ^{}, 800, nil, ^{});
    scene(@"dense-menu", alpha, ^{ press(alpha, middle(text), YES); }, 900, nil, escape);
}

static void input_source(NSString *identifier) {
    dispatch_sync(dispatch_get_main_queue(), ^{
        __attribute__((objc_precise_lifetime)) NSArray *list = CFBridgingRelease(TISCreateInputSourceList((__bridge CFDictionaryRef)@{ (__bridge id)kTISPropertyInputSourceID: identifier }, true));
        TISInputSourceRef source = (__bridge TISInputSourceRef)list.firstObject;
        if (!source) { printf("   no input source %s\n", identifier.UTF8String); return; }
        printf("   input source %s: enabled %d, selected %d\n", identifier.UTF8String, (int)TISEnableInputSource(source), (int)TISSelectInputSource(source));
    });
}

static void pinyin(void) {
    pid_t pid = running(@"trial.stage");
    Shared *alpha = share(pid, @"Alpha", 0);
    if (!alpha) return;
    observe();
    oink_window_focus(alpha.window, pid, true);
    pause_ms(600);
    id window = ax_window(pid, @"Alpha"), text = ax_find(window, NSAccessibilityTextAreaRole, nil, 4);
    CGRect area = ax_frame(text);
    input_source(@"com.apple.inputmethod.SCIM");
    input_source(@"com.apple.inputmethod.SCIM.ITABC");
    pause_ms(500);
    // A program takes a new input method only when it gets the keyboard once more.
    __block NSWindow *other = nil;
    dispatch_sync(dispatch_get_main_queue(), ^{
        other = [[NSWindow alloc] initWithContentRect:NSMakeRect(40, 400, 60, 40) styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
        [NSApp activateIgnoringOtherApps:YES];
        [other makeKeyAndOrderFront:nil];
    });
    pause_ms(700);
    dispatch_sync(dispatch_get_main_queue(), ^{ [other orderOut:nil]; });
    printf("   back to the text: %d\n", oink_window_focus(alpha.window, pid, true));
    pause_ms(500);
    press(alpha, CGPointMake(area.origin.x + 200, area.origin.y + 40), NO);
    pause_ms(800);
    for (int round = 1; round <= 2; round++) {
        scene([NSString stringWithFormat:@"pinyin-%d", round], alpha, ^{
            for (NSNumber *code in @[ @45, @34, @4, @0, @31 ]) { type(alpha, code.unsignedShortValue, 0); pause_ms(120); }
        }, 1500, ^{ admitted(alpha, @"while a list is open", CGPointMake(area.origin.x + 100, area.origin.y + 150)); }, ^{ type(alpha, 49, 0); });
        NSString *now = ax_text(text, kAXValueAttribute);
        printf("   the text begins: %s\n", [now substringToIndex:MIN(now.length, 60)].UTF8String);
        // Close to the lower edge the list has to go up.
        press(alpha, CGPointMake(area.origin.x + 200, CGRectGetMaxY(area) - 60), NO);
        pause_ms(300);
    }
}

static NSString *state_of(Shared *s);

// The setting under which the windows of one application at a time lie on a screen.
static void manager(void) {
    pid_t stage = running(@"trial.stage"), editor = running(@"com.apple.TextEdit");
    Shared *one = share(editor, @"One", 1), *alpha = share(stage, @"Alpha", 0);
    if (!one || !alpha) return;
    observe();
    press_button(alpha, @"Moves");
    for (int round = 0; round < 4; round++) {
        Shared *front = round & 1 ? one : alpha;
        printf("== manager %d: %s to the front: %d\n", round, front.name.UTF8String, oink_window_focus(front.window, front.pid, true));
        begin();
        pause_ms(2500);
        tell_windows(front.pid);
        for (Shared *s in all_shared()) {
            printf("   %s: %s\n", s.name.UTF8String, state_of(s).UTF8String);
            printf("   %s stands at %s, by the screen %s, has to be parked again: %d\n", s.name.UTF8String, said(standing(s.window, s.pid)).UTF8String,
                   [[NSString stringWithUTF8String:oink_window_shown(s.window, s.pid) ?: "nowhere"] UTF8String], oink_window_park(s.window, s.pid, s == one));
        }
        tell([NSString stringWithFormat:@"manager-%d", round], YES, round < 2);
    }
}

static void dock_place(NSString *when) {
    printf("== Dock %s\n", when.UTF8String);
    for (NSDictionary *w in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID))) {
        CGRect r;
        if ([w[(id)kCGWindowOwnerName] isEqual:@"Dock"] && record_rect(w, &r))
            printf("   Dock window layer %d %s '%s'\n", [w[(id)kCGWindowLayer] intValue], said(r).UTF8String, [w[(id)kCGWindowName] UTF8String] ?: "");
    }
    dispatch_sync(dispatch_get_main_queue(), ^{
        for (NSScreen *s in NSScreen.screens)
            printf("   screen %s frame %s free %s\n", s.localizedName.UTF8String, said(s.frame).UTF8String, said(s.visibleFrame).UTF8String);
    });
}

static void dock(void) {
    pause_ms(1500);
    dock_place(@"at the start");
    for (int up = 5; up >= 1; up -= 4) {
        for (int n = 40; n >= up; n--) mouse(kCGEventMouseMoved, CGPointMake(CGRectGetMidX(V), CGRectGetMaxY(V) - n), kCGMouseButtonLeft);
        for (int n = 0; n < 60; n++) mouse(kCGEventMouseMoved, CGPointMake(CGRectGetMidX(V) + n % 3, CGRectGetMaxY(V) - up), kCGMouseButtonLeft);
        dock_place([NSString stringWithFormat:@"with the pointer %d points above the lower edge", up]);
    }
    mouse(kCGEventMouseMoved, middle(CGDisplayBounds(CGMainDisplayID())), kCGMouseButtonLeft);
    for (NSString *side in @[ @"right", @"left", @"bottom" ]) {
        system([NSString stringWithFormat:@"defaults write com.apple.dock orientation %@; killall Dock; sleep 4", side].UTF8String);
        dock_place([@"on the side " stringByAppendingString:side]);
    }
}

// ---- Into the Dock and back, hidden, closed, and full screen

/// On how many Spaces the window is, by the calls that other window managers use. -1 without them.
static long spaces_of(CGWindowID window) {
    static int (*connection)(void);
    static CFArrayRef (*copy)(int, int, CFArrayRef);
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        connection = (int (*)(void))dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
        copy = (CFArrayRef (*)(int, int, CFArrayRef))dlsym(RTLD_DEFAULT, "CGSCopySpacesForWindows");
    });
    if (!connection || !copy) return -1;
    NSArray *spaces = CFBridgingRelease(copy(connection(), 7, (__bridge CFArrayRef)@[ @(window) ]));
    return spaces ? (long)spaces.count : -2;
}

/// The one next to it on the unseen screen, which must not suffer.
static Shared *neighbour;

/// What the system and the application say, as the owner in the product asks them.
static NSString *state_of(Shared *s) {
    NSDictionary *record = window_record(s.window);
    CGRect r = CGRectNull, frame = CGRectNull;
    record_rect(record, &r);
    AXUIElementRef app = NULL, window = NULL;
    BOOL named = copy_ax_window(s.window, s.pid, &app, &window, NULL, NULL), minimized = NO, hidden = NO, full = NO, movable = NO;
    if (named) {
        minimized = ax_bool(window, kAXMinimizedAttribute);
        hidden = ax_bool(app, kAXHiddenAttribute);
        full = ax_bool(window, CFSTR("AXFullScreen"));
        movable = ax_movable_frame(window, &frame);
        CFRelease(window); CFRelease(app);
    }
    return [NSString stringWithFormat:@"spaces %ld, record %d alpha %.1f on screen %d %@, named %d movable %d %@ minimized %d hidden %d full %d, observed %@, absence %d, failed %d",
        spaces_of(s.window), record != nil, record ? [record[(id)kCGWindowAlpha] doubleValue] : -1, [record[(id)kCGWindowIsOnscreen] boolValue], said(r), named, movable, said(frame),
        minimized, hidden, full, said(standing(s.window, s.pid)), oink_window_absence(s.window, s.pid), atomic_load(&capture_of(s)->failed)];
}

/// As `look_at` and `looked` of the owner judge a window: four times a second while it is there, once a second while it is not.
static void judge(Shared *s) {
    if (s.gone || since() < s.next) return;
    BOOL there = !CGRectIsNull(standing(s.window, s.pid));
    double began = since();
    int absence = there ? -1 : oink_window_absence(s.window, s.pid), found = absence;
    if ((absence == OinkWindowClosed || absence == OinkWindowUnclear) && oink_leave_full_screen(V.origin.x, V.origin.y, V.size.width, V.size.height)) absence = OinkWindowUnclear;
    double now = since();
    if (found != absence || now - began > 100) printf("      %.0f ms: %s is missing (%d), and the end of the full screen took %.0f ms\n", now, s.name.UTF8String, found, now - began);
    s.next = now + (there ? 250 : 1000);
    if (there) {
        if (s.missing) printf("      %.0f ms: %s is there again\n", now, s.name.UTF8String);
        s.missing = 0;
        return;
    }
    if (s.missing && absence != OinkWindowUnclear && absence != OinkWindowAway && now - s.missing >= 3000) {
        s.gone = YES;
        printf("      %.0f ms: %s IS JUDGED GONE (%d)\n", now, s.name.UTF8String, absence);
    }
    if (!s.missing || absence == OinkWindowUnclear) s.missing = now;
}

/// Each change, for some time. With `owner` a window in full screen leaves it as in the product, whose owner looks four
/// times a second at a window that is there and once a second at one that is not.
static void follow(Shared *s, int ms, BOOL owner) {
    NSString *last = nil, *lastBeside = nil;
    for (Shared *each in all_shared()) { each.missing = each.next = 0; each.gone = NO; }
    for (double from = since(); since() - from < ms;) {
        NSString *now = state_of(s), *beside = neighbour && neighbour != s ? state_of(neighbour) : nil;
        if (![now isEqual:last]) printf("      %.0f ms: %s\n", since(), now.UTF8String);
        if (beside && ![beside isEqual:lastBeside]) printf("      %.0f ms, %s beside it: %s\n", since(), neighbour.name.UTF8String, beside.UTF8String);
        last = now;
        lastBeside = beside;
        // The other one first: it can be missing before the system says why.
        if (owner) { if (beside) judge(neighbour); judge(s); }
        pause_ms(30);
    }
}

static void into_dock(Shared *s, NSString *name, void (^go)(void), BOOL hides) {
    printf("== dock: %s\n", name.UTF8String);
    begin();
    go();
    if (hides) { pause_ms(250); oink_video_set_window_visible(s->handle, false); }
    follow(s, 2500, NO);
    tell([name stringByAppendingString:@"-away"], NO, NO);
    begin();
    printf("   back again\n");
    oink_window_unminimize(s.window, s.pid);
    if (hides) { pause_ms(250); oink_video_set_window_visible(s->handle, true); }
    follow(s, 2000, NO);
    tell([name stringByAppendingString:@"-back"], NO, NO);
}

static void set_ax(id element, CFStringRef name, BOOL on) {
    printf("   set: %d\n", (int)AXUIElementSetAttributeValue((__bridge AXUIElementRef)element, name, on ? kCFBooleanTrue : kCFBooleanFalse));
}

static void go_home(Shared *s) {
    BOOL restored = oink_window_restore(s.window, s.pid, 120, 140, s.frame.size.width, s.frame.size.height);
    printf("   goes home: %d after %.0f ms\n", restored, since());
}

static void come_again(Shared *s) {
    char *error = NULL, *from = oink_window_move_to_display(s.window, s.pid, V.origin.x, V.origin.y, V.size.width, V.size.height, &error);
    printf("   and comes again from %s %s\n", from ?: "nowhere", error ?: "");
    free(from); free(error);
    pause_ms(500);
}

static void minimize(void) {
    pid_t editor = running(@"com.apple.TextEdit"), stage = running(@"trial.stage");
    for (SCRunningApplication *a in get_content(NULL).applications)
        if (![NSRunningApplication runningApplicationWithProcessIdentifier:a.processID] || [a.bundleIdentifier containsString:@"dock"] || [a.applicationName containsString:@"Window"])
            printf("   ScreenCaptureKit knows %d '%s' '%s'\n", a.processID, a.applicationName.UTF8String ?: "", a.bundleIdentifier.UTF8String ?: "(nil)");
    Shared *one = share(editor, @"One", 0), *alpha = share(stage, @"Alpha", 1);
    if (!one || !alpha) return;
    observe();
    id window = ax_window(editor, @"One");
    subject = one;
    for (int round = 1; round <= 2; round++) {
        oink_window_focus(one.window, editor, true);
        pause_ms(700);
        into_dock(one, [NSString stringWithFormat:@"key-%d", round], ^{ type(one, 46, kCGEventFlagMaskCommand); }, round == 2);
    }
    oink_window_focus(one.window, editor, true);
    pause_ms(700);
    into_dock(one, @"with-a-menu", ^{
        press(one, middle(one.frame), YES);
        pause_ms(700);
        mark = CFAbsoluteTimeGetCurrent();
        set_ax(window, kAXMinimizedAttribute, YES);
        pause_ms(300);
        type(one, 53, 0);
    }, NO);
    oink_window_focus(one.window, editor, true);
    pause_ms(700);
    into_dock(one, @"hidden-by-key", ^{ type(one, 4, kCGEventFlagMaskCommand); }, YES);

    subject = alpha;
    printf("== home while it is minimized\n");
    set_ax(ax_window(stage, @"Alpha"), kAXMinimizedAttribute, YES);
    pause_ms(1200);
    begin();
    go_home(alpha);
    printf("   then %s\n", state_of(alpha).UTF8String);
    oink_window_unminimize(alpha.window, stage);
    follow(alpha, 1500, NO);
    come_again(alpha);
    printf("   then %s\n", state_of(alpha).UTF8String);

    printf("== a window that its application keeps after it was closed\n");
    press_button(alpha, @"Fresh");
    pause_ms(900);
    Shared *fresh = take_along(alpha, @"Fresh 1");
    if (fresh) {
        subject = fresh;
        pause_ms(800);
        begin();
        close_window(ax_window(stage, @"Fresh 1"));
        follow(fresh, 1500, NO);
        tell(@"kept", NO, NO);
    }
    subject = one;
    printf("== a window that is closed\n");
    oink_window_focus(one.window, editor, true);
    pause_ms(600);
    begin();
    type(one, 13, kCGEventFlagMaskCommand);
    follow(one, 1500, NO);
    tell(@"closed", NO, NO);
    subject = nil;
}

static void full(void) {
    pid_t stage = running(@"trial.stage"), editor = running(@"com.apple.TextEdit");
    Shared *alpha = share(stage, @"Alpha", 0), *one = share(editor, @"One", 1);
    if (!alpha || !one) return;
    observe();
    subject = alpha;
    oink_window_focus(alpha.window, stage, true);
    pause_ms(700);
    press_button(alpha, @"Moves");
    for (int round = 1; round <= 4; round++) {
        BOOL key = round == 2, home = round >= 3;
        Shared *s = key ? one : alpha;
        subject = s;
        neighbour = key ? alpha : one;
        printf("== full screen %d of %s\n", round, s.name.UTF8String);
        oink_window_focus(s.window, s.pid, true);
        pause_ms(600);
        begin();
        if (key) type(s, 3, kCGEventFlagMaskCommand | kCGEventFlagMaskControl);
        else set_ax(ax_window(s.pid, s.name), CFSTR("AXFullScreen"), YES);
        if (!home) {
            follow(s, 8000, YES);
            tell([NSString stringWithFormat:@"full-%d", round], round == 1, NO);
            continue;
        }
        // The viewer closes its window in the middle of it, or later.
        pause_ms(round == 3 ? 300 : 1800);
        go_home(s);
        follow(s, 1500, NO);
        come_again(s);
        printf("   then %s\n", state_of(s).UTF8String);
        printf("   beside it %s\n", state_of(neighbour).UTF8String);
    }
    subject = neighbour = nil;
}

/// A program that keeps a closed window: it takes it from the screen, or only makes it transparent.
static void away(void) {
    pid_t stage = running(@"trial.stage");
    Shared *alpha = share(stage, @"Alpha", 1);
    if (!alpha) return;
    observe();
    press_button(alpha, @"Fresh");
    pause_ms(900);
    Shared *fresh = take_along(alpha, @"Fresh 1");
    if (!fresh) return;
    subject = fresh;
    pause_ms(700);
    printf("== before: %s\n", state_of(fresh).UTF8String);
    for (NSString *way in @[ @"Vanish", @"Fade" ]) {
        printf("== away: %s\n", way.UTF8String);
        begin();
        press_button(alpha, way);
        follow(fresh, 5500, YES);
        char *listed = oink_windows_on(V.origin.x, V.origin.y, V.size.width, V.size.height);
        printf("   windows on the screen: %s\n", listed ?: "");
        free(listed);
        tell(way, NO, NO);
        printf("   goes home: %d, then %s\n", oink_window_restore(fresh.window, stage, 120, 140, fresh.frame.size.width, fresh.frame.size.height), state_of(fresh).UTF8String);
        press_button(alpha, @"Show");
        follow(fresh, 1500, NO);
        come_again(fresh);
        printf("   then %s\n", state_of(fresh).UTF8String);
    }
    // The monitor of its home is gone: by the system alone, and by the product.
    AXUIElementRef app = NULL, window = NULL;
    CGRect nowhere = CGRectMake(9000, 9000, 420, 300);
    if (copy_ax_window(fresh.window, stage, &app, &window, NULL, NULL)) {
        printf("== nowhere: %d\n", ax_set_frame(window, nowhere));
        follow(fresh, 1500, NO);
        CFRelease(window); CFRelease(app);
    }
    come_again(fresh);
    printf("== home nowhere: %d\n", oink_window_restore(fresh.window, stage, nowhere.origin.x, nowhere.origin.y, nowhere.size.width, nowhere.size.height));
    follow(fresh, 1500, NO);
    subject = nil;
}

/// A program without a bundle, and so without an identifier.
static void bare(void) {
    pid_t pid = 0;
    for (int n = 0; n < 100 && !pid; n++) {
        for (NSRunningApplication *a in NSWorkspace.sharedWorkspace.runningApplications)
            if ([a.executableURL.lastPathComponent isEqual:@"bare-stage"]) { pid = a.processIdentifier; printf("   the bare program: '%s'\n", a.bundleIdentifier.UTF8String ?: "(nil)"); }
        pause_ms(100);
    }
    Shared *alpha = share(pid, @"Alpha", 0);
    if (!alpha) return;
    observe();
    printf("   ScreenCaptureKit calls it '%s'\n", capture_of(alpha).window.owningApplication.bundleIdentifier.UTF8String ?: "(nil)");
    oink_window_focus(alpha.window, pid, true);
    pause_ms(700);
    id list = ax_find(ax_window(pid, @"Alpha"), NSAccessibilityPopUpButtonRole, nil, 3);
    scene(@"bare-list", alpha, ^{ press(alpha, middle(ax_frame(list)), NO); }, 1200, nil, ^{ type(alpha, 53, 0); });
}

// ---- What the system does to the other windows when the unseen screen comes and goes

static NSString *own;

/// The unseen screen, where the product puts it.
static BOOL screen_comes(uint32_t serial) {
    for (int n = 0; n < 6 && !screenHandle; n++) {
        char *error = NULL;
        screenHandle = oink_vdisplay_create(serial, 1600, 1000, &unseen, &error);
        if (!screenHandle) { printf("   no screen: %s\n", error ?: ""); free(error); pause_ms(1500); }
    }
    if (!screenHandle) return NO;
    CGRect main = CGDisplayBounds(CGMainDisplayID());
    NSTask *mover = [NSTask new];
    mover.executableURL = [NSURL fileURLWithPath:own];
    mover.arguments = @[ @"move", @(unseen).stringValue, @((int)CGRectGetMaxX(main)).stringValue, @((int)CGRectGetMaxY(main)).stringValue ];
    [mover launchAndReturnError:NULL];
    [mover waitUntilExit];
    V = CGDisplayBounds(unseen);
    return YES;
}

static NSArray<NSDictionary *> *standing_windows(void) {
    NSMutableArray *all = [NSMutableArray array];
    for (NSDictionary *w in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID))) {
        NSString *title = w[(id)kCGWindowName];
        if ([w[(id)kCGWindowLayer] intValue] || !title.length || [title isEqual:@"Window"]) continue;
        if ([@[ @"Stage", @"TextEdit" ] containsObject:w[(id)kCGWindowOwnerName]]) [all addObject:w];
    }
    return all;
}

static CGRect bounds_of(NSDictionary *w) {
    CGRect r = CGRectNull;
    CGRectMakeWithDictionaryRepresentation((CFDictionaryRef)w[(id)kCGWindowBounds], &r);
    return r;
}

static NSDictionary<NSString *, NSString *> *places(void) {
    NSMutableDictionary *all = [NSMutableDictionary dictionary];
    for (NSDictionary *w in standing_windows()) {
        CGRect seen = bounds_of(w), really = CGRectNull;
        AXUIElementRef app = NULL, window = NULL;
        if (copy_ax_window([w[(id)kCGWindowNumber] unsignedIntValue], [w[(id)kCGWindowOwnerPID] intValue], &app, &window, &really, NULL)) { CFRelease(window); CFRelease(app); }
        all[w[(id)kCGWindowName]] = CGRectEqualToRect(seen, really) ? said(seen) : [NSString stringWithFormat:@"%@ really %@", said(seen), said(really)];
    }
    return all;
}

static NSDictionary *tell_places(NSString *when) {
    NSDictionary *now = places();
    printf("-- %s, main %s\n", when.UTF8String, said(CGDisplayBounds(CGMainDisplayID())).UTF8String);
    for (NSString *title in [now.allKeys sortedArrayUsingSelector:@selector(compare:)]) printf("   %s %s\n", title.UTF8String, [now[title] UTF8String]);
    return now;
}

/// Runs a change of the screens, and says which windows stand somewhere else while it goes on and after it.
static void changes(NSString *what, void (^change)(void)) {
    NSDictionary *before = tell_places([@"before: " stringByAppendingString:what]);
    __block BOOL done = NO;
    mark = CFAbsoluteTimeGetCurrent();
    [NSThread detachNewThreadWithBlock:^{ change(); printf("      %.0f ms: the change is over\n", since()); done = YES; }];
    NSDictionary *last = before;
    double over = 0;
    while (!over || since() < over + 2500) {
        NSDictionary *now = places();
        for (NSString *title in [before.allKeys sortedArrayUsingSelector:@selector(compare:)])
            if (![(now[title] ?: @"[none]") isEqual:(last[title] ?: @"[none]")])
                printf("      %.0f ms: %s %s -> %s\n", since(), title.UTF8String, [last[title] UTF8String] ?: "[none]", [now[title] UTF8String] ?: "[none]");
        last = now;
        if (done && !over) over = since();
        pause_ms(30);
    }
    int moved = 0;
    for (NSString *title in before) moved += ![before[title] isEqual:last[title]];
    printf("== %s: %d of %d windows stand somewhere else, main %s\n", what.UTF8String, moved, (int)before.count, said(CGDisplayBounds(CGMainDisplayID())).UTF8String);
}

static void main_mode(void) {
    CGDirectDisplayID main = CGMainDisplayID();
    if (CGDisplayBounds(main).size.width == 1920) return;
    for (id mode in CFBridgingRelease(CGDisplayCopyAllDisplayModes(main, NULL))) {
        CGDisplayModeRef m = (__bridge CGDisplayModeRef)mode;
        if (CGDisplayModeGetWidth(m) != 1920 || CGDisplayModeGetHeight(m) != 1080) continue;
        CGDisplayConfigRef configuration = NULL;
        CGBeginDisplayConfiguration(&configuration);
        CGConfigureDisplayWithDisplayMode(configuration, main, m, NULL);
        printf("   the main screen gets its size again: %d\n", CGCompleteDisplayConfiguration(configuration, kCGConfigureForSession));
        pause_ms(1500);
        return;
    }
}

/// The hand drags a window by its title bar.
static void by_hand(pid_t pid, NSString *title, CGFloat dx, CGFloat dy) {
    id window = ax_window(pid, title);
    oink_window_focus(ax_number(window), pid, true);
    pause_ms(500);
    CGRect f = ax_frame(window);
    CGPoint at = CGPointMake(CGRectGetMidX(f), f.origin.y + 12);
    mouse(kCGEventMouseMoved, at, 0);
    mouse(kCGEventLeftMouseDown, at, 0);
    for (int n = 1; n <= 60; n++) mouse(kCGEventLeftMouseDragged, CGPointMake(at.x + dx * n / 60, at.y + dy * n / 60), 0);
    mouse(kCGEventLeftMouseUp, CGPointMake(at.x + dx, at.y + dy), 0);
    pause_ms(400);
    printf("   by hand: %s %s -> %s\n", title.UTF8String, said(f).UTF8String, said(ax_frame(window)).UTF8String);
}

/// Another program places a window, as those do that arrange the windows of all others.
static void by_program(pid_t pid, NSString *title, CGRect to) {
    id window = ax_window(pid, title);
    CGRect f = ax_frame(window);
    BOOL placed = ax_set_frame((__bridge AXUIElementRef)window, to);
    pause_ms(300);
    printf("   by a program: %s %s -> %s %d\n", title.UTF8String, said(f).UTF8String, said(ax_frame(window)).UTF8String, placed);
}

static void there_and_back(pid_t pid, NSString *title) {
    id window = ax_window(pid, title);
    CGRect f = ax_frame(window);
    char *error = NULL, *from = oink_window_move_to_display(ax_number(window), pid, V.origin.x, V.origin.y, V.size.width, V.size.height, &error);
    pause_ms(800);
    CGRect there = ax_frame(window);
    BOOL home = oink_window_restore(ax_number(window), pid, f.origin.x, f.origin.y, f.size.width, f.size.height);
    pause_ms(500);
    printf("   shared: %s %s -> %s -> %s %d %s %s\n", title.UTF8String, said(f).UTF8String, said(there).UTF8String, said(ax_frame(window)).UTF8String, home, from ?: "", error ?: "");
    free(from); free(error);
}

/// Where the windows stood is noted before the change, and they are put back after it.
static NSArray<NSDictionary *> *noted;
static void put_back(void) {
    for (NSDictionary *w in standing_windows()) {
        for (NSDictionary *old in noted) {
            if (![old[(id)kCGWindowNumber] isEqual:w[(id)kCGWindowNumber]] || CGRectEqualToRect(bounds_of(old), bounds_of(w))) continue;
            CGRect r = bounds_of(old);
            printf("      %.0f ms: %s is put back: %d\n", since(), [w[(id)kCGWindowName] UTF8String],
                   oink_window_restore([w[(id)kCGWindowNumber] unsignedIntValue], [w[(id)kCGWindowOwnerPID] intValue], r.origin.x, r.origin.y, r.size.width, r.size.height));
        }
    }
}

/// The same by the list that the product offers the person.
static NSArray<NSDictionary *> *offered(void) {
    char *error = NULL, *all = oink_video_windows(&error);
    NSArray *list = all ? [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:all length:strlen(all)] options:0 error:NULL] : nil;
    free(all); free(error);
    return list;
}

static NSArray<NSDictionary *> *steady_before;
static void note(void) {
    double at = since();
    steady_before = offered();
    printf("      noted %d windows in %.1f ms\n", (int)steady_before.count, since() - at);
}

static CGRect frame_of(NSDictionary *w) {
    NSDictionary *r = w[@"rect"];
    return CGRectMake([r[@"x"] doubleValue], [r[@"y"] doubleValue], [r[@"width"] doubleValue], [r[@"height"] doubleValue]);
}

static void put_all_back(void) {
    double at = since();
    NSArray *now = offered();
    printf("      %.0f ms: looked again at %d windows in %.1f ms\n", since(), (int)now.count, since() - at);
    for (NSDictionary *w in now) {
        for (NSDictionary *old in steady_before) {
            CGRect r = frame_of(old);
            if (![old[@"id"] isEqual:w[@"id"]] || CGRectEqualToRect(r, frame_of(w))) continue;
            printf("      %.0f ms: %s stood at %s and stands at %s, put back: %d\n", since(), [w[@"title"] UTF8String], said(r).UTF8String, said(frame_of(w)).UTF8String,
                   oink_window_restore([w[@"id"] unsignedIntValue], [w[@"pid"] intValue], r.origin.x, r.origin.y, r.size.width, r.size.height));
        }
    }
}

static void on_it(void) {
    char *all = oink_windows_on(V.origin.x, V.origin.y, V.size.width, V.size.height);
    printf("   on the unseen screen: %s\n", all ?: "");
    free(all);
}

static void ends(void) {
    uint32_t moved = 0, left = 0;
    int32_t outcome = oink_vdisplay_return_windows(screenHandle, &moved, &left);
    printf("      %.0f ms: returned %u, left %u, outcome %d\n", since(), moved, left, outcome);
    oink_vdisplay_destroy(screenHandle);
    screenHandle = NULL;
}

static void beside_main(void) {
    NSTask *mover = [NSTask new];
    mover.executableURL = [NSURL fileURLWithPath:own];
    mover.arguments = @[ @"move", @(unseen).stringValue, @"1920", @"0" ];
    [mover launchAndReturnError:NULL];
    [mover waitUntilExit];
    pause_ms(1200);
    V = CGDisplayBounds(unseen);
    printf("   the extended display stands at %s\n", said(V).UTF8String);
}

/// The person has used the extended display before, with windows on it, and drags a single window later.
static void before_it(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    void (^size)(void) = ^{ if (CGDisplayBounds(CGMainDisplayID()).size.width != 1920) changes(@"the main screen has its size again", ^{ main_mode(); }); };
    beside_main();
    by_hand(stage, @"Beta", 1250, 60);
    by_hand(text, @"One", 2000, 200);
    changes(@"the extended display ends", ^{ ends(); });
    size();
    changes(@"the unseen screen comes with the same number", ^{ screen_comes(7); });
    on_it();
    changes(@"it ends", ^{ ends(); });
    size();
    changes(@"the unseen screen comes with a number of its own", ^{ screen_comes(9); });
    on_it();
    changes(@"it ends, too", ^{ ends(); });
    size();
    changes(@"it comes, and the windows are put back", ^{
        note();
        double at = since();
        screen_comes(7);
        printf("      the screen took %.0f ms\n", since() - at);
        put_all_back();
    });
    on_it();
    changes(@"it ends, and the windows are put back", ^{ note(); ends(); pause_ms(300); put_all_back(); });
    size();
}

/// The person has Stage Manager on: one application in front, the others at the side.
static void staged(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    changes(@"the first screen goes", ^{ ends(); });
    main_mode();
    oink_window_focus(ax_number(ax_window(stage, @"Beta")), stage, true);
    pause_ms(1500);
    by_program(stage, @"Beta", CGRectMake(1200, 480, 430, 330));
    oink_window_focus(ax_number(ax_window(text, @"One")), text, true);
    pause_ms(1500);
    by_hand(text, @"One", 260, 120);
    by_program(text, @"One", CGRectMake(500, 300, 700, 500));
    screen(@"staged-before");
    changes(@"the unseen screen comes under Stage Manager", ^{ screen_comes(7); });
    screen(@"staged-there");
    changes(@"it ends under Stage Manager", ^{ ends(); });
    main_mode();
    changes(@"it comes under Stage Manager, and the windows are put back", ^{ note(); screen_comes(7); put_all_back(); });
    screen(@"staged-put-back");
    changes(@"it ends under Stage Manager, and the windows are put back", ^{ note(); ends(); pause_ms(300); put_all_back(); });
    screen(@"staged-after");
}

static void memory(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    void (^comes)(uint32_t) = ^(uint32_t serial) { changes([NSString stringWithFormat:@"the screen %u comes", serial], ^{ screen_comes(serial); }); };
    void (^goes)(void) = ^{
        changes(@"the screen goes", ^{ oink_vdisplay_destroy(screenHandle); screenHandle = NULL; });
        if (CGDisplayBounds(CGMainDisplayID()).size.width != 1920) changes(@"the main screen has its size again", ^{ main_mode(); });
    };
    goes();
    id alpha = ax_window(stage, @"Alpha");
    oink_window_focus(ax_number(alpha), stage, true);
    pause_ms(500);
    for (int n = 1; n <= 4; n++) {
        CGPoint at = middle(ax_frame(ax_find(alpha, NSAccessibilityButtonRole, @"Fresh", 3)));
        mouse(kCGEventMouseMoved, at, 0); mouse(kCGEventLeftMouseDown, at, 0); mouse(kCGEventLeftMouseUp, at, 0);
        pause_ms(700);
        NSString *title = [NSString stringWithFormat:@"Fresh %d", n];
        by_hand(stage, title, 520 + 40 * n, 60 * n - 140);
        oink_window_focus(ax_number(alpha), stage, true);
        pause_ms(400);
    }
    printf("== the first time\n");
    comes(7);
    there_and_back(stage, @"Alpha");
    there_and_back(text, @"One");
    there_and_back(stage, @"Fresh 4");
    goes();
    printf("== moved meanwhile\n");
    by_hand(stage, @"Beta", 240, 90);
    by_hand(text, @"One", -90, 210);
    by_hand(stage, @"Fresh 4", -220, 150);
    by_program(stage, @"Fresh 1", CGRectMake(1250, 520, 380, 300));
    comes(7);
    goes();
    printf("== a screen that the system has never seen\n");
    by_hand(stage, @"Beta", -160, -50);
    by_program(stage, @"Fresh 1", CGRectMake(1330, 90, 330, 260));
    by_program(stage, @"Fresh 2", CGRectMake(960, 640, 500, 320));
    comes(8);
    goes();
    printf("== put back\n");
    by_hand(stage, @"Beta", 130, 70);
    by_program(stage, @"Fresh 1", CGRectMake(1250, 520, 380, 300));
    by_program(stage, @"Fresh 2", CGRectMake(900, 600, 420, 300));
    noted = standing_windows();
    changes(@"the screen 7 comes, and the windows are put back", ^{ screen_comes(7); put_back(); });
    noted = standing_windows();
    changes(@"the screen goes, and the windows are put back", ^{ oink_vdisplay_destroy(screenHandle); screenHandle = NULL; pause_ms(700); main_mode(); put_back(); });
    printf("== once more, untouched\n");
    comes(7);
    goes();
}

/// The person uses a shared window over there, also by its title bar, and closes it there.
static void used_there(pid_t pid, NSString *title) {
    id window = ax_window(pid, title);
    CGWindowID number = ax_number(window);
    CGRect f = ax_frame(window);
    char *error = NULL, *from = oink_window_move_to_display(number, pid, V.origin.x, V.origin.y, V.size.width, V.size.height, &error);
    oink_window_park(number, pid, 0);
    pause_ms(700);
    by_hand(pid, title, -260, -180);
    BOOL parked = oink_window_park(number, pid, 0);
    pause_ms(400);
    CGRect there = ax_frame(window);
    BOOL home = oink_window_restore(number, pid, f.origin.x, f.origin.y, f.size.width, f.size.height);
    pause_ms(500);
    printf("   used there: %s %s -> %s (parked again %d) -> %s %d %s\n", title.UTF8String, said(f).UTF8String, said(there).UTF8String, parked, said(ax_frame(window)).UTF8String, home, error ?: "");
    free(from); free(error);
}

/// Windows that the hand has moved on the unseen screen, or on the extended display, when the next one comes.
static void used(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    void (^size)(void) = ^{ if (CGDisplayBounds(CGMainDisplayID()).size.width != 1920) changes(@"the main screen has its size again", ^{ main_mode(); }); };
    changes(@"the first screen goes", ^{ ends(); });
    size();
    by_hand(stage, @"Beta", 240, 90);
    by_hand(text, @"One", -60, 60);
    for (int round = 1; round <= 4; round++) {
        changes([NSString stringWithFormat:@"the unseen screen comes, %d", round], ^{ screen_comes(7); });
        on_it();
        if (round < 4) { used_there(stage, @"Beta"); used_there(text, @"One"); }
        if (round == 2) used_there(stage, @"Alpha");
        changes(@"it ends", ^{ ends(); });
        size();
    }
    printf("== the extended display in between\n");
    screen_comes(7);
    beside_main();
    by_hand(stage, @"Beta", 1250, 60);
    by_hand(text, @"One", 1900, 100);
    changes(@"the extended display ends", ^{ ends(); });
    size();
    changes(@"the unseen screen comes after it", ^{ screen_comes(7); });
    on_it();
    changes(@"it ends", ^{ ends(); });
}

/// The hand takes a window by the left part of its title bar and pushes it over the lower right corner of the main
/// screen, where the unseen screen hangs. By its middle it lies on that then.
static void corner(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    CGRect main = CGDisplayBounds(CGMainDisplayID());
    NSArray *tries = @[ @[ @"Beta", @150, @100 ], @[ @"Alpha", @400, @330 ], @[ @"Beta", @300, @250 ], @[ @"One", @200, @60 ] ];
    for (NSUInteger n = 0; n < tries.count; n++) {
        NSString *title = tries[n][0];
        pid_t pid = [title isEqual:@"One"] ? text : stage;
        id window = ax_window(pid, title);
        CGWindowID number = ax_number(window);
        oink_window_focus(number, pid, true);
        pause_ms(900);
        CGRect f = ax_frame(window);
        CGPoint from = CGPointMake(f.origin.x + 90, f.origin.y + 12);
        CGPoint to = CGPointMake(CGRectGetMaxX(main) - [tries[n][1] doubleValue] + 90, CGRectGetMaxY(main) - [tries[n][2] doubleValue] + 12);
        mouse(kCGEventMouseMoved, from, 0);
        mouse(kCGEventLeftMouseDown, from, 0);
        for (int step = 1; step <= 60; step++) mouse(kCGEventLeftMouseDragged, CGPointMake(from.x + (to.x - from.x) * step / 60, from.y + (to.y - from.y) * step / 60), 0);
        mouse(kCGEventLeftMouseUp, to, 0);
        pause_ms(1200);
        CGRect now = ax_frame(window);
        CGRect seen = CGRectIntersection(now, main), hidden = CGRectIntersection(now, V);
        printf("== corner %d: %s %s -> %s, on the main screen %s, on the unseen one %s, by its middle on the unseen one %d\n", (int)n, title.UTF8String, said(f).UTF8String, said(now).UTF8String,
               said(seen).UTF8String, said(hidden).UTF8String, CGRectContainsPoint(V, middle(now)));
        on_it();
        screen([NSString stringWithFormat:@"staged-corner-%d", (int)n]);
        screen([NSString stringWithFormat:@"corner-%d", (int)n]);
        oink_window_restore(number, pid, f.origin.x, f.origin.y, f.size.width, f.size.height);
        pause_ms(600);
    }
}

/// Where the system has a window, and where its program says it is.
static NSString *both_places(pid_t pid, NSString *title) {
    id window = ax_window(pid, title);
    CGRect record = CGRectNull;
    record_rect(window_record(ax_number(window)), &record);
    return [NSString stringWithFormat:@"%.0f ms: system %@, program %@", since(), said(record), said(ax_frame(window))];
}

/// A window goes over as in the product and comes home. The screen goes after it, at once or a little later.
static void over_and_home(pid_t pid, NSString *title, int wait) {
    id window = ax_window(pid, title);
    CGWindowID number = ax_number(window);
    CGRect f = ax_frame(window);
    char *error = NULL, *from = oink_window_move_to_display(number, pid, V.origin.x, V.origin.y, V.size.width, V.size.height, &error);
    oink_window_park(number, pid, 0);
    pause_ms(900);
    NSString *there = both_places(pid, title);
    mark = CFAbsoluteTimeGetCurrent();
    BOOL home = oink_window_restore(number, pid, f.origin.x, f.origin.y, f.size.width, f.size.height);
    NSString *first = both_places(pid, title);
    if (wait) pause_ms(wait);
    NSString *last = both_places(pid, title);
    ends();
    NSString *gone = both_places(pid, title);
    printf("   %s went to %s\n   home %d at %s\n   the screen went (waited %d) at %s\n   then %s %s\n", title.UTF8String, there.UTF8String, home, first.UTF8String, wait,
           last.UTF8String, gone.UTF8String, error ?: "");
    free(from); free(error);
}

/// Brings a window that the system has put on the unseen screen away from it, and leaves the system time for it.
static void calm(pid_t pid, NSString *title) {
    id window = ax_window(pid, title);
    if (!CGRectContainsPoint(V, middle(ax_frame(window)))) return;
    printf("!! %s stands on the unseen screen, at %s\n", title.UTF8String, said(ax_frame(window)).UTF8String);
    oink_window_restore(ax_number(window), pid, 260, 210, 640, 460);
    pause_ms(900);
}

static void again_and_again(NSArray<NSNumber *> *waits, void (^before)(pid_t text, int round)) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    ends();
    pause_ms(2000);
    main_mode();
    for (int round = 0; round <= (int)waits.count; round++) {
        changes([NSString stringWithFormat:@"the unseen screen comes, %d", round], ^{ screen_comes(7); });
        on_it();
        calm(text, @"One");
        calm(stage, @"Beta");
        if (round == (int)waits.count) break;
        before(text, round);
        over_and_home(text, @"One", waits[round].intValue);
        pause_ms(1800);
        main_mode();
        // As the person's window manager, or the trial, does.
        if (round % 2) by_program(text, @"One", CGRectMake(260, 210, 640, 460));
    }
    changes(@"it ends", ^{ ends(); });
}

/// Does a screen that goes at once after the last window take that along in the system's memory?
static void race(void) {
    again_and_again(@[ @0, @0, @0, @40, @120, @400, @0 ], ^(pid_t text, int round) { by_hand(text, @"One", round % 2 ? -60 : 60, 40); });
}

/// The same with a window that the hand has let the system tile, in the lower right quarter of the screen.
static void tiled(void) {
    again_and_again(@[ @500, @500, @0, @0 ], ^(pid_t text, int round) {
        id window = ax_window(text, @"One");
        oink_window_focus(ax_number(window), text, true);
        pause_ms(700);
        CGRect f = ax_frame(window), main = CGDisplayBounds(CGMainDisplayID());
        CGPoint from = CGPointMake(f.origin.x + 90, f.origin.y + 12), to = CGPointMake(CGRectGetMaxX(main) - 1, CGRectGetMaxY(main) - 1);
        mouse(kCGEventMouseMoved, from, 0);
        mouse(kCGEventLeftMouseDown, from, 0);
        for (int n = 1; n <= 70; n++) mouse(kCGEventLeftMouseDragged, CGPointMake(from.x + (to.x - from.x) * n / 70, from.y + (to.y - from.y) * n / 70), 0);
        pause_ms(700);
        mouse(kCGEventLeftMouseUp, to, 0);
        pause_ms(1500);
        printf("   tiled by hand: One %s -> %s\n", said(f).UTF8String, said(ax_frame(window)).UTF8String);
    });
}

/// The hand lets a window go where the system tiles it, at an edge or in a corner.
static void tile_by_hand(pid_t pid, NSString *title, CGPoint to) {
    id window = ax_window(pid, title);
    oink_window_focus(ax_number(window), pid, true);
    pause_ms(700);
    CGRect f = ax_frame(window);
    CGPoint from = CGPointMake(CGRectGetMidX(f), f.origin.y + 12);
    mouse(kCGEventMouseMoved, from, 0);
    mouse(kCGEventLeftMouseDown, from, 0);
    for (int n = 1; n <= 50; n++) mouse(kCGEventLeftMouseDragged, CGPointMake(from.x + (to.x - from.x) * n / 50, from.y + (to.y - from.y) * n / 50), 0);
    pause_ms(700);
    mouse(kCGEventLeftMouseUp, to, 0);
    pause_ms(1300);
    printf("   tiled by hand: %s %s -> %s\n", title.UTF8String, said(f).UTF8String, said(ax_frame(window)).UTF8String);
}

/// The same out of the menu "Window", as its keys and the green button do it.
static void tile_by_menu(pid_t pid, NSString *title, NSString *name) {
    id window = ax_window(pid, title);
    oink_window_focus(ax_number(window), pid, true);
    pause_ms(700);
    CGRect f = ax_frame(window);
    id menu = ax_find(ax(ax_application(pid), kAXMenuBarAttribute), @"AXMenuItem", @"Move & Resize", 4);
    id entry = menu ? ax_find(menu, @"AXMenuItem", name, 3) : nil;
    int pressed = entry ? AXUIElementPerformAction((__bridge AXUIElementRef)entry, kAXPressAction) : 1;
    pause_ms(1300);
    printf("   tiled by the menu: %s %s -> %s, %s\n", title.UTF8String, said(f).UTF8String, said(ax_frame(window)).UTF8String,
           pressed ? (menu ? "no such entry" : "no such menu") : "pressed");
}

/// The person has tiled their windows in the ways of the system. What becomes of them when the unseen screen comes and goes?
static void tiles(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    ends();
    pause_ms(2000);
    main_mode();
    CGRect main = CGDisplayBounds(CGMainDisplayID());
    by_hand(stage, @"Alpha", 90, 60);
    by_program(text, @"Five", CGRectMake(700, 300, 640, 460));
    tile_by_hand(text, @"One", CGPointMake(0, 540));
    tile_by_hand(text, @"Two", CGPointMake(CGRectGetMaxX(main) - 1, 540));
    tile_by_menu(text, @"Three", @"Top Left");
    tile_by_menu(text, @"Four", @"Right");
    screen(@"staged-tiles");
    for (int round = 1; round <= 2; round++) {
        changes([NSString stringWithFormat:@"the unseen screen comes over tiles, %d", round], ^{ screen_comes(7); });
        on_it();
        screen([NSString stringWithFormat:@"staged-tiles-there-%d", round]);
        changes([NSString stringWithFormat:@"it goes, %d", round], ^{ ends(); });
        main_mode();
    }
    // One of each kind goes over and home.
    for (NSString *title in @[ @"One", @"Four" ]) {
        changes(@"the unseen screen comes", ^{ screen_comes(7); });
        over_and_home(text, title, 100);
        pause_ms(1500);
        tell_places([title stringByAppendingString:@" was shared"]);
        main_mode();
    }
    tile_by_hand(text, @"One", CGPointMake(0, 540));
    tile_by_menu(text, @"Four", @"Right");
    changes(@"it comes over tiles, and the windows are put back", ^{ note(); screen_comes(7); put_all_back(); });
    on_it();
    changes(@"it goes, and the windows are put back", ^{ note(); ends(); pause_ms(300); put_all_back(); });
    screen(@"staged-tiles-end");
}

/// As the product looks: three times, a quarter of a second apart.
static void looks(void) {
    for (int n = 0; n < 3; n++) { pause_ms(250); put_all_back(); }
}

/// The viewer moves to another monitor, and the unseen screen takes the mode of that. Do windows jump then, too?
/// And does a window that was put back still count as tiled when the hand takes hold of it?
static void refit(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    ends();
    pause_ms(2000);
    main_mode();
    CGRect main = CGDisplayBounds(CGMainDisplayID());
    by_hand(stage, @"Alpha", 90, 60);
    tile_by_hand(text, @"One", CGPointMake(0, 540));
    tile_by_hand(text, @"Two", CGPointMake(CGRectGetMaxX(main) - 1, 540));
    tile_by_menu(text, @"Three", @"Top Left");
    tile_by_menu(text, @"Four", @"Right");
    by_program(text, @"Five", CGRectMake(700, 300, 640, 460));
    changes(@"the unseen screen comes, and the windows are put back", ^{ note(); screen_comes(7); looks(); });
    void (^mode)(uint32_t, uint32_t, uint32_t) = ^(uint32_t width, uint32_t height, uint32_t density) {
        char *error = NULL;
        uint32_t taken = oink_vdisplay_resize(screenHandle, width, height, density, 60, &error);
        V = CGDisplayBounds(unseen);
        printf("      %.0f ms: mode %ux%u@%u -> %u, the screen at %s %s\n", since(), width, height, density, taken, said(V).UTF8String, error ?: "");
        free(error);
    };
    changes(@"it takes another mode", ^{ mode(1280, 800, 2); });
    changes(@"it takes the first one again", ^{ mode(1600, 1000, 1); });
    changes(@"it takes a third one, and the windows are put back", ^{ note(); mode(1920, 1080, 1); looks(); });
    screen(@"staged-refit");
    changes(@"it goes, and the windows are put back", ^{ note(); ends(); looks(); });
    printf("== the hand takes hold of windows that were put back\n");
    by_hand(text, @"Four", -300, 200);
    by_hand(text, @"One", 300, 150);
    printf("== and of one that it has just tiled\n");
    tile_by_hand(text, @"One", CGPointMake(0, 540));
    by_hand(text, @"One", 300, 150);
    tile_by_menu(text, @"Four", @"Right");
    by_hand(text, @"Four", -300, 200);
}

/// Tiled windows that the person has put away, one in the Dock and one of a hidden application. Do they move as well, and
/// can they be put back meanwhile? And a window that hangs on another one: what becomes of it when that one goes over and
/// the child is put back like the others?
static void aside(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    ends();
    pause_ms(2000);
    main_mode();
    CGRect main = CGDisplayBounds(CGMainDisplayID());
    tile_by_hand(text, @"One", CGPointMake(0, 540));
    tile_by_menu(text, @"Four", @"Right");
    tile_by_hand(stage, @"Beta", CGPointMake(CGRectGetMaxX(main) - 1, 540));
    CGRect one = ax_frame(ax_window(text, @"One")), beta = ax_frame(ax_window(stage, @"Beta"));
    CGWindowID first = ax_number(ax_window(text, @"One")), second = ax_number(ax_window(stage, @"Beta"));
    void (^tell)(NSString *) = ^(NSString *when) {
        printf("   %s: One %s\n", when.UTF8String, both_places(text, @"One").UTF8String);
        printf("   %s: Beta %s\n", when.UTF8String, both_places(stage, @"Beta").UTF8String);
        for (NSDictionary *w in offered()) {
            if ([w[@"title"] hasPrefix:@"One"] || [w[@"title"] isEqual:@"Beta"]) printf("      offered: %s %s\n", [w[@"title"] UTF8String], said(frame_of(w)).UTF8String);
        }
    };
    void (^back)(void) = ^{
        int a = oink_window_restore(first, text, one.origin.x, one.origin.y, one.size.width, one.size.height);
        int b = oink_window_restore(second, stage, beta.origin.x, beta.origin.y, beta.size.width, beta.size.height);
        printf("   put back: One %d, Beta %d\n", a, b);
        pause_ms(400);
    };
    mark = CFAbsoluteTimeGetCurrent();
    int minimized = AXUIElementSetAttributeValue((__bridge AXUIElementRef)ax_window(text, @"One"), kAXMinimizedAttribute, kCFBooleanTrue);
    int hidden = AXUIElementSetAttributeValue((__bridge AXUIElementRef)ax_application(stage), kAXHiddenAttribute, kCFBooleanTrue);
    printf("   minimized %d, hidden %d\n", minimized, hidden);
    pause_ms(1500);
    tell(@"put away");
    changes(@"the unseen screen comes", ^{ screen_comes(7); });
    tell(@"it has come");
    back();
    tell(@"put back");
    changes(@"it goes", ^{ ends(); });
    main_mode();
    tell(@"it has gone");
    back();
    tell(@"put back again");
    oink_window_unminimize(first, text);
    oink_window_unminimize(second, stage);
    pause_ms(1500);
    tell(@"seen again");
    printf("== a window that hangs on another one\n");
    id alpha = ax_window(stage, @"Alpha");
    CGWindowID parent = ax_number(alpha);
    oink_window_focus(parent, stage, true);
    pause_ms(700);
    CGPoint at = middle(ax_frame(ax_find(alpha, NSAccessibilityButtonRole, @"Child", 3)));
    mouse(kCGEventMouseMoved, at, 0); mouse(kCGEventLeftMouseDown, at, 0); mouse(kCGEventLeftMouseUp, at, 0);
    pause_ms(900);
    CGRect a = ax_frame(alpha), c = ax_frame(ax_window(stage, @"Child"));
    CGWindowID child = ax_number(ax_window(stage, @"Child"));
    void (^both)(NSString *) = ^(NSString *when) {
        printf("   %s: Alpha %s, Child %s\n", when.UTF8String, said(ax_frame(ax_window(stage, @"Alpha"))).UTF8String, said(ax_frame(ax_window(stage, @"Child"))).UTF8String);
    };
    both(@"attached");
    changes(@"the unseen screen comes", ^{ screen_comes(7); });
    both(@"it has come");
    for (int round = 0; round < 2; round++) {
        char *error = NULL, *from = oink_window_move_to_display(parent, stage, V.origin.x, V.origin.y, V.size.width, V.size.height, &error);
        oink_window_park(parent, stage, 0);
        pause_ms(700);
        both(@"Alpha is over there");
        if (round == 1) {
            printf("   the child is put back: %d\n", oink_window_restore(child, stage, c.origin.x, c.origin.y, c.size.width, c.size.height));
            pause_ms(500);
            both(@"the child is back");
        }
        printf("   Alpha goes home: %d %s\n", oink_window_restore(parent, stage, a.origin.x, a.origin.y, a.size.width, a.size.height), error ?: "");
        pause_ms(700);
        both(@"Alpha is home");
        screen([NSString stringWithFormat:@"staged-child-%d", round]);
        free(from); free(error);
    }
    changes(@"it goes", ^{ ends(); });
    both(@"it has gone");
}

/// What the system and the picker say about each window, wherever it is.
static void records(NSString *when) {
    NSArray *list = offered();
    printf("-- %s\n", when.UTF8String);
    for (NSDictionary *w in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionAll, kCGNullWindowID))) {
        NSString *title = w[(id)kCGWindowName];
        if ([w[(id)kCGWindowLayer] intValue] || !title.length || [title isEqual:@"Window"] || ![@[ @"Stage", @"TextEdit" ] containsObject:w[(id)kCGWindowOwnerName]]) continue;
        CGWindowID number = [w[(id)kCGWindowNumber] unsignedIntValue];
        pid_t pid = [w[(id)kCGWindowOwnerPID] intValue];
        BOOL offers = NO;
        for (NSDictionary *o in list) offers |= [o[@"id"] unsignedIntValue] == number;
        printf("   %s: alpha %.2f, on screen %d %s, observed %s, absence %d, offered %d\n", title.UTF8String, [w[(id)kCGWindowAlpha] doubleValue],
               [w[(id)kCGWindowIsOnscreen] boolValue], said(bounds_of(w)).UTF8String, said(standing(number, pid)).UTF8String, oink_window_absence(number, pid), offers);
    }
}

/// A window as large as the screen covers the strip at the side, where the others wait.
static void strip(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    Shared *one = share(text, @"One", 1), *alpha = share(stage, @"Alpha", 0);
    if (!one || !alpha) return;
    observe();
    press_button(alpha, @"Moves");
    neighbour = alpha;
    void (^seen)(NSString *) = ^(NSString *name) {
        printf("== strip: %s\n", name.UTF8String);
        oink_window_focus(one.window, text, true);
        pause_ms(1500);
        begin();
        follow(one, 5000, YES);
        printf("   over there: Alpha gone %d, One gone %d\n", alpha.gone, one.gone);
        records(name);
        tell([@"strip-" stringByAppendingString:name], YES, NO);
    };
    seen(@"small");
    CGRect before = one.frame, main = CGDisplayBounds(CGMainDisplayID());
    AXUIElementRef window = (AXUIElementRef)CFBridgingRetain(ax_window(text, @"One"));
    printf("   as large as the screen: %d\n", ax_set_frame(window, V));
    pause_ms(800);
    seen(@"covered");
    printf("   small again: %d\n", ax_set_frame(window, before));
    // The same on the screen that the person sees, for what the picker offers.
    AXUIElementRef other = (AXUIElementRef)CFBridgingRetain(ax_window(text, @"Two"));
    id two = (__bridge id)other;
    CGRect was = ax_frame(two);
    oink_window_focus(ax_number(two), text, true);
    printf("   Two as large as the main screen: %d\n", ax_set_frame(other, main));
    pause_ms(2000);
    records(@"the main screen is covered");
    ax_set_frame(other, was);
    system("defaults write com.apple.WindowManager AutoHide -bool true; sleep 3");
    seen(@"switched-off");
    system("killall WindowManager; sleep 4");
    seen(@"switched-off-again");
    oink_window_focus(ax_number(two), text, true);
    pause_ms(1500);
    records(@"the main screen without a strip");
    system("defaults write com.apple.WindowManager AutoHide -bool false; killall WindowManager; sleep 3");
    neighbour = nil;
}

static NSString *words(pid_t pid, NSString *title) {
    return ax_text(ax_find(ax_window(pid, title), NSAccessibilityTextAreaRole, nil, 6), kAXValueAttribute);
}

/// One window is over there, another one of the same program lies on the main screen. The person types in the picture.
static void letters(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit");
    Shared *one = share(text, @"One", 0);
    if (!one) return;
    observe();
    for (int round = 0; round < 8; round++) {
        NSString *front = round & 1 ? @"Two" : @"Alpha";
        pid_t owner = round & 1 ? text : stage;
        int focused = oink_window_focus(ax_number(ax_window(owner, front)), owner, true);
        pause_ms(1500);
        NSString *first = words(text, @"One"), *second = words(text, @"Two");
        begin();
        CGPoint at = CGPointMake(CGRectGetMidX(one.frame), one.frame.origin.y + one.frame.size.height * 0.6);
        press(one, at, NO);
        double pressed = since();
        pause_ms(round < 4 ? 60 : 700);
        admitted(one, @"before the letter", at);
        double before = since();
        type(one, 16, 0);
        NSString *arrived = nil;
        for (int n = 0; n < 60 && !arrived; n++) {
            if (![words(text, @"One") isEqual:first]) arrived = @"One";
            else if (![words(text, @"Two") isEqual:second]) arrived = @"Two";
            else pause_ms(25);
        }
        printf("== letters %d with %s in front (%d): pressed at %.0f ms, typed at %.0f ms, it is in %s at %.0f ms, One at %s\n", round, front.UTF8String, focused, pressed, before,
               arrived.UTF8String ?: "none", since(), said(standing(one.window, text)).UTF8String);
    }
}

// The unseen screen touches the other one with a corner only. A process cannot move its own.
static int move(uint32_t display, int x, int y) {
    CGDisplayConfigRef configuration = NULL;
    CGError a = CGBeginDisplayConfiguration(&configuration);
    CGError b = CGConfigureDisplayOrigin(configuration, display, x, y);
    CGError c = CGCompleteDisplayConfiguration(configuration, kCGConfigureForSession);
    printf("   moved: %d %d %d\n", a, b, c);
    return c;
}

// ---- What stands still when one program is in front of the others

/// A browser's window, which Accessibility names too, by its owner and the beginning of its title.
static CGWindowID browser_window(NSString *owner, NSString *title, pid_t *pid) {
    for (NSDictionary *w in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionAll, kCGNullWindowID))) {
        if (![w[(id)kCGWindowOwnerName] isEqual:owner] || ![w[(id)kCGWindowName] hasPrefix:title] || [w[(id)kCGWindowLayer] intValue]) continue;
        *pid = [w[(id)kCGWindowOwnerPID] intValue];
        return [w[(id)kCGWindowNumber] unsignedIntValue];
    }
    return 0;
}

static NSString *last_words(NSString *path, NSString *about) {
    NSString *text = [NSString stringWithContentsOfFile:path encoding:NSUTF8StringEncoding error:NULL], *last = @"no word";
    for (NSString *line in [text componentsSeparatedByString:@"\n"]) if ([line containsString:about]) last = line;
    return last;
}

static NSString *title_of(CGWindowID window) {
    NSDictionary *record = window_record(window);
    return record[(id)kCGWindowName] ?: @"no title";
}

/// How many pictures each window gives in 2.5 s, where the system shows it, and what its program believes.
static long steps(void) { return [NSString stringWithContentsOfFile:@"/tmp/stage-steps.txt" encoding:NSUTF8StringEncoding error:NULL].integerValue; }

static void moving(NSString *what) {
    pause_ms(1500);
    begin();
    long from = steps();
    pause_ms(2500);
    long drawn = steps() - from;
    NSMutableArray *all = [NSMutableArray array];
    for (Shared *s in all_shared()) {
        NSUInteger coded, samples;
        @synchronized (s) { coded = s.coded; samples = s.samples; }
        NSDictionary *record = window_record(s.window);
        CGRect r = CGRectNull;
        record_rect(record, &r);
        [all addObject:[NSString stringWithFormat:@"%@ %lu of %lu%s [%@%@]", s.name, (unsigned long)coded, (unsigned long)samples,
            [record[(id)kCGWindowIsOnscreen] boolValue] ? "" : " not on screen", said(r),
            [s.name isEqual:@"Alpha"] ? [NSString stringWithFormat:@", %@, drew %ld", last_words(@"/tmp/stage-sight.txt", @"Alpha"), drawn]
                : [s.name hasPrefix:@"page"] ? [@", " stringByAppendingString:title_of(s.window)] : @""]];
    }
    printf("MOVING %s | %s\n", what.UTF8String, [all componentsJoinedByString:@" | "].UTF8String);
}

static void tree(id element, int depth) {
    if (depth > 7) return;
    CFArrayRef names = NULL;
    AXUIElementCopyActionNames((__bridge AXUIElementRef)element, &names);
    NSMutableArray *actions = [NSMutableArray array];
    for (NSString *name in CFBridgingRelease(names)) {
        CFStringRef says = NULL;
        AXUIElementCopyActionDescription((__bridge AXUIElementRef)element, (__bridge CFStringRef)name, &says);
        [actions addObject:[NSString stringWithFormat:@"%@ (%@)", [name stringByReplacingOccurrencesOfString:@"\n" withString:@" / "], CFBridgingRelease(says) ?: @""]];
    }
    printf("      %*s%s/%s title %s, says %s, id %s, %s, actions %s\n", depth * 2, "", ax_text(element, kAXRoleAttribute).UTF8String ?: "-",
           ax_text(element, kAXSubroleAttribute).UTF8String ?: "-", ax_text(element, kAXTitleAttribute).UTF8String ?: "-",
           ax_text(element, kAXDescriptionAttribute).UTF8String ?: "-", ax_text(element, CFSTR("AXIdentifier")).UTF8String ?: "-",
           said(ax_frame(element)).UTF8String, [actions componentsJoinedByString:@"; "].UTF8String);
    id children = ax(element, kAXChildrenAttribute);
    for (id child in [children isKindOfClass:NSArray.class] ? children : @[]) tree(child, depth + 1);
}

static void stages(BOOL on) {
    system(on ? "defaults write com.apple.WindowManager GloballyEnabled -bool true" : "defaults write com.apple.WindowManager GloballyEnabled -bool false");
}

/// The picture of a window at the side, with Shift: the person's way to put it beside the one in front.
static void beside(Shared *s, BOOL shift) {
    CGRect r = CGRectNull;
    record_rect(window_record(s.window), &r);
    CGPoint at = middle(r);
    CGEventFlags flags = shift ? kCGEventFlagMaskShift : 0;
    for (int n = 0; n < 4; n++) {
        static const CGEventType types[] = { kCGEventMouseMoved, kCGEventMouseMoved, kCGEventLeftMouseDown, kCGEventLeftMouseUp };
        CGEventRef e = CGEventCreateMouseEvent(NULL, types[n], n ? at : CGPointMake(at.x + 3, at.y), kCGMouseButtonLeft);
        CGEventSetFlags(e, flags);
        CGEventPost(kCGHIDEventTap, e);
        CFRelease(e);
        pause_ms(120);
    }
    printf("   %s%s at %s\n", shift ? "shift and " : "", s.name.UTF8String, said(r).UTF8String);
}

/// The thumbnails at the side, each with the numbers of its windows.
static void thumbnails(id element, int depth, void (^each)(id, NSArray *)) {
    id numbers = ax(element, CFSTR("AXWindowsIDs"));
    if ([numbers isKindOfClass:NSArray.class] && [numbers count]) each(element, numbers);
    id children = depth < 7 ? ax(element, kAXChildrenAttribute) : nil;
    for (id child in [children isKindOfClass:NSArray.class] ? children : @[]) thumbnails(child, depth + 1, each);
}

static id thumbnail_of(CGWindowID window) {
    __block id its = nil;
    pid_t manager = running(@"com.apple.WindowManager");
    if (manager) thumbnails(ax_application(manager), 0, ^(id element, NSArray *numbers) {
        if ([numbers containsObject:@(window)]) its = element;
    });
    return its;
}

/// Everything that a thumbnail offers beside a click, each on the thumbnail of this window.
static void tried(Shared *s) {
    id its = thumbnail_of(s.window);
    if (!its) { printf("   no thumbnail has %s\n", s.name.UTF8String); return; }
    CFArrayRef names = NULL;
    AXUIElementCopyActionNames((__bridge AXUIElementRef)its, &names);
    for (NSString *name in CFBridgingRelease(names)) {
        if ([@[ (id)kAXPressAction, (id)kAXShowMenuAction, @"AXScrollToVisible" ] containsObject:name]) continue;
        id now = thumbnail_of(s.window);
        if (!now) { printf("   %s has no thumbnail any more\n", s.name.UTF8String); return; }
        AXError done = AXUIElementPerformAction((__bridge AXUIElementRef)now, (__bridge CFStringRef)name);
        NSString *flat = [name stringByReplacingOccurrencesOfString:@"\n" withString:@" / "];
        printf("   the action \"%s\" on the thumbnail of %s: %d\n", flat.UTF8String, s.name.UTF8String, done);
        pause_ms(1200);
        moving([NSString stringWithFormat:@"after the action %@ for %@", flat, s.name]);
    }
}

static void shelf(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit"), browser = 0;
    CGWindowID page = 0;
    for (int n = 0; n < 300 && !page; n++) { page = browser_window(@"Google Chrome", @"moving", &browser); if (!page) pause_ms(100); }
    id two = ax_window(text, @"Two");
    Shared *alpha = share(stage, @"Alpha", 1), *moves = page ? share_window(browser, page, @"page", 2) : nil;
    printf("   alpha %d, page %u %s\n", alpha != nil, page, title_of(page).UTF8String);
    if (!alpha || !moves) return;
    observe();
    press_button(alpha, @"Moves");
    void (^round)(NSString *) = ^(NSString *name) {
        for (Shared *s in all_shared()) {
            BOOL front = oink_window_focus(s.window, s.pid, true);
            moving([NSString stringWithFormat:@"%@, %@ in front (%d)", name, s.name, front]);
        }
        BOOL front = oink_window_focus(ax_number(two), text, true);
        moving([NSString stringWithFormat:@"%@, a text on the main screen in front (%d)", name, front]);
    };
    round(@"plain");
    stages(YES);
    pause_ms(2500);
    round(@"stages");
    screen(@"stages");
    Shared *one = share(text, @"One", 0);
    if (!one) return;
    round(@"stages, three");
    oink_window_focus(one.window, text, true);
    pause_ms(1500);
    screen(@"stages-one");
    printf("== the side of the screen, as it names itself\n");
    pid_t manager = running(@"com.apple.WindowManager");
    if (manager) tree(ax_application(manager), 0);
    if (manager) thumbnails(ax_application(manager), 0, ^(id element, NSArray *numbers) {
        printf("   thumbnail at %s has the windows %s\n", said(ax_frame(element)).UTF8String, [numbers componentsJoinedByString:@" "].UTF8String);
    });
    for (Shared *s in @[ alpha, moves ]) tried(s);
    screen(@"stages-offered");
    round(@"stages, after the actions");
    // Everything apart again, for the way with the mouse.
    stages(NO);
    pause_ms(2000);
    stages(YES);
    pause_ms(2500);
    oink_window_focus(one.window, text, true);
    pause_ms(1500);
    moving(@"stages, apart again");
    for (Shared *s in @[ alpha, moves ]) { beside(s, YES); pause_ms(1200); }
    moving(@"stages, after shift and a click on each");
    screen(@"stages-beside");
    round(@"stages, after that");
    system("defaults write com.apple.WindowManager AutoHide -bool true");
    pause_ms(2000);
    round(@"stages without the side");
    system("defaults write com.apple.WindowManager AutoHide -bool false");
    oink_window_focus(one.window, text, true);
    pause_ms(2000);
    mark = CFAbsoluteTimeGetCurrent();
    stages(NO);
    for (int n = 0; n < 100; n++) {
        CGRect r = CGRectNull;
        record_rect(window_record(alpha.window), &r);
        if (r.size.width > 400) break;
        pause_ms(50);
    }
    printf("   without stages Alpha is back after %.0f ms\n", since());
    round(@"plain again");
    system("'/System/Applications/Mission Control.app/Contents/MacOS/Mission Control' 1 & sleep 1");
    moving(@"the desktop is shown");
    screen(@"desktop");
    system("'/System/Applications/Mission Control.app/Contents/MacOS/Mission Control' 1 & sleep 1");
    moving(@"and no longer");
}

// ---- The product's own way to keep all of them on the stage

/// The program and the window that would get the next key.
static NSString *front_now(void) {
    NSRunningApplication *app = NSWorkspace.sharedWorkspace.frontmostApplication;
    id window = app ? ax(ax_application(app.processIdentifier), kAXFocusedWindowAttribute) : nil;
    return [NSString stringWithFormat:@"%@/%@", app.localizedName ?: @"nobody", [ax_text(window, kAXTitleAttribute) componentsSeparatedByString:@" "].firstObject ?: @""];
}

static void onto(NSString *what) {
    uint32_t ids[8], n = 0;
    for (Shared *s in all_shared()) if (n < 8) ids[n++] = s.window;
    NSString *before = front_now();
    mark = CFAbsoluteTimeGetCurrent();
    uint32_t moved = oink_windows_onto_stage(ids, n, V.origin.x, V.origin.y, V.size.width, V.size.height);
    double took = since();
    NSMutableArray *then = [NSMutableArray array];
    for (int i = 0; i < 20; i++) {
        NSString *now = front_now();
        if (![[then.lastObject componentsSeparatedByString:@"@"].firstObject isEqual:now]) [then addObject:[NSString stringWithFormat:@"%@@%.0f", now, since()]];
        pause_ms(60);
    }
    printf("ONTO %s: %u of %u moved in %.0f ms; the keys went to %s, then %s\n", what.UTF8String, moved, n, took, before.UTF8String,
           [then componentsJoinedByString:@" "].UTF8String);
}

static void strips(NSString *when) {
    pid_t manager = running(@"com.apple.WindowManager");
    NSMutableArray *all = [NSMutableArray array];
    if (manager) thumbnails(ax_application(manager), 0, ^(id element, NSArray *numbers) {
        NSMutableArray *names = [NSMutableArray array];
        for (NSNumber *n in numbers) {
            NSDictionary *record = window_record(n.unsignedIntValue);
            [names addObject:[NSString stringWithFormat:@"%@ %@ %@", n, record[(id)kCGWindowOwnerName] ?: @"?", [record[(id)kCGWindowName] componentsSeparatedByString:@" "].firstObject ?: @"?"]];
        }
        [all addObject:[NSString stringWithFormat:@"%@ {%@}", said(ax_frame(element)), [names componentsJoinedByString:@", "]]];
    });
    id children = manager ? ax(ax_application(manager), kAXChildrenAttribute) : nil;
    printf("STRIPS %s: %lu displays, %s\n", when.UTF8String, (unsigned long)([children isKindOfClass:NSArray.class] ? [children count] : 0), [all componentsJoinedByString:@" | "].UTF8String);
}

/// One program's window home after the other, as the product brings them, and how each stands there.
static void all_home(NSString *what, NSDictionary<NSNumber *, NSValue *> *homes) {
    NSArray<Shared *> *all = all_shared();
    @synchronized (Shared.class) { [sharedWindows removeAllObjects]; }
    pause_ms(700); // The timer that looks at them has let go.
    for (Shared *s in all) {
        oink_video_stop(s->handle);
        CGRect r = homes[@(s.window)].rectValue;
        BOOL home = oink_window_restore(s.window, s.pid, r.origin.x, r.origin.y, r.size.width, r.size.height);
        pause_ms(700);
        CGRect shown = CGRectNull;
        record_rect(window_record(s.window), &shown);
        printf("HOME %s: %s %d, belongs at %s, the program says %s, the screen shows %s, the keys go to %s\n", what.UTF8String, s.name.UTF8String, home,
               said(r).UTF8String, said(standing(s.window, s.pid)).UTF8String, said(shown).UTF8String, front_now().UTF8String);
    }
    pause_ms(1500);
    strips([what stringByAppendingString:@", all at home"]);
}

static void shelf4(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit"), browser = 0;
    CGWindowID page = 0;
    for (int n = 0; n < 300 && !page; n++) { page = browser_window(@"Google Chrome", @"moving", &browser); if (!page) pause_ms(100); }
    id two = ax_window(text, @"Two"), alpha = ax_window(stage, @"Alpha"), one = ax_window(text, @"One"), moves = ax_window(browser, @"moving");
    if (!two || !alpha || !one || !page) { printf("   not all there: %d %d %d %u\n", two != nil, alpha != nil, one != nil, page); return; }
    NSDictionary *homes = @{ @(ax_number(alpha)): [NSValue valueWithRect:ax_frame(alpha)], @(ax_number(one)): [NSValue valueWithRect:ax_frame(one)],
                             @(page): [NSValue valueWithRect:ax_frame(moves)] };
    void (^work_here)(void) = ^{ oink_window_focus(ax_number(two), text, true); };
    strips(@"without stages");
    onto(@"without stages");
    // Round 0 shows what the system does by itself, all others have the product's action, also where there are no stages.
    for (int round = 0; round < 5; round++) {
        NSString *name = @[ @"nothing done", @"kept on the stage", @"the side hidden", @"one window at a time", @"no stages" ][round];
        printf("== %s\n", name.UTF8String);
        BOOL keep = round >= 1;
        system(round == 2 ? "defaults write com.apple.WindowManager AutoHide -bool true" : "defaults write com.apple.WindowManager AutoHide -bool false");
        system(round == 3 ? "defaults write com.apple.WindowManager AppWindowGroupingBehavior -int 0" : "defaults write com.apple.WindowManager AppWindowGroupingBehavior -int 1");
        stages(round != 4);
        pause_ms(2500);
        work_here();
        pause_ms(800);
        strips([name stringByAppendingString:@", at the start"]);
        Shared *a = share(stage, @"Alpha", 1), *p = share_window(browser, page, @"page", 2);
        if (!a || !p) return;
        if (!round) observe();
        press_button(a, @"Moves");
        moving([name stringByAppendingString:@", two of them, as they came"]);
        if (keep) onto([name stringByAppendingString:@", the second has come"]);
        moving([name stringByAppendingString:@", two of them"]);
        work_here();
        pause_ms(600);
        if (keep) onto([name stringByAppendingString:@", the person works here"]);
        moving([name stringByAppendingString:@", the person works here"]);
        Shared *o = share(text, @"One", 0);
        if (!o) return;
        if (keep) { pause_ms(900); onto([name stringByAppendingString:@", the third has come"]); }
        oink_window_focus(a.window, a.pid, true);
        moving([name stringByAppendingString:@", three, a click on Alpha"]);
        oink_window_focus(p.window, p.pid, true);
        moving([name stringByAppendingString:@", three, a click on page"]);
        if (keep) onto([name stringByAppendingString:@", nothing left to do"]);
        strips([name stringByAppendingString:@", three over there"]);
        if (!round && running(@"com.apple.WindowManager")) tree(ax_application(running(@"com.apple.WindowManager")), 0);
        screen([NSString stringWithFormat:@"round%d", round]);
        work_here();
        pause_ms(600);
        press_button(a, @"Moves");
        all_home(name, homes);
        screen([NSString stringWithFormat:@"staged%d", round]);
    }
    stages(YES);
    pause_ms(2500);
    Shared *a = share(stage, @"Alpha", 1), *p = share_window(browser, page, @"page", 2);
    if (!a || !p) return;
    press_button(a, @"Moves");
    onto(@"before the desktop is shown");
    moving(@"before the desktop is shown");
    // A click on the wallpaper of the main screen, where nothing stands.
    CGPoint empty = CGPointMake(1700, 1000);
    mouse(kCGEventMouseMoved, empty, kCGMouseButtonLeft);
    mouse(kCGEventLeftMouseDown, empty, kCGMouseButtonLeft);
    mouse(kCGEventLeftMouseUp, empty, kCGMouseButtonLeft);
    moving(@"a click on the wallpaper");
    strips(@"a click on the wallpaper");
    onto(@"after the click on the wallpaper");
    moving(@"after that");
    oink_window_focus(a.window, a.pid, true);
    moving(@"a click on Alpha over there");
    onto(@"after the click on Alpha");
    moving(@"and after that");
    all_home(@"after the desktop", homes);
    stages(NO);
}

// ---- Where the keys go while the product keeps all windows on the stage

static NSMutableArray<NSString *> *tale;
static CFAbsoluteTime told_from;
static double told(void) { return (CFAbsoluteTimeGetCurrent() - told_from) * 1000; }
static void say(NSString *what) { @synchronized (tale) { [tale addObject:[NSString stringWithFormat:@"%.0f %@", told(), what]]; } }

static id focused_of(pid_t pid) { return ax(ax_application(pid), kAXFocusedWindowAttribute); }

/// As in the product once a second. `keeping`: the window that had the keys gets them back when a program that was put on
/// the stage has taken them.
static void look_once(BOOL keeping) {
    uint32_t ids[8], n = 0;
    NSMutableSet *pids = [NSMutableSet set];
    for (Shared *s in all_shared()) if (n < 8) { ids[n++] = s.window; [pids addObject:@(s.pid)]; }
    if (!n) return;
    pid_t front = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    id window = front ? focused_of(front) : nil;
    double from = told();
    uint32_t moved = oink_windows_onto_stage(ids, n, V.origin.x, V.origin.y, V.size.width, V.size.height);
    if (!moved) return;
    say([NSString stringWithFormat:@"ADDED %u in %.0f ms", moved, told() - from]);
    if (!keeping || !front || !window) return;
    for (int i = 0; i < 80; i++) {
        pause_ms(10);
        pid_t now = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
        id there = now ? focused_of(now) : nil;
        if (now == front && there && CFEqual((__bridge CFTypeRef)there, (__bridge CFTypeRef)window)) continue;
        if (![pids containsObject:@(now)]) { say(@"gone elsewhere"); return; }
        BOOL back = ax_raise((__bridge AXUIElementRef)ax_application(front), (__bridge AXUIElementRef)window);
        say([NSString stringWithFormat:@"TAKEN after %.0f ms, given back: %d", told() - from, back]);
        return;
    }
}

static void watch_keys(NSString *what, Shared *wanted, int ms, BOOL keeping) {
    NSString *last = nil;
    double next = told() + 1000;
    for (double until = told() + ms; told() < until;) {
        if (told() >= next) {
            next += 1000;
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ look_once(keeping); });
        }
        NSString *now = front_now();
        if (![now isEqual:last]) { say(now); last = now; }
        pause_ms(15);
    }
    pid_t front = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    BOOL right = !wanted || (front == wanted.pid && ax_number(focused_of(front)) == wanted.window);
    printf("KEYS %s %s: %s\n", right ? "right" : "WRONG", what.UTF8String, [tale componentsJoinedByString:@" | "].UTF8String);
    @synchronized (tale) { [tale removeAllObjects]; }
    told_from = CFAbsoluteTimeGetCurrent();
}

static void click_at(CGPoint at) {
    mouse(kCGEventMouseMoved, at, kCGMouseButtonLeft);
    pause_ms(60);
    mouse(kCGEventLeftMouseDown, at, kCGMouseButtonLeft);
    mouse(kCGEventLeftMouseUp, at, kCGMouseButtonLeft);
}

/// The rectangles of the groups of Stage Manager, one for each display.
static NSString *groups(void) {
    pid_t manager = running(@"com.apple.WindowManager");
    id children = manager ? ax(ax_application(manager), kAXChildrenAttribute) : nil;
    NSMutableArray *all = [NSMutableArray array];
    for (id child in [children isKindOfClass:NSArray.class] ? children : @[]) [all addObject:said(ax_frame(child))];
    return [all componentsJoinedByString:@" "];
}

/// Every way to set Stage Manager up, each with a new unseen screen, for which the system remembers no stage.
static void keys_on_the_stage(void) {
    pid_t stage = running(@"trial.stage"), text = running(@"com.apple.TextEdit"), browser = 0;
    CGWindowID page = 0;
    for (int n = 0; n < 300 && !page; n++) { page = browser_window(@"Google Chrome", @"moving", &browser); if (!page) pause_ms(100); }
    id two = ax_window(text, @"Two"), alpha = ax_window(stage, @"Alpha"), one = ax_window(text, @"One"), moves = ax_window(browser, @"moving");
    if (!two || !alpha || !one || !page) { printf("   not all there: %d %d %d %u\n", two != nil, alpha != nil, one != nil, page); return; }
    NSDictionary *homes = @{ @(ax_number(alpha)): [NSValue valueWithRect:ax_frame(alpha)], @(ax_number(one)): [NSValue valueWithRect:ax_frame(one)],
                             @(page): [NSValue valueWithRect:ax_frame(moves)] };
    tale = [NSMutableArray array];
    told_from = CFAbsoluteTimeGetCurrent();
    observe();
    for (int round = 0; round < 7; round++) {
        NSString *name = @[ @"the side shown", @"the side hidden", @"one window at a time", @"hidden and one at a time", @"a large page over the side", @"hidden and one at a time again", @"no stages" ][round];
        printf("== round %d: %s\n", round, name.UTF8String);
        system(round == 1 || round == 3 || round == 5 ? "defaults write com.apple.WindowManager AutoHide -bool true" : "defaults write com.apple.WindowManager AutoHide -bool false");
        system(round == 2 || round == 3 || round == 5 ? "defaults write com.apple.WindowManager AppWindowGroupingBehavior -int 0" : "defaults write com.apple.WindowManager AppWindowGroupingBehavior -int 1");
        stages(round != 6);
        pause_ms(1500);
        if (screenHandle) {
            double from = CFAbsoluteTimeGetCurrent();
            bool gone = oink_vdisplay_destroy(screenHandle); screenHandle = NULL;
            printf("   the unseen screen was released in %.0f ms, %s\n", (CFAbsoluteTimeGetCurrent() - from) * 1000, gone ? "gone" : "WRONG: still there");
            pause_ms(1000);
        }
        if (!screen_comes((uint32_t)(60 + round))) return;
        pause_ms(1500);
        if (round == 4) {
            CGRect home = ax_frame(moves);
            oink_window_restore(page, browser, home.origin.x, home.origin.y, 1560, 940);
            pause_ms(500);
        }
        Shared *all[3] = { nil, nil, nil };
        for (int k = 0; k < 3; k++) {
            int which = (round + k) % 3;
            NSString *own_name = @[ @"Alpha", @"page", @"One" ][which];
            pid_t pid = which == 0 ? stage : which == 1 ? browser : text;
            CGWindowID number = which == 0 ? ax_number(alpha) : which == 1 ? page : ax_number(one);
            // The person takes it by its title on the main screen.
            oink_window_focus(number, pid, true);
            pause_ms(700);
            Shared *s = share_window(pid, number, own_name, (uint32_t)k);
            if (!s) return;
            all[which] = s;
            watch_keys([own_name stringByAppendingString:@" has come"], s, 3600, NO);
        }
        // As the product lays them out: one step away from the corner for each that is smaller.
        for (int i = 0; i < 3; i++) {
            uint32_t rank = 0;
            CGSize own_size = standing(all[i].window, all[i].pid).size;
            for (int j = 0; j < 3; j++) {
                CGSize other = standing(all[j].window, all[j].pid).size;
                double a = other.width * other.height, b = own_size.width * own_size.height;
                if (j != i && (a < b || (a == b && j < i))) rank++;
            }
            oink_window_park(all[i].window, all[i].pid, rank);
        }
        strips([name stringByAppendingString:@", three over there"]);
        oink_window_focus(ax_number(two), text, true);
        watch_keys(@"the person goes to the main screen", nil, 1300, NO);
        id moves_button = ax_find(ax_window(stage, @"Alpha"), NSAccessibilityButtonRole, @"Moves", 3);
        if (moves_button) AXUIElementPerformAction((__bridge AXUIElementRef)moves_button, kAXPressAction);
        moving([NSString stringWithFormat:@"%@, the person works here", name]);
        oink_window_focus(page, browser, true);
        pause_ms(1500);
        moving([NSString stringWithFormat:@"%@, a click on page", name]);
        // Now the other program stands at the side of the person's own screen. That side is none of the product's business.
        printf("GROUPS %s: %s, the unseen screen %s\n", name.UTF8String, groups().UTF8String, said(V).UTF8String);
        oink_window_focus(ax_number(two), text, true);
        pause_ms(1200);
        id beta = ax_window(stage, @"Beta");
        uint32_t own_window = beta ? ax_number(beta) : 0;
        NSMutableString *at = [NSMutableString string];
        if (running(@"com.apple.WindowManager")) thumbnails(ax_application(running(@"com.apple.WindowManager")), 0, ^(id element, NSArray *numbers) {
            if ([numbers containsObject:@(own_window)]) [at appendString:said(ax_frame(element))];
        });
        uint32_t moved = oink_windows_onto_stage(&own_window, 1, V.origin.x, V.origin.y, V.size.width, V.size.height);
        printf("OWN %s %s: Beta %u stands at the side at %s, %u moved\n", moved ? "WRONG" : at.length || round == 6 ? "right" : "unclear", name.UTF8String, own_window, at.UTF8String, moved);
        screen([NSString stringWithFormat:@"round%d", round]);
        if (round == 4) { CGRect r = homes[@(page)] ? [homes[@(page)] rectValue] : ax_frame(moves); homes = @{ @(ax_number(alpha)): homes[@(ax_number(alpha))], @(ax_number(one)): homes[@(ax_number(one))], @(page): [NSValue valueWithRect:r] }; }
        all_home(name, homes);
    }
    system("defaults write com.apple.WindowManager AutoHide -bool false; defaults write com.apple.WindowManager AppWindowGroupingBehavior -int 1");
    stages(NO);
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IONBF, 0);
        if (argc == 5) return move((uint32_t)atoi(argv[2]), atoi(argv[3]), atoi(argv[4]));
        NSString *part = argc > 1 ? @(argv[1]) : @"";
        own = @(argv[0]);
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        sharedWindows = [NSMutableArray array];
        plainSample = method_setImplementation(class_getInstanceMethod(OinkDisplayCapture.class, @selector(stream:didOutputSampleBuffer:ofType:)), (IMP)sampled);
        plainStop = method_setImplementation(class_getInstanceMethod(OinkDisplayCapture.class, @selector(stream:didStopWithError:)), (IMP)stopped);
        plainFilter = method_setImplementation(class_getInstanceMethod(OinkDisplayCapture.class, @selector(showFilter:part:)), (IMP)filtered);
        [NSThread detachNewThreadWithBlock:^{
            printf("== part %s: trusted %d, screen %d\n", part.UTF8String, AXIsProcessTrusted(), CGPreflightScreenCaptureAccess());
            if (!screen_comes(7)) exit(2);
            pause_ms(1500);
            printf("main %s, unseen %u %s\n", said(CGDisplayBounds(CGMainDisplayID())).UTF8String, unseen, said(V).UTF8String);
            if ([part isEqual:@"menus"]) menus();
            if ([part isEqual:@"pinyin"]) pinyin();
            if ([part isEqual:@"manager"]) manager();
            if ([part isEqual:@"dock"]) dock();
            if ([part isEqual:@"minimize"]) minimize();
            if ([part isEqual:@"full"]) full();
            if ([part isEqual:@"away"]) away();
            if ([part isEqual:@"bare"]) bare();
            if ([part isEqual:@"memory"]) memory();
            if ([part isEqual:@"before"]) before_it();
            if ([part isEqual:@"staged"]) staged();
            if ([part hasPrefix:@"used"]) used();
            if ([part hasPrefix:@"letters"]) letters();
            if ([part isEqual:@"strip"]) strip();
            if ([part hasPrefix:@"corner"]) corner();
            if ([part hasPrefix:@"race"]) race();
            if ([part hasPrefix:@"tiled"]) tiled();
            if ([part hasPrefix:@"tiles"]) tiles();
            if ([part hasPrefix:@"refit"]) refit();
            if ([part hasPrefix:@"aside"]) aside();
            if ([part isEqual:@"shelf6"]) keys_on_the_stage();
            else if ([part isEqual:@"shelf4"]) shelf4();
            else if ([part hasPrefix:@"shelf"]) shelf();
            printf("== end\n");
            exit(0);
        }];
        [NSApp run];
    }
    return 0;
}
