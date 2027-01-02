// Throwaway: a small window that a phone looks at. It changes five times a second and says when it is clicked.
#import <Cocoa/Cocoa.h>
@interface Counter : NSView
@property NSUInteger step;
@property int clicks;
@property BOOL still;
@property int turns;
@end
@implementation Counter
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return YES; }
- (void)mouseDown:(NSEvent *)event {
    NSPoint at = [self convertPoint:event.locationInWindow fromView:nil];
    printf("clicked %d at %.0f %.0f\n", ++self.clicks, at.x, at.y);
    self.needsDisplay = YES;
}
- (void)drawRect:(NSRect)dirty {
    [(self.turns & 1 ? NSColor.redColor : self.clicks & 1 ? NSColor.systemGreenColor : NSColor.whiteColor) setFill];
    NSRectFill(self.bounds);
    [NSColor.systemBlueColor setFill];
    NSRectFill(NSMakeRect((self.step * 20) % 440, 40, 40, 40));
    [[NSString stringWithFormat:@"%lu", self.step] drawAtPoint:NSMakePoint(40, 160)
        withAttributes:@{ NSFontAttributeName : [NSFont monospacedDigitSystemFontOfSize:72 weight:NSFontWeightBold] }];
}
@end
int main(void) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IONBF, 0);
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        NSWindow *w = [[NSWindow alloc] initWithContentRect:NSMakeRect(1300, 60, 480, 320)
            styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable backing:NSBackingStoreBuffered defer:NO];
        w.title = @"For the phone";
        w.releasedWhenClosed = NO;
        Counter *view = [[Counter alloc] initWithFrame:NSMakeRect(0, 0, 480, 320)];
        w.contentView = view;
        [w orderFront:nil];
        [NSTimer scheduledTimerWithTimeInterval:0.2 repeats:YES block:^(NSTimer *t) { if (!view.still) { view.step++; view.needsDisplay = YES; } }];
        // USR1: stand still from now on. USR2: another page, one single change.
        static dispatch_source_t rest, turn;
        signal(SIGUSR1, SIG_IGN); signal(SIGUSR2, SIG_IGN);
        rest = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGUSR1, 0, dispatch_get_main_queue());
        turn = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGUSR2, 0, dispatch_get_main_queue());
        dispatch_source_set_event_handler(rest, ^{ view.still = YES; printf("stands still\n"); });
        dispatch_source_set_event_handler(turn, ^{ view.turns++; view.needsDisplay = YES; printf("turned %d\n", view.turns); });
        dispatch_resume(rest); dispatch_resume(turn);
        printf("beside is ready\n");
        [NSApp run];
    }
    return 0;
}
