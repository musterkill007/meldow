// Throwaway: which ways of posting a click or a scroll to one process reach its window, without moving the pointer.
#import <Cocoa/Cocoa.h>
#import <WebKit/WebKit.h>
#import <ApplicationServices/ApplicationServices.h>
#include <dlfcn.h>
extern void CGEventSetWindowLocation(CGEventRef event, CGPoint at);
extern CGPoint CGEventGetWindowLocation(CGEventRef event);
typedef void (*PostToPid)(pid_t, CGEventRef);

@interface Plain : NSView @end
@implementation Plain
- (void)told:(NSEvent *)e what:(const char *)what {
    NSPoint at = [self convertPoint:e.locationInWindow fromView:nil];
    printf("GOT plain %s %.0f %.0f clicks=%ld\n", what, at.x, at.y, (long)e.clickCount);
}
- (void)mouseDown:(NSEvent *)e { [self told:e what:"down"]; }
- (void)mouseUp:(NSEvent *)e { [self told:e what:"up"]; }
- (void)drawRect:(NSRect)r { [NSColor.systemTealColor setFill]; NSRectFill(self.bounds); }
@end
@interface Hand : NSObject <WKScriptMessageHandler, NSWindowDelegate> @end
@implementation Hand
- (void)pressed:(id)sender { printf("GOT button\n"); }
- (void)scrolled:(NSNotification *)n { printf("GOT scroll %.0f\n", ((NSClipView *)n.object).bounds.origin.y); }
- (void)userContentController:(WKUserContentController *)c didReceiveScriptMessage:(WKScriptMessage *)m { printf("GOT web %s\n", [NSString stringWithFormat:@"%@", m.body].UTF8String); }
- (void)menuChosen:(id)sender { printf("GOT menu item\n"); }
@end
static NSString *const Page = @"<body style='margin:0;height:3000px;background:#fe9'><button id=b style='width:200px;height:60px'>web</button><script>"
    "const say=t=>webkit.messageHandlers.hand.postMessage(t);for(const k of ['mousedown','mouseup','click'])b.addEventListener(k,e=>say(k+' '+e.isTrusted+' '+Math.round(e.clientX)+' '+Math.round(e.clientY)));"
    "addEventListener('scroll',()=>say('scroll '+Math.round(scrollY)));say('ready')</script>";

static int app(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    static Hand *hand; hand = [Hand new];
    NSMutableArray *kept = [NSMutableArray array];
    for (int n = 0; n < 2; n++) {
        NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(n ? 760 : 80, 200, 640, 500)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskResizable backing:NSBackingStoreBuffered defer:NO];
        w.releasedWhenClosed = NO; w.title = n ? @"Other" : @"Target";
        NSView *all = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 640, 500)];
        // From the upper edge: 0-120 plain, 120-240 button, 240-360 web, 360-500 scrolling.
        [all addSubview:[[Plain alloc] initWithFrame:NSMakeRect(0, 380, 640, 120)]];
        NSButton *b = [NSButton buttonWithTitle:@"Press" target:hand action:@selector(pressed:)];
        b.frame = NSMakeRect(20, 300, 300, 40); [all addSubview:b];
        WKWebViewConfiguration *c = [WKWebViewConfiguration new]; [c.userContentController addScriptMessageHandler:hand name:@"hand"];
        WKWebView *web = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 140, 640, 120) configuration:c];
        [web loadHTMLString:Page baseURL:nil]; [all addSubview:web];
        NSScrollView *s = [[NSScrollView alloc] initWithFrame:NSMakeRect(0, 0, 640, 140)];
        NSView *tall = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 620, 4000)];
        s.documentView = tall; s.hasVerticalScroller = YES; [tall scrollPoint:NSMakePoint(0, 2000)];
        s.contentView.postsBoundsChangedNotifications = YES;
        [NSNotificationCenter.defaultCenter addObserver:hand selector:@selector(scrolled:) name:NSViewBoundsDidChangeNotification object:s.contentView];
        [all addSubview:s];
        w.contentView = all; [w orderFront:nil]; [kept addObject:w];
        printf("WINDOW %s %ld\n", n ? "other" : "target", (long)w.windowNumber);
    }
    [kept[0] makeKeyAndOrderFront:nil];
    [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseDown | NSEventMaskLeftMouseUp | NSEventMaskScrollWheel handler:^NSEvent *(NSEvent *e) {
        CGPoint g = CGEventGetLocation(e.CGEvent), l = CGEventGetWindowLocation(e.CGEvent);
        printf("EVENT %s window=%ld has=%d in %.0f %.0f screen %.0f %.0f local %.0f %.0f\n", e.type == NSEventTypeLeftMouseDown ? "down" : e.type == NSEventTypeLeftMouseUp ? "up" : "wheel",
               (long)e.windowNumber, e.window != nil, e.locationInWindow.x, e.locationInWindow.y, g.x, g.y, l.x, l.y);
        return e;
    }];
    [NSApp activateIgnoringOtherApps:YES];
    printf("READY\n");
    [NSApp run];
    return (int)kept.count;
}

