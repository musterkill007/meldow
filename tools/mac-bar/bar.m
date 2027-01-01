// Throwaway: a window like the viewer's goes into full screen on a real Mac and out again, as it is and with a
// repair, while the pointer goes to the top edge. What covers the picture there, and who gets the clicks?
#import <Cocoa/Cocoa.h>
#import <math.h>
#import <unistd.h>

typedef NS_ENUM(NSInteger, Repair) {
    AsItIs,
    /// The window that macOS puts the title bar into can neither be seen nor clicked.
    ClearWindow,
    /// The rest is for comparison.
    HiddenView,
    NoTitle,
    NoMenuBar,
    /// The window with the title bar shows nothing and lets clicks through.
    EmptyWindow,
    /// Its alpha goes back to nothing whenever macOS shows it.
    KeptClear,
};
static NSString *const repairs[] = { @"as it is", @"clear window", @"hidden view", @"no title", @"no menu bar", @"empty window", @"kept clear" };

static FILE *toHand, *fromHand, *out;

static void pause_ms(int ms) { usleep((useconds_t)ms * 1000); }
static void on_main(dispatch_block_t block) { dispatch_sync(dispatch_get_main_queue(), block); }

static void say(NSString *line) {
    fprintf(out, "%s\n", line.UTF8String);
    fflush(out);
}

static void found(NSString *what, NSDictionary *value) {
    NSData *json = [NSJSONSerialization dataWithJSONObject:@{ @"what": what, @"found": value } options:NSJSONWritingSortedKeys error:nil];
    say([[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding]);
}

/// Sends one line to the other program and gives its answer.
static NSString *hand(NSString *line) {
    fprintf(toHand, "%s\n", line.UTF8String);
    fflush(toHand);
    char reply[256] = "";
    if (!fgets(reply, sizeof reply, fromHand)) {
        say(@"   the hand is gone");
        _exit(1);
    }
    return [@(reply) stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
}
static void go(const char *what, CGFloat x, CGFloat y, int push) { hand([NSString stringWithFormat:@"%s %.1f %.1f %d", what, x, y, push]); }

static NSArray *four(CGRect r) { return @[ @(round(r.origin.x)), @(round(r.origin.y)), @(round(r.size.width)), @(round(r.size.height)) ]; }

/// AppKit counts from the lower left corner, everything else here from the upper left one. Main thread only.
static CGRect flipped(NSRect r) {
    CGFloat height = NSScreen.screens.firstObject.frame.size.height;
    return CGRectMake(r.origin.x, height - NSMaxY(r), r.size.width, r.size.height);
}

@interface PictureView : NSView
@property int presses;
@end
@implementation PictureView
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (BOOL)mouseDownCanMoveWindow { return NO; }
- (void)mouseDown:(NSEvent *)event { self.presses++; }
- (void)drawRect:(NSRect)dirty {
    CGFloat w = self.bounds.size.width, h = self.bounds.size.height;
    for (int y = 0; y * 20 < h; y++) {
        for (int x = 0; x * 20 < w; x++) {
            [[NSColor colorWithSRGBRed:0.5 + 0.3 * ((x + y) & 1) green:0.8 blue:0.6 + 0.3 * y * 20 / h alpha:1] setFill];
            NSRectFill(NSMakeRect(x * 20, y * 20, 20, 20));
        }
    }
    [NSColor.redColor setFill];
    NSFrameRectWithWidth(self.bounds, 2);
}
@end

@interface Bar : NSObject <NSApplicationDelegate, NSWindowDelegate>
@property NSWindow *window;
@property PictureView *picture;
@property NSString *kind;
@property Repair repair;
@property int rounds;
@property BOOL kept;
@property int entered, left, refused, closes;
@property NSMenuItem *item;
@property NSWindow *watched;
@property int resets;
@end

static Bar *bar;
static void trial(void);

@implementation Bar
/// As Tao and the viewer make it. "display" is the extended display today: its content reaches under the title bar.
/// "single" is what a window of the other computer has, "clear" the same before the viewer makes the bar opaque again.
- (void)makeWindow {
    NSWindowStyleMask mask = NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable | NSWindowStyleMaskTitled;
    if ([self.kind isEqual:@"display"]) mask |= NSWindowStyleMaskFullSizeContentView;
    NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 900, 560) styleMask:mask backing:NSBackingStoreBuffered defer:NO];
    w.releasedWhenClosed = NO;
    w.title = [@"Trial " stringByAppendingString:self.kind];
    w.acceptsMouseMovedEvents = YES;
    w.titlebarAppearsTransparent = [self.kind isEqual:@"clear"];
    w.tabbingMode = NSWindowTabbingModeDisallowed;
    self.picture = [[PictureView alloc] initWithFrame:NSMakeRect(0, 0, 900, 560)];
    w.contentView = self.picture;
    w.delegate = self;
    [w center];
    self.window = w;
    [w makeKeyAndOrderFront:nil];
}

