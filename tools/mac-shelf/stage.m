// Throwaway: a small application whose windows open menus, lists, sheets and questions.
#import <Cocoa/Cocoa.h>

@interface StagePattern : NSView
@property NSUInteger step;
@property BOOL moves;
@end
@implementation StagePattern
- (BOOL)isFlipped { return YES; }
- (void)drawRect:(NSRect)dirty {
    CGFloat w = self.bounds.size.width, h = self.bounds.size.height;
    for (int y = 0; y * 20 < h; y++) {
        for (int x = 0; x * 20 < w; x++) {
            [[NSColor colorWithSRGBRed:0.75 + 0.25 * ((x + y) & 1) green:0.75 + 0.2 * x * 20 / w blue:0.75 + 0.2 * y * 20 / h alpha:1] setFill];
            NSRectFill(NSMakeRect(x * 20, y * 20, 20, 20));
        }
    }
    [NSColor.redColor setFill];
    NSFrameRectWithWidth(self.bounds, 2);
    if (!self.moves) return;
    [NSColor.blueColor setFill];
    NSRectFill(NSMakeRect(240 + (self.step * 3) % 120, h - 40, 30, 30));
}
@end

@interface Stage : NSObject <NSApplicationDelegate>
@property NSMutableArray<NSWindow *> *windows;
@property NSPopover *popover;
@property NSTimer *timer;
@property int fresh;
@end

static NSButton *button(NSString *title, id target, SEL action, CGFloat x, CGFloat y) {
    NSButton *b = [NSButton buttonWithTitle:title target:target action:action];
    b.frame = NSMakeRect(x, y, 92, 30);
    b.toolTip = [NSString stringWithFormat:@"What the button %@ does, in one long line of help that reaches far to the right", title];
    return b;
}

