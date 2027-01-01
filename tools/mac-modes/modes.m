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

typedef struct { const char *name; uint32_t w, h, density, hz, maxW, maxH, vendor, model; double ppi; } Try;

static void attempt(Try t, uint32_t serial) {
    @autoreleasepool {
        mark = CFAbsoluteTimeGetCurrent();
        printf("== %s: %ux%u density %u %u Hz, at most %ux%u\n", t.name, t.w, t.h, t.density, t.hz, t.maxW, t.maxH);
        CGVirtualDisplayDescriptor *descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
        descriptor.queue = dispatch_queue_create("trial.modes", DISPATCH_QUEUE_SERIAL);
        descriptor.name = @"Trial";
        descriptor.maxPixelsWide = t.maxW;
        descriptor.maxPixelsHigh = t.maxH;
        descriptor.sizeInMillimeters = CGSizeMake(t.w * 25.4 / t.ppi, t.h * 25.4 / t.ppi);
        descriptor.vendorID = t.vendor;
        descriptor.productID = t.model;
        descriptor.serialNum = serial;
        CGVirtualDisplay *display = [[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
        if (!display || !display.displayID) { printf("   no display\n"); return; }
        OinkVirtualScreen *screen = [OinkVirtualScreen new];
        screen.display = display;
        screen.displayID = display.displayID;
        tell("made", screen.displayID, NO);
        CGVirtualDisplaySettings *settings = [screen settingsWidth:t.w height:t.h hiDPI:t.density == 2 hz:t.hz];
        printf("   %5.0f ms settings taken: %d\n", since(), [display applySettings:settings]);
        BOOL right = NO;
        for (int i = 0; i < 30 && !right; i++) {
            [NSThread sleepForTimeInterval:0.1];
            __block BOOL before = NO, chosen = NO, after = NO;
            on_main(2.0, ^{
                [screen publishModes];
                before = [screen matchesWidth:t.w height:t.h density:t.density hz:t.hz];
                if (!before) { chosen = [screen selectWidth:t.w height:t.h density:t.density hz:t.hz]; after = [screen matchesWidth:t.w height:t.h density:t.density hz:t.hz]; }
            });
            right = before || after;
            if (i < 3 || i == 10 || i == 29 || right) {
                printf("   round %d: matches %d, chosen %d, matches %d\n", i, before, chosen, after);
                tell("then", screen.displayID, i == 0 || i == 29 || right);
            }
        }
        printf("%s %s after %.0f ms\n", right ? "RIGHT" : "NOT", t.name, since());
        tell_all("all");
        screen.display = nil; display = nil; screen = nil;
    }
    [NSThread sleepForTimeInterval:1.0];
}

int main(void) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IONBF, 0);
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSThread detachNewThreadWithBlock:^{
            tell_all("before");
            const uint32_t V = OinkDisplayVendor, M = MeldowDisplayModel;
            const Try tries[] = {
                { "as the product", 1600, 1000, 1, 60, 4096, 4096, V, M, 110 },
                { "once more", 1600, 1000, 1, 60, 4096, 4096, V, M, 110 },
                { "sixteen to nine", 1600, 900, 1, 60, 4096, 4096, V, M, 110 },
                { "full hd", 1920, 1080, 1, 60, 4096, 4096, V, M, 110 },
                { "small", 1280, 800, 1, 60, 4096, 4096, V, M, 110 },
                { "qhd", 2560, 1440, 1, 60, 4096, 4096, V, M, 110 },
                { "dense", 1280, 800, 2, 60, 4096, 4096, V, M, 110 },
                { "dense, wide", 1600, 1000, 2, 60, 4096, 4096, V, M, 110 },
                { "no larger than asked", 1600, 1000, 1, 60, 1600, 1000, V, M, 110 },
                { "another maker", 1600, 1000, 1, 60, 4096, 4096, 0x1234, 0x5678, 110 },
                { "as a trial makes it", 1600, 900, 1, 60, 1600, 900, 0x1234, 0x5679, 110 },
            };
            for (uint32_t i = 0; i < sizeof tries / sizeof *tries; i++) attempt(tries[i], 7 + i);
            printf("== the product itself\n");
            mark = CFAbsoluteTimeGetCurrent();
            uint32_t id = 0; char *error = NULL;
            void *handle = oink_vdisplay_create(77, 1600, 1000, &id, &error);
            printf("   %.0f ms made %d id %u %s\n", since(), handle != NULL, id, error ?: "");
            if (handle) {
                tell("product", id, YES);
                uint32_t density = oink_vdisplay_resize(handle, 1280, 800, 2, 60, &error);
                printf("   %.0f ms resized to density %u %s\n", since(), density, error ?: "");
                tell("resized", id, YES);
            }
            printf("== end\n");
            exit(0);
        }];
        [NSApp run];
    }
    return 0;
}