/// The product's menu enables its items itself, and it does not tell AppKit which menu is the one for windows.
- (void)makeMenu {
    NSMenu *all = [NSMenu new];
    for (NSString *title in @[ @"Trial", @"Window" ]) {
        NSMenuItem *top = [[NSMenuItem alloc] initWithTitle:title action:nil keyEquivalent:@""];
        top.submenu = [[NSMenu alloc] initWithTitle:title];
        top.submenu.autoenablesItems = NO;
        [all addItem:top];
    }
    [all.itemArray[0].submenu addItemWithTitle:@"Quit" action:@selector(terminate:) keyEquivalent:@"q"];
    [all.itemArray[1].submenu addItemWithTitle:@"Minimize" action:@selector(performMiniaturize:) keyEquivalent:@"m"];
    if (self.repair != AsItIs) {
        self.item = [all.itemArray[1].submenu addItemWithTitle:@"Our own words" action:@selector(toggleFullScreen:) keyEquivalent:@"f"];
        self.item.keyEquivalentModifierMask = NSEventModifierFlagControl | NSEventModifierFlagCommand;
    }
    NSApp.mainMenu = all;
}
- (NSArray *)menuTitles {
    NSMutableArray *titles = [NSMutableArray array];
    for (NSMenuItem *top in NSApp.mainMenu.itemArray) {
        NSMutableArray *entries = [NSMutableArray arrayWithObject:[@"menu " stringByAppendingString:top.title]];
        for (NSMenuItem *entry in top.submenu.itemArray) [entries addObject:entry.title];
        [titles addObject:entries];
    }
    return titles;
}

- (void)applicationDidFinishLaunching:(NSNotification *)note {
    [self makeWindow];
    [NSApp activateIgnoringOtherApps:YES];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 1500 * NSEC_PER_MSEC), dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        trial();
        _exit(0);
    });
}

- (NSButton *)button:(NSWindowButton)which { return [self.window standardWindowButton:which]; }

/// What the viewer would do once it is in full screen, and again whenever the window comes into view.
- (void)repairNow {
    if (!(self.window.styleMask & NSWindowStyleMaskFullScreen)) return;
    NSButton *close = [self button:NSWindowCloseButton];
    NSWindow *holder = close.window;
    switch (self.repair) {
    case ClearWindow:
        if (holder && holder != self.window) {
            holder.alphaValue = 0;
            holder.ignoresMouseEvents = YES;
        }
        break;
    case HiddenView:
        close.superview.superview.hidden = YES;
        break;
    case NoTitle:
        self.window.styleMask &= ~NSWindowStyleMaskTitled;
        break;
    case EmptyWindow:
        if (holder && holder != self.window) {
            holder.contentView.hidden = YES;
            holder.opaque = NO;
            holder.backgroundColor = NSColor.clearColor;
            holder.hasShadow = NO;
            holder.ignoresMouseEvents = YES;
        }
        break;
    case KeptClear:
        if (holder && holder != self.window && self.watched != holder) {
            [self unwatch];
            self.watched = holder;
            [holder addObserver:self forKeyPath:@"alphaValue" options:0 context:NULL];
            holder.alphaValue = 0;
            holder.ignoresMouseEvents = YES;
        }
        break;
    default:
        break;
    }
}