@implementation Stage
- (NSWindow *)window:(NSString *)title at:(NSPoint)at size:(NSSize)size {
    NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(at.x, at.y, size.width, size.height)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable
        backing:NSBackingStoreBuffered defer:NO];
    w.title = title;
    w.releasedWhenClosed = NO;
    w.contentView = [[StagePattern alloc] initWithFrame:NSMakeRect(0, 0, size.width, size.height)];
    [self.windows addObject:w];
    return w;
}
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    [NSNotificationCenter.defaultCenter addObserverForName:NSWindowDidChangeOcclusionStateNotification object:nil queue:nil usingBlock:^(NSNotification *n) {
        NSWindow *w = n.object;
        FILE *file = fopen("/tmp/stage-sight.txt", "a");
        if (file) { fprintf(file, "%s %s\n", w.title.UTF8String, w.occlusionState & NSWindowOcclusionStateVisible ? "in sight" : "out of sight"); fclose(file); }
    }];
    self.windows = [NSMutableArray array];
    NSWindow *beta = [self window:@"Beta" at:NSMakePoint(420, 300) size:NSMakeSize(420, 300)];
    [beta orderFront:nil];
    NSWindow *alpha = [self window:@"Alpha" at:NSMakePoint(80, 200) size:NSMakeSize(640, 412)];
    NSView *all = alpha.contentView;
    NSArray *names = @[ @"Sheet", @"Wide", @"Alert", @"Popover", @"Panel", @"Fresh" ];
    for (NSUInteger n = 0; n < names.count; n++)
        [all addSubview:button(names[n], self, NSSelectorFromString([[names[n] lowercaseString] stringByAppendingString:@"Now:"]), 12 + 100 * n, 10)];
    [all addSubview:button(@"Open", self, @selector(openNow:), 12, 46)];
    [all addSubview:button(@"Moves", self, @selector(movesNow:), 112, 46)];
    [all addSubview:button(@"Vanish", self, @selector(vanishNow:), 212, 46)];
    [all addSubview:button(@"Fade", self, @selector(fadeNow:), 312, 46)];
    [all addSubview:button(@"Show", self, @selector(showNow:), 412, 46)];
    [all addSubview:button(@"Child", self, @selector(childNow:), 512, 46)];
    NSScrollView *scroll = [[NSScrollView alloc] initWithFrame:NSMakeRect(20, 90, 600, 230)];
    NSTextView *text = [[NSTextView alloc] initWithFrame:NSMakeRect(0, 0, 600, 230)];
    text.string = [@"" stringByPaddingToLength:900 withString:@"Some words of a text. " startingAtIndex:0];
    text.accessibilityLabel = @"Text";
    scroll.documentView = text;
    scroll.borderType = NSBezelBorder;
    [all addSubview:scroll];
    NSComboBox *combo = [[NSComboBox alloc] initWithFrame:NSMakeRect(20, 372, 200, 26)];
    NSPopUpButton *list = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(420, 372, 200, 26) pullsDown:NO];
    for (int n = 1; n <= 24; n++) {
        [combo addItemWithObjectValue:[NSString stringWithFormat:@"Choice %d", n]];
        [list addItemWithTitle:[NSString stringWithFormat:@"Entry %d", n]];
    }
    combo.numberOfVisibleItems = 10;
    [all addSubview:combo];
    [all addSubview:list];
    [alpha makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
    printf("the stage is ready\n");
}
- (NSWindow *)sheet:(NSString *)title size:(NSSize)size again:(BOOL)again {
    NSWindow *s = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, size.width, size.height) styleMask:NSWindowStyleMaskTitled
                                                backing:NSBackingStoreBuffered defer:NO];
    s.title = title;
    s.contentView = [[StagePattern alloc] initWithFrame:NSMakeRect(0, 0, size.width, size.height)];
    NSTextField *field = [[NSTextField alloc] initWithFrame:NSMakeRect(20, 20, 200, 24)];
    field.stringValue = title;
    [s.contentView addSubview:field];
    NSButton *done = button(@"Done", self, @selector(doneNow:), size.width - 110, size.height - 42);
    done.keyEquivalent = @"\e";
    [s.contentView addSubview:done];
    if (again) [s.contentView addSubview:button(@"Again", self, @selector(againNow:), 20, size.height - 42)];
    return s;
}
- (void)sheetNow:(NSButton *)sender { [sender.window beginSheet:[self sheet:@"Small sheet" size:NSMakeSize(320, 160) again:YES] completionHandler:nil]; }
- (void)wideNow:(NSButton *)sender { [sender.window beginSheet:[self sheet:@"Wide sheet" size:NSMakeSize(900, 300) again:NO] completionHandler:nil]; }
- (void)doneNow:(NSButton *)sender { [sender.window.sheetParent endSheet:sender.window]; }
- (NSAlert *)question {
    NSAlert *a = [NSAlert new];
    a.messageText = @"Is this a question?";
    a.informativeText = @"It has two answers.";
    [a addButtonWithTitle:@"Yes"];
    [a addButtonWithTitle:@"No"];
    return a;
}
- (void)againNow:(NSButton *)sender { [[self question] beginSheetModalForWindow:sender.window completionHandler:nil]; }
- (void)alertNow:(NSButton *)sender { printf("answered %ld\n", (long)[[self question] runModal]); }
- (void)popoverNow:(NSButton *)sender {
    self.popover = [NSPopover new];
    NSViewController *controller = [NSViewController new];
    controller.view = [[StagePattern alloc] initWithFrame:NSMakeRect(0, 0, 260, 180)];
    self.popover.contentViewController = controller;
    self.popover.behavior = NSPopoverBehaviorTransient;
    [self.popover showRelativeToRect:sender.bounds ofView:sender preferredEdge:NSRectEdgeMaxY];
}
- (void)panelNow:(NSButton *)sender {
    NSPanel *p = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, 240, 180)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskUtilityWindow backing:NSBackingStoreBuffered defer:NO];
    p.title = @"Palette";
    p.floatingPanel = YES;
    p.releasedWhenClosed = NO;
    p.contentView = [[StagePattern alloc] initWithFrame:NSMakeRect(0, 0, 240, 180)];
    NSRect f = sender.window.frame;
    [p setFrameOrigin:NSMakePoint(NSMidX(f) - 200, NSMidY(f) - 90)];
    [self.windows addObject:p];
    [p orderFront:nil];
}
- (void)freshNow:(NSButton *)sender {
    NSRect f = sender.window.frame;
    NSWindow *w = [self window:[NSString stringWithFormat:@"Fresh %d", ++self.fresh] at:NSMakePoint(NSMidX(f) - 150, NSMidY(f) - 100) size:NSMakeSize(300, 200)];
    [w makeKeyAndOrderFront:nil];
}
- (void)childNow:(NSButton *)sender {
    NSRect f = sender.window.frame;
    NSWindow *w = [self window:@"Child" at:NSMakePoint(NSMaxX(f) - 260, NSMinY(f) + 60) size:NSMakeSize(240, 160)];
    [w orderFront:nil];
    [sender.window addChildWindow:w ordered:NSWindowAbove];
}
- (void)vanishNow:(NSButton *)sender { [self.windows.lastObject orderOut:nil]; }
- (void)fadeNow:(NSButton *)sender { self.windows.lastObject.alphaValue = 0; }
- (void)showNow:(NSButton *)sender { self.windows.lastObject.alphaValue = 1; [self.windows.lastObject orderFront:nil]; }
- (void)openNow:(NSButton *)sender { printf("open %ld\n", (long)[NSOpenPanel.openPanel runModal]); }
- (void)movesNow:(NSButton *)sender {
    StagePattern *view = (StagePattern *)sender.window.contentView;
    if (self.timer) return;
    view.moves = YES;
    self.timer = [NSTimer scheduledTimerWithTimeInterval:1. / 60 repeats:YES block:^(NSTimer *t) {
        view.step++;
        [view setNeedsDisplayInRect:NSMakeRect(238, view.bounds.size.height - 42, 156, 36)];
        if (view.step % 6 == 0) [[NSString stringWithFormat:@"%lu", view.step] writeToFile:@"/tmp/stage-steps.txt" atomically:YES encoding:NSUTF8StringEncoding error:NULL];
    }];
}
@end

int main(void) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IONBF, 0);
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        NSMenu *bar = [NSMenu new];
        NSMenuItem *first = [NSMenuItem new];
        [bar addItem:first];
        first.submenu = [NSMenu new];
        [first.submenu addItemWithTitle:@"Quit" action:@selector(terminate:) keyEquivalent:@"q"];
        NSApp.mainMenu = bar;
        static Stage *stage;
        stage = [Stage new];
        NSApp.delegate = stage;
        [NSApp run];
    }
    return 0;
}
