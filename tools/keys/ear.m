// Throwaway: hears the keys of this Mac as a dictation program does. A tap of Option with nothing
// else in between opens its panel at the lower edge of the screen with the pointer, the next one
// closes it. Each key and each change of the panel is a line in the file named at the start.
#import <Cocoa/Cocoa.h>

static FILE *out;
static NSPanel *panel;
static CFMachPortRef tap;
static BOOL alone;

static void say(NSDictionary *what) {
    @autoreleasepool {
        NSData *data = [NSJSONSerialization dataWithJSONObject:what options:0 error:NULL];
        fprintf(out, "%.*s\n", (int)data.length, (const char *)data.bytes);
        fflush(out);
    }
}

static void toggle(void) {
    if (panel.visible) {
        [panel orderOut:nil];
        say(@{ @"panel": @NO });
        return;
    }
    NSPoint at = NSEvent.mouseLocation;
    NSScreen *first = NSScreen.screens.firstObject, *screen = first;
    for (NSScreen *one in NSScreen.screens) if (NSMouseInRect(at, one.frame, NO)) screen = one;
    NSRect r = NSMakeRect(NSMidX(screen.frame) - 360, NSMinY(screen.frame) + 46, 720, 180);
    [panel setFrame:r display:YES];
    [panel orderFrontRegardless];
    // Counted from the upper left corner, as all other places of the trial.
    say(@{ @"panel": @YES, @"frame": @[ @(NSMinX(r)), @(NSMaxY(first.frame) - NSMaxY(r)), @(NSWidth(r)), @(NSHeight(r)) ] });
}

static CGEventFlags bit(int code) {
    switch (code) {
        case 58: case 61: return kCGEventFlagMaskAlternate;
        case 59: case 62: return kCGEventFlagMaskControl;
        case 56: case 60: return kCGEventFlagMaskShift;
        case 54: case 55: return kCGEventFlagMaskCommand;
        case 57: return kCGEventFlagMaskAlphaShift;
        default: return kCGEventFlagMaskSecondaryFn;
    }
}

static CGEventRef hear(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *info) {
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        CGEventTapEnable(tap, true);
        say(@{ @"was_deaf": @(type) });
        return event;
    }
    int code = (int)CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    CGEventFlags flags = CGEventGetFlags(event);
    BOOL modifier = type == kCGEventFlagsChanged;
    BOOL down = modifier ? (flags & bit(code)) != 0 : type == kCGEventKeyDown;
    say(@{ @"key": @(code), @"down": down ? @YES : @NO, @"flags": @(flags) });
    if (modifier && bit(code) == kCGEventFlagMaskAlternate) {
        if (!down && alone) dispatch_async(dispatch_get_main_queue(), ^{ toggle(); });
        alone = down && !(flags & (kCGEventFlagMaskControl | kCGEventFlagMaskShift | kCGEventFlagMaskCommand));
    } else {
        alone = NO;
    }
    return event;
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        out = argc > 1 ? fopen(argv[1], "a") : NULL;
        if (!out) return 2;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, 720, 180)
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
        panel.level = NSFloatingWindowLevel;
        panel.hidesOnDeactivate = NO;
        panel.releasedWhenClosed = NO;
        panel.backgroundColor = [NSColor colorWithSRGBRed:1 green:0 blue:1 alpha:1];
        panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces;
        CGEventMask keys = CGEventMaskBit(kCGEventKeyDown) | CGEventMaskBit(kCGEventKeyUp) | CGEventMaskBit(kCGEventFlagsChanged);
        tap = CGEventTapCreate(kCGSessionEventTap, kCGTailAppendEventTap, kCGEventTapOptionListenOnly, keys, hear, NULL);
        say(@{ @"hears": tap ? @YES : @NO });
        if (!tap) return 1;
        CFRunLoopAddSource(CFRunLoopGetMain(), CFMachPortCreateRunLoopSource(NULL, tap, 0), kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        [NSApp run];
    }
    return 0;
}
