// Throwaway: one window with a picture that never stands still. It writes down all that reaches it.
#import <Cocoa/Cocoa.h>
#include <sys/time.h>

static FILE *record;

static void tell(NSString *what) {
    struct timeval now;
    gettimeofday(&now, NULL);
    fprintf(record, "%.1f %s\n", now.tv_sec * 1000. + now.tv_usec / 1000., what.UTF8String);
    fflush(record);
}

/// Where it happened, as the screen of the window counts it from the upper left corner.
static NSPoint place(NSEvent *event) {
    NSPoint at = [event.window convertPointToScreen:event.locationInWindow];
    NSRect screen = event.window.screen.frame;
    return NSMakePoint(at.x - screen.origin.x, screen.origin.y + screen.size.height - at.y);
}

@interface Moving : NSView
@property NSUInteger step;
@property NSUInteger drawn;
@property BOOL still;
@property NSArray *film;
@end
@implementation Moving
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (void)updateTrackingAreas {
    [super updateTrackingAreas];
    for (NSTrackingArea *area in self.trackingAreas) [self removeTrackingArea:area];
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect
        options:NSTrackingMouseMoved | NSTrackingActiveAlways | NSTrackingInVisibleRect owner:self userInfo:nil]];
}
- (void)drawRect:(NSRect)dirty {
    self.drawn++;
    CGFloat w = self.bounds.size.width, h = self.bounds.size.height;
    [[NSColor colorWithSRGBRed:0.93 green:0.95 blue:0.9 alpha:1] setFill];
    NSRectFill(dirty);
    for (int x = 0; x * 40 < w; x++) {
        [[NSColor colorWithSRGBRed:0.2 + 0.7 * x * 40 / w green:0.4 blue:0.7 alpha:1] setFill];
        NSRectFill(NSMakeRect(x * 40, h - 60, 30, 30));
    }
    // Once in a second the film is away for a moment. That tells how late the pictures are.
    if (!self.still && self.step % 60 >= 5) {
        NSGraphicsContext.currentContext.imageInterpolation = NSImageInterpolationNone;
        [(NSBitmapImageRep *)self.film[self.step % self.film.count] drawInRect:NSMakeRect(0, 200, 480, 272)];
    }
    [NSColor.blueColor setFill];
    NSRectFill(NSMakeRect((self.step * 5) % 520, 20, 120, 80));
    [[NSString stringWithFormat:@"%lu", self.step] drawAtPoint:NSMakePoint(30, 120)
        withAttributes:@{ NSFontAttributeName: [NSFont systemFontOfSize:40], NSForegroundColorAttributeName: NSColor.blackColor }];
}
/// Everything that moves is in here.
- (void)turn { [self setNeedsDisplayInRect:NSMakeRect(0, 0, 640, 480)]; }
/// Pictures that have nothing in common. Their coarse grain keeps the video of them as large as that of a
/// common film.
- (void)shoot {
    NSMutableArray *film = [NSMutableArray new];
    for (int n = 0; n < 6; n++) {
        NSBitmapImageRep *noise = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL pixelsWide:60 pixelsHigh:34
            bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bytesPerRow:240 bitsPerPixel:32];
        arc4random_buf(noise.bitmapData, 240 * 34);
        for (int at = 3; at < 240 * 34; at += 4) noise.bitmapData[at] = 255;
        [film addObject:noise];
    }
    self.film = film;
}
- (void)mouseMoved:(NSEvent *)event {
    static NSTimeInterval last;
    if (event.timestamp - last < 0.1) return;
    last = event.timestamp;
    NSPoint at = place(event);
    tell([NSString stringWithFormat:@"move %.0f %.0f", at.x, at.y]);
}
- (void)mouseDragged:(NSEvent *)event { [self mouseMoved:event]; }
- (void)mouseDown:(NSEvent *)event {
    NSPoint at = place(event);
    tell([NSString stringWithFormat:@"down %.0f %.0f", at.x, at.y]);
}
- (void)mouseUp:(NSEvent *)event {
    NSPoint at = place(event);
    tell([NSString stringWithFormat:@"up %.0f %.0f", at.x, at.y]);
}
- (void)keyDown:(NSEvent *)event {
    tell([NSString stringWithFormat:@"%@ %@", event.isARepeat ? @"repeat" : @"key", event.charactersIgnoringModifiers]);
}
- (void)keyUp:(NSEvent *)event { tell([NSString stringWithFormat:@"keyup %@", event.charactersIgnoringModifiers]); }
@end