- (void)unwatch {
    [self.watched removeObserver:self forKeyPath:@"alphaValue"];
    self.watched = nil;
}
- (void)observeValueForKeyPath:(NSString *)path ofObject:(id)object change:(NSDictionary *)change context:(void *)context {
    NSWindow *holder = object;
    if (holder.alphaValue == 0) return;
    self.resets++;
    holder.alphaValue = 0;
}

- (NSDictionary *)state {
    NSButton *close = [self button:NSWindowCloseButton];
    NSWindow *holder = close.window;
    NSView *box = close.superview.superview;
    NSMutableDictionary *s = [NSMutableDictionary dictionary];
    s[@"full"] = @((self.window.styleMask & NSWindowStyleMaskFullScreen) != 0);
    s[@"mask"] = @(self.window.styleMask);
    s[@"frame"] = four(flipped(self.window.frame));
    s[@"picture"] = four(flipped([self.window convertRectToScreen:[self.picture convertRect:self.picture.bounds toView:nil]]));
    s[@"key"] = @(self.window.keyWindow);
    s[@"in_view"] = @((self.window.occlusionState & NSWindowOcclusionStateVisible) != 0);
    s[@"on_active_space"] = @(self.window.onActiveSpace);
    s[@"options"] = @(NSApp.currentSystemPresentationOptions);
    if (self.item) s[@"item"] = self.item.title;
    s[@"resets"] = @(self.resets);
    if (holder) s[@"title_bar_in"] = @{ @"class": NSStringFromClass(holder.class), @"own": @(holder == self.window), @"number": @(holder.windowNumber),
        @"alpha": @(holder.alphaValue), @"passes": @(holder.ignoresMouseEvents), @"visible": @(holder.visible), @"frame": four(flipped(holder.frame)) };
    if (box) s[@"box"] = @{ @"class": NSStringFromClass(box.class), @"hidden": @(box.hiddenOrHasHiddenAncestor), @"alpha": @(box.alphaValue), @"height": @(box.frame.size.height) };
    return s;
}

- (void)windowDidEnterFullScreen:(NSNotification *)note {
    found(@"at the moment it is in full screen, before the repair", [self state]);
    [self repairNow];
    self.entered++;
}
- (void)windowDidChangeOcclusionState:(NSNotification *)note { [self repairNow]; }
- (void)windowWillExitFullScreen:(NSNotification *)note {
    if (self.repair == NoTitle) self.window.styleMask |= NSWindowStyleMaskTitled;
    if (self.repair == HiddenView) [self button:NSWindowCloseButton].superview.superview.hidden = NO;
    if (self.repair == KeptClear) [self unwatch];
    if (self.repair == EmptyWindow) {
        NSWindow *holder = [self button:NSWindowCloseButton].window;
        if (holder && holder != self.window) holder.contentView.hidden = NO;
    }
}
- (void)windowDidExitFullScreen:(NSNotification *)note {
    found(@"at the moment it is out of full screen", [self state]);
    self.left++;
}
- (void)windowDidFailToEnterFullScreen:(NSWindow *)window { self.refused++; }
- (void)windowDidFailToExitFullScreen:(NSWindow *)window { self.refused++; }
- (NSApplicationPresentationOptions)window:(NSWindow *)window willUseFullScreenPresentationOptions:(NSApplicationPresentationOptions)proposed {
    if (self.repair != NoMenuBar) return proposed;
    return NSApplicationPresentationFullScreen | NSApplicationPresentationHideDock | NSApplicationPresentationHideMenuBar;
}
- (BOOL)windowShouldClose:(NSWindow *)sender {
    self.closes++;
    return NO;
}
@end

// ---- From here on, everything runs beside the main thread.