static CGRect frame_of(uint32_t wid) {
    CGRect r = CGRectZero;
    NSArray *a = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid));
    if (a.count) CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)a[0][(id)kCGWindowBounds], &r);
    return r;
}
// The first ordinary window of a process.
static int list(pid_t pid) {
    for (NSDictionary *w in (NSArray *)CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, 0))) {
        CGRect r; CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)w[(id)kCGWindowBounds], &r);
        if ([w[(id)kCGWindowOwnerPID] intValue] == pid && [w[(id)kCGWindowLayer] intValue] == 0 && r.size.width > 200)
            { printf("%u %.0f %.0f %.0f %.0f\n", [w[(id)kCGWindowNumber] unsignedIntValue], r.origin.x, r.origin.y, r.size.width, r.size.height); return 0; }
    }
    return 1;
}
static BOOL has(NSString *way, NSString *word) { return [[way componentsSeparatedByString:@"+"] containsObject:word]; }
static int post(NSString *way, pid_t pid, uint32_t wid, CGPoint at, double dy) {
    static int64_t number = 100;
    CGRect frame = frame_of(wid);
    CGPoint local = CGPointMake(at.x - frame.origin.x, at.y - frame.origin.y);
    void *sky = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY);
    PostToPid direct = has(way, @"sky") ? (PostToPid)dlsym(sky, "SLEventPostToPid") : CGEventPostToPid;
    if (!direct) { printf("no such function\n"); return 1; }
    CGPoint before = CGEventGetLocation(CFAutorelease(CGEventCreate(NULL)) ? CGEventCreate(NULL) : NULL);
    CGEventSourceRef source = has(way, @"nosource") ? NULL : CGEventSourceCreate(has(way, @"session") ? kCGEventSourceStateCombinedSessionState : kCGEventSourceStatePrivate);
    if (source) CGEventSourceSetLocalEventsSuppressionInterval(source, 0);
    void (^mark)(CGEventRef) = ^(CGEventRef e) {
        CGEventSetFlags(e, has(way, @"command") ? kCGEventFlagMaskCommand : 0);
        CGEventSetIntegerValueField(e, kCGMouseEventWindowUnderMousePointer, wid);
        CGEventSetIntegerValueField(e, kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent, wid);
        if (has(way, @"f51")) CGEventSetIntegerValueField(e, 51, wid);
        if (has(way, @"place")) CGEventSetWindowLocation(e, local);
    };
    CGEventRef (^mouse)(CGEventType, CGPoint) = ^CGEventRef(CGEventType type, CGPoint where) {
        CGEventRef e;
        if (has(way, @"nsevent")) {
            NSEventType t = type == kCGEventLeftMouseDown ? NSEventTypeLeftMouseDown : type == kCGEventLeftMouseUp ? NSEventTypeLeftMouseUp : NSEventTypeMouseMoved;
            NSEvent *n = [NSEvent mouseEventWithType:t location:NSMakePoint(local.x, frame.size.height - local.y) modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
                windowNumber:wid context:nil eventNumber:number clickCount:type == kCGEventMouseMoved ? 0 : 1 pressure:type == kCGEventLeftMouseDown ? 1 : 0];
            e = (CGEventRef)CFRetain(n.CGEvent);
            if (!has(way, @"raw")) { CGEventSetLocation(e, where); mark(e); }
        } else {
            e = CGEventCreateMouseEvent(source, type, where, kCGMouseButtonLeft);
            mark(e);
            if (type != kCGEventMouseMoved) {
                CGEventSetIntegerValueField(e, kCGMouseEventNumber, number);
                CGEventSetIntegerValueField(e, kCGMouseEventButtonNumber, 0);
                CGEventSetIntegerValueField(e, kCGMouseEventClickState, 1);
                CGEventSetDoubleValueField(e, kCGMouseEventPressure, type == kCGEventLeftMouseDown ? 1 : 0);
            }
            if (has(way, @"touch")) CGEventSetIntegerValueField(e, kCGMouseEventSubtype, 3);
        }
        return e;
    };
    void (^send)(CGEventRef) = ^(CGEventRef e) { if (has(way, @"global")) CGEventPost(kCGHIDEventTap, e); else direct(pid, e); };
    if (has(way, @"move")) { send(mouse(kCGEventMouseMoved, at)); usleep(15000); }
    if (has(way, @"primer")) { CGPoint off = CGPointMake(-1, -1); send(mouse(kCGEventLeftMouseDown, off)); send(mouse(kCGEventLeftMouseUp, off)); usleep(15000); number++; }
    if (has(way, @"dump")) {
        // Every field that is set, for an event of each origin.
        void (^show)(const char *, CGEventRef) = ^(const char *name, CGEventRef e) {
            printf("FIELDS %s:", name);
            for (uint32_t f = 0; f < 256; f++) { int64_t v = CGEventGetIntegerValueField(e, f); if (v) printf(" %u=%lld", f, v); }
            CGPoint g = CGEventGetLocation(e), l = CGEventGetWindowLocation(e);
            printf(" | at %.0f %.0f local %.0f %.0f flags %llx\n", g.x, g.y, l.x, l.y, CGEventGetFlags(e));
        };
        NSEvent *n = [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(local.x, frame.size.height - local.y) modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
            windowNumber:wid context:nil eventNumber:7 clickCount:1 pressure:1];
        show("NSEvent down", n.CGEvent);
        show("CGEvent down", CGEventCreateMouseEvent(source, kCGEventLeftMouseDown, at, kCGMouseButtonLeft));
        show("marked down", mouse(kCGEventLeftMouseDown, at));
        CGEventRef w = CGEventCreateScrollWheelEvent2(source, kCGScrollEventUnitPixel, 1, 90, 0, 0);
        show("CGEvent wheel", w); CGEventSetLocation(w, at); mark(w); show("marked wheel", w);
        return 0;
    }
    if (dy != 0) {
        CGEventRef e = CGEventCreateScrollWheelEvent2(source, kCGScrollEventUnitPixel, 1, (int)dy, 0, 0);
        CGEventSetLocation(e, at); mark(e); send(e);
    } else {
        send(mouse(kCGEventLeftMouseDown, at));
        if (has(way, @"pause")) usleep(40000);
        send(mouse(kCGEventLeftMouseUp, at));
    }
    if (has(way, @"global")) { usleep(60000); CGWarpMouseCursorPosition(before); CGAssociateMouseAndMouseCursorPosition(true); }
    usleep(80000);
    CGPoint after = CGEventGetLocation(CGEventCreate(NULL));
    printf("pointer %.0f %.0f -> %.0f %.0f, trusted %d\n", before.x, before.y, after.x, after.y, AXIsProcessTrusted());
    return 0;
}
int main(int c, char **v) {
    @autoreleasepool {
        if (c == 2 && !strcmp(v[1], "app")) return app();
        if (c == 3 && !strcmp(v[1], "list")) return list(atoi(v[2]));
        if (c >= 7 && !strcmp(v[1], "post")) { [NSApplication sharedApplication]; return post(@(v[2]), atoi(v[3]), (uint32_t)atoi(v[4]), CGPointMake(atof(v[5]), atof(v[6])), c > 7 ? atof(v[7]) : 0); }
        return 2;
    }
}