@interface Stage : NSObject <NSApplicationDelegate>
@property NSWindow *window;
@property NSTimer *timer;
@property NSString *place;
@property dispatch_source_t called;
@property dispatch_source_t held;
@property dispatch_source_t asked;
@end
@implementation Stage
- (void)look {
    NSScreen *screen = self.window.screen;
    NSRect f = self.window.frame, s = screen.frame;
    NSString *place = [NSString stringWithFormat:@"window %@ %.0f %.0f %.0f %.0f of %lu screens",
        !screen ? @"nowhere" : screen == NSScreen.screens.firstObject ? @"main" : @"other",
        f.origin.x - s.origin.x, s.origin.y + s.size.height - NSMaxY(f), f.size.width, f.size.height, NSScreen.screens.count];
    if ([place isEqual:self.place]) return;
    self.place = place;
    tell(place);
}
- (void)applicationDidBecomeActive:(NSNotification *)note { tell(@"active"); }
- (void)applicationDidResignActive:(NSNotification *)note { tell(@"inactive"); }
/// Who takes the keys and the clicks, and what is on the screens, from the front to the back.
- (void)survey {
    CGEventRef now = CGEventCreate(NULL);
    CGPoint at = CGEventGetLocation(now);
    CFRelease(now);
    NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
    tell([NSString stringWithFormat:@"in front is %@ (%d); this window has number %ld, active %d, key %d, seen %d, on the active space %d; pointer at %.0f %.0f",
        front.localizedName, front.processIdentifier, (long)self.window.windowNumber, NSApp.isActive, self.window.isKeyWindow,
        (self.window.occlusionState & NSWindowOcclusionStateVisible) != 0, self.window.isOnActiveSpace, at.x, at.y]);
    NSArray *all = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
    for (NSUInteger n = 0; n < all.count; n++) {
        NSDictionary *one = all[n];
        CGRect place;
        if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)one[(id)kCGWindowBounds], &place)) continue;
        BOOL under = CGRectContainsPoint(place, at);
        if (!under && n >= 12) continue;
        tell([NSString stringWithFormat:@"%@ %lu: %@ (%@), window %@, layer %@, alpha %@, at %.0f %.0f size %.0f %.0f",
            under ? @"under the pointer" : @"on screen", (unsigned long)n, one[(id)kCGWindowOwnerName], one[(id)kCGWindowOwnerPID],
            one[(id)kCGWindowNumber], one[(id)kCGWindowLayer], one[(id)kCGWindowAlpha],
            place.origin.x, place.origin.y, place.size.width, place.size.height]);
    }
}
/// What the person does: puts the window on the new screen.
- (void)cross {
    for (NSScreen *screen in NSScreen.screens) {
        if (screen == NSScreen.screens.firstObject) continue;
        NSRect s = screen.frame;
        [self.window setFrame:NSMakeRect(s.origin.x + 60, s.origin.y + 40, s.size.width - 120, s.size.height - 90) display:YES];
        [self.window makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
        tell(@"crossed");
        [self look];
        return;
    }
    tell(@"no other screen");
}
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    self.window = [[NSWindow alloc] initWithContentRect:NSMakeRect(100, 100, 900, 500)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable
        backing:NSBackingStoreBuffered defer:NO];
    self.window.title = @"Stage";
    self.window.releasedWhenClosed = NO;
    Moving *picture = [[Moving alloc] initWithFrame:NSMakeRect(0, 0, 900, 500)];
    [picture shoot];
    self.window.contentView = picture;
    [self.window makeKeyAndOrderFront:nil];
    [self.window makeFirstResponder:picture];
    [NSApp activateIgnoringOtherApps:YES];
    tell([NSString stringWithFormat:@"pid %d", getpid()]);
    [self look];
    __weak Stage *weak = self;
    self.timer = [NSTimer scheduledTimerWithTimeInterval:1. / 60 repeats:YES block:^(NSTimer *timer) {
        if (!picture.still && ++picture.step % 60 == 0) {
            // With it goes how often the window was drawn since the last one.
            tell([NSString stringWithFormat:@"flash %lu", (unsigned long)picture.drawn]);
            picture.drawn = 0;
        }
        if (!picture.still) [picture turn];
        static int turn;
        if (++turn % 3 == 0) [weak look];
    }];
    signal(SIGUSR1, SIG_IGN);
    self.called = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGUSR1, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(self.called, ^{ [weak cross]; });
    dispatch_resume(self.called);
    // The picture stops, or goes on again.
    signal(SIGUSR2, SIG_IGN);
    self.held = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGUSR2, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(self.held, ^{
        picture.still = !picture.still;
        picture.needsDisplay = YES;
        tell(picture.still ? @"stands still" : @"moves again");
    });
    dispatch_resume(self.held);
    signal(SIGINFO, SIG_IGN);
    self.asked = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGINFO, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(self.asked, ^{ [weak survey]; });
    dispatch_resume(self.asked);
}
@end

int main(int count, const char **words) {
    @autoreleasepool {
        if (count < 2 || !(record = fopen(words[1], "a"))) return 1;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        NSMenu *bar = [NSMenu new];
        NSMenuItem *first = [NSMenuItem new];
        [bar addItem:first];
        first.submenu = [NSMenu new];
        [first.submenu addItemWithTitle:@"Quit" action:@selector(terminate:) keyEquivalent:@"q"];
        NSApp.mainMenu = bar;
        // Without this a machine in a hurry slows the picture of a covered window down.
        id busy = [NSProcessInfo.processInfo beginActivityWithOptions:NSActivityUserInitiated reason:@"a moving picture"];
        static Stage *stage;
        stage = [Stage new];
        NSApp.delegate = stage;
        [NSApp run];
        [NSProcessInfo.processInfo endActivity:busy];
    }
    return 0;
}
