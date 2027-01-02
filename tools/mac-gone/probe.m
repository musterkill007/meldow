// Throwaway: in which order the list of displays, the places of the other monitors and the windows change when the unseen
// screen goes, as the product's own process sees it.
#include "../../crates/oink-video/native/capture.m"

bool oink_video_recording_allowed(void) { return CGPreflightScreenCaptureAccess(); }
bool oink_video_refresh_recording_allowed(void) { return false; }

static CFAbsoluteTime mark;
static double since(void) { return (CFAbsoluteTimeGetCurrent() - mark) * 1000; }
static void pause_ms(int ms) { usleep((useconds_t)ms * 1000); }
static NSString *said(CGRect r) { return [NSString stringWithFormat:@"%.0f,%.0f %.0fx%.0f", r.origin.x, r.origin.y, r.size.width, r.size.height]; }

static CGDirectDisplayID outer(void) {
    CGDirectDisplayID ids[32]; uint32_t n = 0;
    CGGetOnlineDisplayList(32, ids, &n);
    for (uint32_t i = 0; i < n; i++) if (CGDisplayVendorNumber(ids[i]) == 0x10ac && CGDisplaySerialNumber(ids[i]) == 7) return ids[i];
    return 0;
}
static BOOL listed(CGDirectDisplayID id) {
    CGDirectDisplayID ids[32]; uint32_t n = 0;
    CGGetOnlineDisplayList(32, ids, &n);
    for (uint32_t i = 0; i < n; i++) if (ids[i] == id) return YES;
    return NO;
}

static pid_t editor;
static id window_named(NSString *title, CGWindowID *number) {
    id application = CFBridgingRelease(AXUIElementCreateApplication(editor));
    CFTypeRef windows = NULL;
    AXUIElementCopyAttributeValue((__bridge AXUIElementRef)application, kAXWindowsAttribute, &windows);
    for (id window in (NSArray *)CFBridgingRelease(windows)) {
        CFTypeRef name = NULL;
        AXUIElementCopyAttributeValue((__bridge AXUIElementRef)window, kAXTitleAttribute, &name);
        NSString *text = CFBridgingRelease(name);
        if (![text containsString:title]) continue;
        window_id_function()((__bridge AXUIElementRef)window, number);
        return window;
    }
    return nil;
}
static void put(id window, CGRect r) {
    for (int i = 0; i < 2; i++) {
        AXValueRef p = AXValueCreate(kAXValueTypeCGPoint, &r.origin), s = AXValueCreate(kAXValueTypeCGSize, &r.size);
        AXUIElementSetAttributeValue((__bridge AXUIElementRef)window, kAXPositionAttribute, p);
        AXUIElementSetAttributeValue((__bridge AXUIElementRef)window, kAXSizeAttribute, s);
        CFRelease(p); CFRelease(s);
    }
}
static CGRect ax_place(id window) {
    CGRect r = CGRectZero;
    ax_rect((__bridge AXUIElementRef)window, &r);
    return r;
}
static CGRect place_of(CGWindowID number) {
    CGRect r = CGRectZero;
    record_rect(window_record(number), &r);
    return r;
}
static NSString *monitors(void) {
    char *text = oink_video_monitors();
    NSString *all = text ? @(text) : @"none";
    free(text);
    return all;
}

static void changed(CGDirectDisplayID id, CGDisplayChangeSummaryFlags flags, void *user) {
    (void)user;
    printf("   %6.1f ms told on the main thread: display %u flags %x\n", since(), id, flags);
}

