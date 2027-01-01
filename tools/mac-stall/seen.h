// Throwaway: what comes from the screen, how old it is by then and when it goes to the encoder, and
// which encoder that is. All of it on the capture queue.
static uint64_t trialShown, trialTold, trialChanged;
static uint64_t trialCame, trialCameUs, trialCameMost, trialWent, trialWentUs, trialWentMost;
// The last change of the stream: when it was asked for and done, how many samples without and with a
// picture have come since, and how many more of them and of those for the encoder are told.
static uint64_t trialAsked, trialDone, trialIdle, trialPictures;
static int trialTells, trialGoes;
static uint64_t trial_us(uint64_t ticks) {
    static mach_timebase_info_data_t base;
    if (!base.denom) mach_timebase_info(&base);
    return ticks * base.numer / base.denom / 1000;
}
static uint64_t trial_age(uint64_t then) {
    uint64_t now = mach_absolute_time();
    return then && now > then ? trial_us(now - then) : 0;
}
static double trial_ms(uint64_t at, uint64_t since) {
    return at >= since ? trial_us(at - since) / 1000. : -(trial_us(since - at) / 1000.);
}
static void trial_tell(NSString *what) {
    fprintf(stderr, "CAPTURE %.3f %s\n", CFAbsoluteTimeGetCurrent() + kCFAbsoluteTimeIntervalSince1970, what.UTF8String);
}
static void trial_came(NSNumber *shown) {
    trialShown = shown.unsignedLongLongValue;
    uint64_t age = trial_age(trialShown);
    if (trialChanged) {
        trial_tell([NSString stringWithFormat:@"the first picture after the change comes %llu us after it", trial_age(trialChanged)]);
        trialChanged = 0;
    }
    trialCame++; trialCameUs += age; trialCameMost = MAX(trialCameMost, age);
    if (trialTold && trial_age(trialTold) < 1000000) return;
    trial_tell([NSString stringWithFormat:@"%llu came, %llu us old, at most %llu; %llu to the encoder, %llu us old, at most %llu",
        trialCame, trialCameUs / trialCame, trialCameMost, trialWent, trialWent ? trialWentUs / trialWent : 0, trialWentMost]);
    trialCame = trialCameUs = trialCameMost = trialWent = trialWentUs = trialWentMost = 0;
    trialTold = mach_absolute_time();
}
static void trial_went(void) {
    uint64_t age = trial_age(trialShown);
    trialWent++; trialWentUs += age; trialWentMost = MAX(trialWentMost, age);
}
// The brightness where the pointer of the Mac is now. An arrow is black with a white edge.
static NSString *trial_spot(CVPixelBufferRef image, CGDirectDisplayID display) {
    if (!image) return @"no picture";
    CGEventRef event = CGEventCreate(NULL);
    if (!event) return @"no pointer";
    CGPoint at = CGEventGetLocation(event);
    CFRelease(event);
    CGRect screen = CGDisplayBounds(display);
    if (!CGRectContainsPoint(screen, at)) return @"the pointer is elsewhere";
    long width = (long)CVPixelBufferGetWidth(image), height = (long)CVPixelBufferGetHeight(image);
    long x = (long)((at.x - screen.origin.x) * width / screen.size.width);
    long y = (long)((at.y - screen.origin.y) * height / screen.size.height);
    if (CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return @"not to be read";
    const uint8_t *luma = CVPixelBufferGetBaseAddressOfPlane(image, 0);
    size_t stride = CVPixelBufferGetBytesPerRowOfPlane(image, 0);
    int low = 255, high = 0, dark = 0;
    for (long row = MAX(0, y - 4); luma && row < MIN(height, y + 24); row++) {
        for (long column = MAX(0, x - 4); column < MIN(width, x + 18); column++) {
            int one = luma[(size_t)row * stride + (size_t)column];
            low = MIN(low, one); high = MAX(high, one); dark += one < 60;
        }
    }
    CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
    return [NSString stringWithFormat:@"%d dark, from %d to %d at %ld %ld", dark, low, high, x, y];
}
// Right before macOS is asked for a change.
static void trial_ask(BOOL cursor, BOOL shows, BOOL size, BOOL rate) {
    trial_tell([NSString stringWithFormat:@"ASK%@%@%@; since the last change %llu pictures and %llu samples without one",
        cursor ? (shows ? @" pointer into the picture" : @" pointer out of the picture") : @"", size ? @" size" : @"", rate ? @" rate" : @"",
        trialPictures, trialIdle]);
    trialIdle = trialPictures = trialDone = 0;
    trialTells = trialGoes = 40;
    trialAsked = mach_absolute_time();
}
// On the capture queue. `applied` is when macOS called back.
static void trial_done(uint64_t applied, BOOL failed, BOOL cursor, BOOL shows) {
    trialDone = applied;
    trialTells = MIN(trialTells, 24);
    trial_tell([NSString stringWithFormat:@"DONE %.1f ms after the request, on the queue %.1f ms later%@; %llu pictures and %llu samples without one meanwhile",
        trial_ms(applied, trialAsked), trial_age(applied) / 1000., failed ? @", FAILED" : @"", trialPictures, trialIdle]);
    if (!cursor) return;
    trialChanged = applied;
    trial_tell(shows ? @"the pointer is in the picture from now on" : @"the pointer is out of the picture from now on");
}
// A trial can hear later than macOS says it that a change of the pointer is done. Under load that came by itself.
typedef void (^TrialTold)(NSError *);
static TrialTold trial_late(BOOL cursor, TrialTold told) {
    const char *word = getenv("TRIAL_LATE");
    int late = word ? atoi(word) : 0;
    if (!cursor || late <= 0) return told;
    return ^(NSError *failure) {
        trial_tell([NSString stringWithFormat:@"macOS has done it %.1f ms after the request and is heard %d ms later",
            trial_ms(mach_absolute_time(), trialAsked), late]);
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, late * (int64_t)NSEC_PER_MSEC),
            dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{ told(failure); });
    };
}
// Every sample, before anything is done with it. The kinds are those of oink_video_sample_action.
static void trial_sample(CMSampleBufferRef sample, NSDictionary *info, NSInteger status, uint32_t action, BOOL configuring,
                         uint64_t earliest, OinkVideoGeometry geometry, CGDirectDisplayID display) {
    if (!trialAsked) return;
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (image) trialPictures++; else trialIdle++;
    // Of those without a picture only the first one is told.
    if (trialTells <= 0 || (!image && trialIdle > 1) || (trialDone && trial_age(trialDone) > 3000000)) return;
    trialTells--;
    uint64_t now = mach_absolute_time(), shown = [info[SCStreamFrameInfoDisplayTime] unsignedLongLongValue];
    NSString *fate = action == 0 ? @"SKIPPED" : action == 1 ? @"clears" : action == 2 ? @"held"
        : shown && shown < earliest ? @"REFUSED as too old"
        : !image ? @"no picture"
        : CVPixelBufferGetWidth(image) != geometry.width || CVPixelBufferGetHeight(image) != geometry.height ? @"refused, another size"
        : action == 3 ? @"KEPT" : @"used";
    NSString *after = trialDone ? [NSString stringWithFormat:@", %.1f after it was done and shown %.1f after that",
        trial_ms(now, trialDone), trial_ms(shown, trialDone)] : @"";
    trial_tell([NSString stringWithFormat:@"SAMPLE status %ld, %@ %.1f ms after the request, shown %.1f after it%@: %@; pointer %@",
        (long)status, configuring ? @"meanwhile" : @"later", trial_ms(now, trialAsked), trial_ms(shown, trialAsked), after, fate,
        trial_spot(image, display)]);
}
// What the encoder gets.
static void trial_goes(CVPixelBufferRef image, BOOL whole, BOOL repeat, CGDirectDisplayID display) {
    if (!trialAsked || trialGoes <= 0) return;
    trialGoes--;
    trial_tell([NSString stringWithFormat:@"GOES %.1f ms after the request, %@%@; pointer %@", trial_ms(mach_absolute_time(), trialAsked),
        repeat ? @"again" : @"new", whole ? @", whole" : @"", trial_spot(image, display)]);
}