static NSDictionary *state(void) {
    __block NSDictionary *s = nil;
    on_main(^{ s = [bar state]; });
    return s;
}
static CGRect frame(void) {
    __block CGRect f;
    on_main(^{ f = flipped(bar.window.frame); });
    return f;
}
static int number(int (^of)(void)) {
    __block int n = 0;
    on_main(^{ n = of(); });
    return n;
}
static BOOL more_than(int before, int ms, int (^of)(void)) {
    for (int waited = 0; waited < ms; waited += 50) {
        if (number(of) > before) return YES;
        pause_ms(50);
    }
    return NO;
}
static CGPoint middle_of(NSWindowButton which) {
    __block CGRect r = CGRectZero;
    on_main(^{
        NSButton *b = [bar button:which];
        if (b) r = flipped([b.window convertRectToScreen:[b convertRect:b.bounds toView:nil]]);
    });
    return CGPointMake(CGRectGetMidX(r), CGRectGetMidY(r));
}

/// What lies over the window, from the front.
static NSArray<NSDictionary *> *above(void) {
    __block CGWindowID own = 0;
    __block CGRect at = CGRectZero;
    on_main(^{
        own = (CGWindowID)bar.window.windowNumber;
        at = flipped(bar.window.frame);
    });
    NSArray *all = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
    NSMutableArray *list = [NSMutableArray array];
    for (NSDictionary *w in all) {
        CGRect r = CGRectNull;
        if ([w[(id)kCGWindowNumber] unsignedIntValue] == own) return list;
        NSDictionary *bounds = w[(id)kCGWindowBounds];
        if (!bounds || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &r) || !CGRectIntersectsRect(r, at)) continue;
        [list addObject:@{ @"owner": w[(id)kCGWindowOwnerName] ?: @"", @"ours": @([w[(id)kCGWindowOwnerPID] intValue] == getpid()),
            @"number": w[(id)kCGWindowNumber] ?: @0, @"layer": w[(id)kCGWindowLayer] ?: @0, @"alpha": w[(id)kCGWindowAlpha] ?: @1, @"frame": four(r) }];
    }
    [list addObject:@{ @"owner": @"the window itself is not on the screen", @"ours": @NO, @"alpha": @0, @"frame": four(at) }];
    return list;
}
/// Something of our own that a person sees over the picture.
static BOOL covered(NSArray<NSDictionary *> *windows) {
    for (NSDictionary *w in windows) if ([w[@"ours"] boolValue] && [w[@"alpha"] doubleValue] > 0.01) return YES;
    return NO;
}

/// One click: what lies there for macOS, and whether the picture got it.
static NSDictionary *press(CGFloat x, CGFloat y) {
    go("move", x, y, 0);
    pause_ms(120);
    __block NSInteger hit = 0, own = 0, title = 0;
    on_main(^{
        CGFloat height = NSScreen.screens.firstObject.frame.size.height;
        hit = [NSWindow windowNumberAtPoint:NSMakePoint(x, height - y) belowWindowWithWindowNumber:0];
        own = bar.window.windowNumber;
        title = [bar button:NSWindowCloseButton].window.windowNumber;
    });
    int before = number(^{ return bar.picture.presses; });
    go("down", x, y, 0);
    pause_ms(60);
    go("up", x, y, 0);
    pause_ms(250);
    int after = number(^{ return bar.picture.presses; });
    NSString *on = hit == own ? @"the picture's window" : hit == title ? @"the title bar" : [NSString stringWithFormat:@"window %ld", (long)hit];
    return @{ @"y": @(y), @"on": on, @"got": @(after > before) };
}

/// As a hand does it: up from the picture, against the edge, and there for a moment.
static void to_the_top(CGFloat x) {
    for (CGFloat y = 200; y > 0; y -= 10) {
        go("move", x, y, -10);
        pause_ms(12);
    }
    for (int n = 0; n < 25; n++) {
        go("move", x + (n & 1), 0, -4);
        pause_ms(30);
    }
    pause_ms(700);
}