static void round_of(int number, BOOL between, const char *tool) {
    printf("== round %d: %s\n", number, between ? "the monitor goes back to another place" : "the monitor stays");
    uint32_t unseen = 0; char *error = NULL;
    void *handle = oink_vdisplay_create(between ? 77 : 78, 1600, 1000, &unseen, &error);
    if (!handle) { printf("NOT: no display: %s\n", error ?: ""); free(error); pause_ms(1500); return; }
    pause_ms(1000);
    if (between) { char line[512]; snprintf(line, sizeof line, "'%s' between", tool); fflush(stdout); system(line); pause_ms(1500); }
    CGDirectDisplayID second = outer();
    CGRect stands = CGDisplayBounds(second);
    CGWindowID one = 0, two = 0;
    id first = window_named(@"One", &one), other = window_named(@"Two", &two);
    put(first, CGRectMake(210, 80, 656, 422));
    put(other, CGRectMake(stands.origin.x + 200, stands.origin.y + 120, 640, 420));
    pause_ms(700);
    CGRect home1 = place_of(one), home2 = place_of(two);
    NSString *noted = monitors();
    printf("   before: unseen %u at %s, the monitor at %s, One %s, Two %s\n", unseen, said(CGDisplayBounds(unseen)).UTF8String,
           said(stands).UTF8String, said(home1).UTF8String, said(home2).UTF8String);
    __block BOOL ends = NO;
    dispatch_queue_t queue = dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    dispatch_async(queue, ^{
        NSString *last = nil;
        while (!ends) {
            @autoreleasepool {
                // The same order as in the product: the monitors first, then the window.
                NSString *now = [NSString stringWithFormat:@"listed %d, monitor %@, One %@, Two %@", listed(unseen), said(CGDisplayBounds(second)),
                                 said(place_of(one)), said(place_of(two))];
                if (![now isEqual:last]) { printf("   %6.1f ms %s\n", since(), now.UTF8String); last = now; }
            }
            usleep(300);
        }
        dispatch_semaphore_signal(done);
    });
    dispatch_async(queue, ^{
        NSString *last = nil;
        while (!ends) {
            @autoreleasepool {
                NSString *now = [NSString stringWithFormat:@"accessibility: One %@, Two %@", said(ax_place(first)), said(ax_place(other))];
                if (![now isEqual:last]) { printf("   %6.1f ms %s\n", since(), now.UTF8String); last = now; }
            }
            usleep(2000);
        }
        dispatch_semaphore_signal(done);
    });
    pause_ms(60);
    mark = CFAbsoluteTimeGetCurrent();
    oink_vdisplay_destroy(handle);
    double returned = since();
    NSString *at_once = monitors();
    CGRect seen = place_of(two);
    int looks = 0;
    while (looks < 100 && CGDisplayIsOnline(unseen)) { usleep(10000); looks++; }
    double gone = since();
    NSString *then = monitors();
    pause_ms(1500);
    ends = YES;
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER); dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    NSString *finally = monitors();
    printf("   destroy returned after %.1f ms, no longer online after %.1f ms (%d looks)\n", returned, gone, looks);
    printf("   monitors: noted %s | when it returned %s | when it was gone %s | at the end %s\n", noted.UTF8String, at_once.UTF8String,
           then.UTF8String, finally.UTF8String);
    printf("%s WITHOUT the wait: the monitors are %s, and Two stood at %s\n", [at_once isEqual:finally] ? "RIGHT" : "STALE",
           [at_once isEqual:finally] ? "the final ones" : "still the old ones", said(seen).UTF8String);
    printf("%s WITH the wait\n", [then isEqual:finally] ? "RIGHT" : "STALE");
    printf("   at the end: One %s, Two %s\n", said(place_of(one)).UTF8String, said(place_of(two)).UTF8String);
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IONBF, 0);
        NSString *tool = @(argv[1]);
        editor = atoi(argv[2]);
        mark = CFAbsoluteTimeGetCurrent();
        [NSApplication sharedApplication];
        CGDisplayRegisterReconfigurationCallback(changed, NULL);
        printf("   access: %d, monitors %s\n", AXIsProcessTrusted(), monitors().UTF8String);
        [NSThread detachNewThreadWithBlock:^{
            for (int i = 1; i <= 10; i++) round_of(i, i % 3 != 0, tool.UTF8String);
            exit(0);
        }];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp run];
    }
    return 0;
}
