// Throwaway: an application with a size of its own. When it is given another one, it takes that and
// goes back to its own a moment later, with its upper left corner where it is. The moment is the
// first question for its windows after the change: so it lies between the change and the look at
// what became of it. Should nobody ask, it goes back by itself.
#import <Cocoa/Cocoa.h>

static NSWindow *window;
static FILE *out;

static void settle(const char *why) {
    NSRect now = window.frame;
    if (NSWidth(now) == 1200 && NSHeight(now) == 620) return;
    [window setFrame:NSMakeRect(NSMinX(now), NSMaxY(now) - 620, 1200, 620) display:YES];
    if (out) fprintf(out, "from %.0fx%.0f to its own size %s\n", NSWidth(now), NSHeight(now), why);
}

@interface OwnSizeApplication : NSApplication
@end
@implementation OwnSizeApplication
- (id)accessibilityAttributeValue:(NSString *)name {
    if ([name isEqual:NSAccessibilityWindowsAttribute]) settle("when it was asked for its windows");
    return [super accessibilityAttributeValue:name];
}
@end

@interface OwnSize : NSObject <NSApplicationDelegate, NSWindowDelegate>
@end
@implementation OwnSize
- (void)applicationDidFinishLaunching:(NSNotification *)note {
    window = [[NSWindow alloc] initWithContentRect:NSMakeRect(500, 200, 1200, 592)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable
        backing:NSBackingStoreBuffered defer:NO];
    window.title = @"Fixed";
    window.delegate = self;
    NSTextView *text = [[NSTextView alloc] initWithFrame:NSMakeRect(0, 0, 1200, 592)];
    text.string = [@"" stringByPaddingToLength:4000 withString:@"Some words of a text. " startingAtIndex:0];
    text.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    window.contentView = text;
    settle("at the start");
    [window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
}
- (void)windowDidResize:(NSNotification *)note {
    [NSObject cancelPreviousPerformRequestsWithTarget:self];
    [self performSelector:@selector(late) withObject:nil afterDelay:0.4];
}
- (void)late { settle("by itself"); }
@end

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc > 1 && (out = fopen(argv[1], "a"))) setvbuf(out, NULL, _IONBF, 0);
        [OwnSizeApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
        static OwnSize *own;
        own = [OwnSize new];
        NSApp.delegate = own;
        [NSApp run];
    }
    return 0;
}