static void at_the_top(NSString *when, NSString *name) {
    BOOL as_it_is = bar.repair == AsItIs;
    CGRect f = frame();
    CGFloat x = CGRectGetMinX(f) + f.size.width * 0.55, half = CGRectGetMidY(f);
    NSArray<NSNumber *> *rows = @[ @5, @20, @40 ];
    go("move", x, half, 0);
    pause_ms(1200);
    found([when stringByAppendingString:@", the pointer in the middle"], @{ @"now": state(), @"above": above() });
    to_the_top(x);
    NSArray *over = above();
    NSDictionary *now = state();
    hand([NSString stringWithFormat:@"shot %@-top 0 0 1300 160", name]);
    // The picture is green and has nothing white or grey.
    NSString *color = hand([NSString stringWithFormat:@"color %.1f 45", x + 60]);
    int red = 0, green = 0, blue = 0;
    sscanf(color.UTF8String, "%d %d %d", &red, &green, &blue);
    BOOL bar_seen = green - blue < 15;
    NSMutableArray *clicks = [NSMutableArray array];
    for (NSNumber *y in rows) {
        to_the_top(x);
        [clicks addObject:press(x, y.doubleValue)];
    }
    BOOL got = [clicks.lastObject[@"got"] boolValue], over_it = bar_seen;
    found([when stringByAppendingString:@", the pointer at the top"], @{ @"right": @(as_it_is ? over_it && !got : !over_it && got),
        @"covered": @(over_it), @"listed": @(covered(over)), @"color": color, @"clicks": clicks, @"above": over, @"now": now });
    go("move", x, half, 0);
    pause_ms(1500);
    NSArray *later = above();
    NSMutableArray *straight = [NSMutableArray array];
    BOOL all = YES;
    for (NSNumber *y in rows) {
        go("move", x, half, 0);
        pause_ms(400);
        NSDictionary *click = press(x, y.doubleValue);
        [straight addObject:click];
        all = all && [click[@"got"] boolValue];
    }
    found([when stringByAppendingString:@", the pointer away again"], @{ @"right": @(all), @"clicks_without_the_edge": straight, @"above": later });
    go("move", x, half, 0);
    pause_ms(500);
}

static BOOL enter(NSString *when, BOOL by_button) {
    int before = number(^{ return bar.entered; });
    if (by_button) {
        CGPoint green = middle_of(NSWindowZoomButton);
        go("move", green.x, green.y, 0);
        pause_ms(80);
        go("down", green.x, green.y, 0);
        pause_ms(60);
        go("up", green.x, green.y, 0);
    } else {
        on_main(^{ [bar.window toggleFullScreen:nil]; });
    }
    BOOL inside = more_than(before, 12000, ^{ return bar.entered; });
    pause_ms(1200);
    found([when stringByAppendingString:by_button ? @", in by the green button" : @", in"], @{ @"right": @(inside), @"refused": @(number(^{ return bar.refused; })), @"now": state() });
    return inside;
}

static BOOL leave(NSString *when, NSString *name, BOOL by_key, NSUInteger mask) {
    int before = number(^{ return bar.left; });
    if (by_key) hand([NSString stringWithFormat:@"key 3 %llu", (unsigned long long)(kCGEventFlagMaskControl | kCGEventFlagMaskCommand)]);
    else on_main(^{ [bar.window toggleFullScreen:nil]; });
    BOOL gone = more_than(before, 12000, ^{ return bar.left; });
    pause_ms(1200);
    NSDictionary *now = state();
    CGRect f = frame();
    go("move", CGRectGetMidX(f), CGRectGetMidY(f), 0);
    pause_ms(300);
    hand([NSString stringWithFormat:@"shot %@-back %.0f %.0f %.0f 120", name, fmax(0, f.origin.x - 10), fmax(0, f.origin.y - 10), f.size.width + 20]);
    // Seen: the close button of the window in front is red.
    CGPoint red = middle_of(NSWindowCloseButton);
    NSString *color = hand([NSString stringWithFormat:@"color %.1f %.1f", red.x, red.y]);
    int r = 0, g = 0, b = 0;
    sscanf(color.UTF8String, "%d %d %d", &r, &g, &b);
    BOOL seen = r > 180 && g < 150 && b < 150;
    // Clicked: that button, and a pull at the bar.
    int closes = number(^{ return bar.closes; });
    go("move", red.x, red.y, 0);
    pause_ms(80);
    go("down", red.x, red.y, 0);
    pause_ms(60);
    go("up", red.x, red.y, 0);
    BOOL clicked = more_than(closes, 1500, ^{ return bar.closes; });
    CGFloat x = f.origin.x + f.size.width * 0.75, y = f.origin.y + 12;
    go("move", x, y, 0);
    pause_ms(80);
    go("down", x, y, 0);
    for (int n = 1; n <= 10; n++) {
        go("drag", x + 6 * n, y + 4 * n, 0);
        pause_ms(25);
    }
    go("up", x + 60, y + 40, 0);
    pause_ms(500);
    CGRect moved = frame();
    BOOL pulled = fabs(moved.origin.x - f.origin.x) > 20 && fabs(moved.origin.y - f.origin.y) > 10;
    BOOL own = [now[@"title_bar_in"][@"own"] boolValue] && [now[@"title_bar_in"][@"alpha"] doubleValue] > 0.99 && ![now[@"title_bar_in"][@"passes"] boolValue];
    BOOL style = [now[@"mask"] unsignedIntegerValue] == mask;
    found([when stringByAppendingString:by_key ? @", out by the menu's key" : @", out"], @{ @"right": @(gone && own && seen && clicked && pulled && style),
        @"title_bar_is_back": @(own), @"seen": @(seen), @"color": color, @"close_button_works": @(clicked), @"can_be_pulled": @(pulled), @"same_style": @(style),
        @"moved_to": four(moved), @"now": now });
    return gone;
}

