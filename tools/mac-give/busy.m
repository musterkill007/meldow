
// Throwaway: on a signal the program hangs for as many seconds as the file says, as it does on a Mac that is very busy.
__attribute__((constructor)) static void trial_hangs(void) {
    signal(SIGUSR2, SIG_IGN);
    static dispatch_source_t asked;
    asked = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGUSR2, 0, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0));
    dispatch_source_set_event_handler(asked, ^{
        double seconds = [[NSString stringWithContentsOfFile:@"/tmp/trial-hangs.txt" encoding:NSUTF8StringEncoding error:NULL] doubleValue];
        dispatch_async(dispatch_get_main_queue(), ^{
            fprintf(stderr, "the program hangs for %.1f s\n", seconds);
            [NSThread sleepForTimeInterval:seconds];
        });
    });
    dispatch_resume(asked);
}
