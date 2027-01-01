// Throwaway: moves the pointer, presses and looks at the screen for bar.m, one line for each.
// This program has the permissions, the one with the window needs none.
#import <AppKit/AppKit.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <math.h>
#import <unistd.h>

static void mouse(CGEventType type, CGPoint at, int push) {
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
    CGEventRef event = CGEventCreateMouseEvent(source, type, at, kCGMouseButtonLeft);
    if (type != kCGEventMouseMoved) CGEventSetIntegerValueField(event, kCGMouseEventClickState, 1);
    if (push) CGEventSetIntegerValueField(event, kCGMouseEventDeltaY, push);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
    CFRelease(source);
}

static void key(CGKeyCode code, CGEventFlags flags) {
    for (int down = 1; down >= 0; down--) {
        CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
        CGEventRef event = CGEventCreateKeyboardEvent(source, code, down);
        CGEventSetFlags(event, flags);
        CGEventPost(kCGHIDEventTap, event);
        CFRelease(event);
        CFRelease(source);
        usleep(30000);
    }
}

static CGImageRef look(void) {
    __block SCShareableContent *all = nil;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *content, NSError *error) {
        if (error) fprintf(stderr, "   no content: %s\n", error.localizedDescription.UTF8String);
        all = content;
        dispatch_semaphore_signal(done);
    }];
    dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 8 * NSEC_PER_SEC));
    SCDisplay *display = nil;
    for (SCDisplay *d in all.displays) if (d.displayID == CGMainDisplayID()) display = d;
    if (!display) return NULL;
    CGSize size = CGDisplayBounds(CGMainDisplayID()).size;
    SCStreamConfiguration *c = [SCStreamConfiguration new];
    c.width = (size_t)size.width;
    c.height = (size_t)size.height;
    __block CGImageRef taken = NULL;
    [SCScreenshotManager captureImageWithFilter:[[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]]
                                  configuration:c
                              completionHandler:^(CGImageRef image, NSError *error) {
        if (error) fprintf(stderr, "   no picture: %s\n", error.localizedDescription.UTF8String);
        if (image) taken = CGImageRetain(image);
        dispatch_semaphore_signal(done);
    }];
    dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 8 * NSEC_PER_SEC));
    return taken;
}

static void shot(const char *name, CGRect part) {
    CGImageRef all = look();
    CGImageRef image = all ? CGImageCreateWithImageInRect(all, part) : NULL;
    if (image) {
        NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:image];
        NSData *data = [rep representationUsingType:NSBitmapImageFileTypeJPEG properties:@{ NSImageCompressionFactor: @0.6 }];
        fprintf(stderr, "PICTURE %s %s\n", name, [data base64EncodedStringWithOptions:0].UTF8String);
        CGImageRelease(image);
    }
    if (all) CGImageRelease(all);
}

static void color(CGPoint at) {
    uint8_t p[4] = { 0, 0, 0, 0 };
    CGImageRef all = look();
    CGImageRef one = all ? CGImageCreateWithImageInRect(all, CGRectMake(floor(at.x), floor(at.y), 1, 1)) : NULL;
    if (one) {
        CGColorSpaceRef rgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGContextRef context = CGBitmapContextCreate(p, 1, 1, 8, 4, rgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
        CGContextDrawImage(context, CGRectMake(0, 0, 1, 1), one);
        CGContextRelease(context);
        CGColorSpaceRelease(rgb);
        CGImageRelease(one);
    }
    if (all) CGImageRelease(all);
    printf("%d %d %d\n", p[0], p[1], p[2]);
    fflush(stdout);
}

static void serve(void) {
    char line[512];
    while (fgets(line, sizeof line, stdin)) {
        @autoreleasepool {
            char what[32] = "", name[128] = "";
            double x = 0, y = 0, w = 0, h = 0;
            int push = 0;
            unsigned code = 0;
            unsigned long long flags = 0;
            sscanf(line, "%31s", what);
            if (!strcmp(what, "color")) {
                sscanf(line, "%*s %lf %lf", &x, &y);
                color(CGPointMake(x, y));
                continue;
            }
            if (!strcmp(what, "shot")) {
                sscanf(line, "%*s %127s %lf %lf %lf %lf", name, &x, &y, &w, &h);
                shot(name, CGRectMake(x, y, w, h));
            } else if (!strcmp(what, "key")) {
                sscanf(line, "%*s %u %llu", &code, &flags);
                key((CGKeyCode)code, (CGEventFlags)flags);
            } else {
                sscanf(line, "%*s %lf %lf %d", &x, &y, &push);
                CGEventType type = !strcmp(what, "down") ? kCGEventLeftMouseDown
                                 : !strcmp(what, "up")   ? kCGEventLeftMouseUp
                                 : !strcmp(what, "drag") ? kCGEventLeftMouseDragged
                                                         : kCGEventMouseMoved;
                mouse(type, CGPointMake(x, y), push);
            }
            puts("ok");
            fflush(stdout);
        }
    }
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        // The other side opens both in the same order.
        if (argc < 3 || !freopen(argv[1], "r", stdin) || !freopen(argv[2], "w", stdout)) return 2;
        [NSApplication sharedApplication];
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            serve();
            _exit(0);
        });
        [NSApp run];
    }
    return 0;
}