static void open_with(NSArray<NSString *> *arguments) {
    NSTask *task = [NSTask new];
    task.executableURL = [NSURL fileURLWithPath:@"/usr/bin/open"];
    task.arguments = arguments;
    if ([task launchAndReturnError:nil]) [task waitUntilExit];
    pause_ms(3000);
}

static void trial(void) {
    __block NSArray *menus = nil;
    on_main(^{ menus = [bar menuTitles]; });
    NSDictionary *first = state();
    found([bar.kind stringByAppendingString:@" at the start"], @{ @"menus": menus, @"now": first });
    NSUInteger mask = [first[@"mask"] unsignedIntegerValue];
    for (int round = 1; round <= bar.rounds; round++) {
        NSString *when = [NSString stringWithFormat:@"%@, %@%@, round %d", bar.kind, repairs[bar.repair], bar.kept ? @", the menu bar stays" : @"", round];
        NSString *name = [NSString stringWithFormat:@"%@-%ld%@-%d", bar.kind, (long)bar.repair, bar.kept ? @"-kept" : @"", round];
        if (!enter(when, round > 1)) return;
        on_main(^{ menus = [bar menuTitles]; });
        found([when stringByAppendingString:@", the menus"], @{ @"menus": menus });
        at_the_top(when, name);
        if (round > 1) {
            open_with(@[ @"/usr/share" ]);
            BOOL away = ![state()[@"on_active_space"] boolValue];
            open_with(@[ NSBundle.mainBundle.bundlePath ]);
            found([when stringByAppendingString:@", on another Space and back"], @{ @"right": @(away && [state()[@"on_active_space"] boolValue]) });
            at_the_top([when stringByAppendingString:@", after another Space"], [name stringByAppendingString:@"-space"]);
        }
        if (!leave(when, name, round > 1, mask)) return;
    }
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc < 6) return 2;
        NSString *folder = @(argv[1]);
        out = fopen([folder stringByAppendingPathComponent:@"said"].fileSystemRepresentation, "a");
        // The other side opens both in the same order.
        toHand = fopen([folder stringByAppendingPathComponent:@"in"].fileSystemRepresentation, "w");
        fromHand = fopen([folder stringByAppendingPathComponent:@"out"].fileSystemRepresentation, "r");
        if (!out || !toHand || !fromHand) return 2;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        bar = [Bar new];
        bar.kind = @(argv[2]);
        bar.repair = (Repair)atoi(argv[3]);
        bar.rounds = atoi(argv[4]);
        bar.kept = atoi(argv[5]) != 0;
        [bar makeMenu];
        NSApp.delegate = bar;
        if (bar.kept) {
            [[NSDistributedNotificationCenter defaultCenter] postNotificationName:@"AppleInterfaceMenuBarHidingChangedNotification"
                                                                           object:nil userInfo:nil deliverImmediately:YES];
        }
        [NSApp run];
    }
    return 0;
}
