// Throwaway: which modes macOS gives a virtual display, with the product's own code.
#include "../../crates/oink-video/native/capture.m"

bool oink_video_recording_allowed(void) { return CGPreflightScreenCaptureAccess(); }
bool oink_video_refresh_recording_allowed(void) { return false; }

static CFAbsoluteTime mark;
static double since(void) { return (CFAbsoluteTimeGetCurrent() - mark) * 1000; }

static NSString *said(CGDisplayModeRef m) {
    if (!m) return @"[no mode]";
    return [NSString stringWithFormat:@"%zux%zu(%zux%zu)@%.3f%s", CGDisplayModeGetWidth(m), CGDisplayModeGetHeight(m),
            CGDisplayModeGetPixelWidth(m), CGDisplayModeGetPixelHeight(m), CGDisplayModeGetRefreshRate(m),
            CGDisplayModeIsUsableForDesktopGUI(m) ? "" : " no desktop"];
}

static void tell(const char *when, CGDirectDisplayID id, BOOL all) {
    on_main(2.0, ^{
        CGRect b = CGDisplayBounds(id);
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(id);
        NSDictionary *options = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
        CFArrayRef list = CGDisplayCopyAllDisplayModes(id, (__bridge CFDictionaryRef)options);
        printf("   %5.0f ms %s: id %u online %d active %d asleep %d mirrored %d of %u bounds %.0f,%.0f %.0fx%.0f mode %s, %ld modes\n",
               since(), when, id, CGDisplayIsOnline(id), CGDisplayIsActive(id), CGDisplayIsAsleep(id), CGDisplayIsInMirrorSet(id),
               CGDisplayMirrorsDisplay(id), b.origin.x, b.origin.y, b.size.width, b.size.height, said(mode).UTF8String,
               list ? (long)CFArrayGetCount(list) : -1);
        if (all && list) {
            NSMutableOrderedSet *names = [NSMutableOrderedSet orderedSet];
            for (CFIndex i = 0; i < CFArrayGetCount(list); i++) [names addObject:said((CGDisplayModeRef)CFArrayGetValueAtIndex(list, i))];
            printf("            %s\n", [[names.array componentsJoinedByString:@" "] UTF8String]);
        }
        if (list) CFRelease(list);
        if (mode) CGDisplayModeRelease(mode);
    });
}

static void tell_all(const char *when) {
    on_main(2.0, ^{
        CGDirectDisplayID ids[32]; uint32_t n = 0;
        CGGetOnlineDisplayList(32, ids, &n);
        for (uint32_t i = 0; i < n; i++) {
            CGRect b = CGDisplayBounds(ids[i]);
            CGDisplayModeRef mode = CGDisplayCopyDisplayMode(ids[i]);
            printf("   %s: display %u vendor %x model %x main %d %.0f,%.0f %.0fx%.0f %s\n", when, ids[i], CGDisplayVendorNumber(ids[i]),
                   CGDisplayModelNumber(ids[i]), CGDisplayIsMain(ids[i]), b.origin.x, b.origin.y, b.size.width, b.size.height, said(mode).UTF8String);
            if (mode) CGDisplayModeRelease(mode);
        }
    });
}


static void changed(CGDirectDisplayID id, CGDisplayChangeSummaryFlags flags, void *user) {
    printf("   %5.0f ms macOS says: display %u changed, flags %x, main thread %d\n", since(), id, flags, [NSThread isMainThread]);
}

static void work(void) {
    mark = CFAbsoluteTimeGetCurrent();
    tell_all("before");
    uint32_t id = 0; char *error = NULL;
    void *handle = oink_vdisplay_create(77, 1600, 1000, &id, &error);
    printf("%s after %.0f ms: id %u %s\n", handle ? "RIGHT" : "NOT", since(), id, error ?: "");
    tell_all("after");
    if (handle) { tell("product", id, NO); return; }
    // The same by hand, to see what this process is told about the new display.
    CGVirtualDisplayDescriptor *descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
    descriptor.queue = dispatch_queue_create("trial.modes", DISPATCH_QUEUE_SERIAL);
    descriptor.name = @"Trial";
    descriptor.maxPixelsWide = 4096; descriptor.maxPixelsHigh = 4096;
    descriptor.sizeInMillimeters = CGSizeMake(1600 * 25.4 / 110, 1000 * 25.4 / 110);
    descriptor.vendorID = 0x1234; descriptor.productID = 0x5678; descriptor.serialNum = 9;
    CGVirtualDisplay *display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
    OinkVirtualScreen *screen = [OinkVirtualScreen new];
    screen.display = display; screen.displayID = display.displayID;
    printf("   by hand: id %u, settings taken %d\n", display.displayID, [display applySettings:[screen settingsWidth:1600 height:1000 hiDPI:NO hz:60]]);
    for (int i = 0; i < 6; i++) { [NSThread sleepForTimeInterval:0.5]; tell("by hand", display.displayID, i == 5); }
    tell_all("at the end");
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IONBF, 0);
        NSString *way = argc > 1 ? @(argv[1]) : @"";
        printf("== %s\n", way.UTF8String);
        mark = CFAbsoluteTimeGetCurrent();
        if ([way containsString:@"shared"] || [way isEqual:@"application"]) [NSApplication sharedApplication];
        if ([way containsString:@"callback"]) CGDisplayRegisterReconfigurationCallback(changed, NULL);
        __block BOOL done = NO;
        [NSThread detachNewThreadWithBlock:^{ work(); if ([way isEqual:@"application"]) exit(0); done = YES; }];
        if ([way isEqual:@"application"]) { [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory]; [NSApp run]; }
        while (!done) if (CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, false) == kCFRunLoopRunFinished) usleep(100000);
    }
    return 0;
}
