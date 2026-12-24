// The window that walks the person through one privacy grant. It follows the
// System Settings window and is visible only while System Settings is in front.
// It never activates Meldow, becomes key or asks for access.
//
// Where the list takes a drop, the guide sits below it with the app to drag.
// Where the app is added with a button and several dialogs, it sits beside them
// with all steps and marks the current one.
//
// Finding these windows needs no permission: macOS reports the frame and the
// owner of every window, and withholds only titles and content.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <libproc.h>
#import <stdatomic.h>

/// What System Settings waits for, told by the window in front. This marks the
/// current step and never decides whether something was granted.
enum {
    LIST,     // The "+" button or the entry of the app.
    CHOOSE,   // The app, in a menu or a file picker.
    SCOPE,    // Chosen apps or the entire Mac.
    NOTICES,  // What access to the entire Mac means.
    CONFIRM,  // Touch ID or the password.
    SCENES,
};
typedef struct { uint8_t step[SCENES]; } OinkGuideScenes;

// Texts come from permission_guide.rs. NULL leaves the element out.
typedef struct {
    const char *title;
    const char *steps;       // One per line. The guide sits beside the windows then.
    OinkGuideScenes scenes;  // The current one of them in every scene.
    const char *drag;        // Beside the app icon. With steps, under the one for CHOOSE.
    const char *hint;
    const char *late_hint;   // Replaces the hint when nothing happened for a while.
    const char *dropped;     // After System Settings accepted the app.
    const char *missed;      // After a drop anywhere else.
    const char *done;
    const char *done_hint;
    const char *close;
} OinkPermissionGuideText;

static NSString *const SETTINGS = @"com.apple.systempreferences";
static const CGFloat INSET = 16;
static atomic_bool showing;

/// Below the list, which is right of the sidebar, or beside all windows. Without
/// room the guide covers an edge of System Settings instead of leaving the
/// screen. The dialogs are in the middle and narrower.
NSPoint oink_permission_guide_origin(NSRect settings, NSRect visible, NSSize size, bool beside) {
    const CGFloat margin = 8, gap = 10;
    CGFloat x, y;
    if (beside) {
        CGFloat left = NSMinX(settings) - NSMinX(visible), right = NSMaxX(visible) - NSMaxX(settings);
        BOOL onRight = right >= gap + size.width + margin || right >= left;
        x = onRight ? NSMaxX(settings) + gap : NSMinX(settings) - gap - size.width;
        y = NSMaxY(settings) - size.height;
    } else {
        CGFloat sidebar = NSWidth(settings) >= 600 ? 222 : 0;
        x = NSMinX(settings) + sidebar + (NSWidth(settings) - sidebar - size.width) / 2;
        y = NSMinY(settings) - gap - size.height;
    }
    x = MAX(MIN(x, NSMaxX(visible) - margin - size.width), NSMinX(visible) + margin);
    y = MAX(MIN(y, NSMaxY(visible) - margin - size.height), NSMinY(visible) + margin);
    return NSMakePoint(round(x), round(y));
}

/// The dialogs of macOS 27.3 differ in shape: the confirmation is about 260
/// wide, the question about the scope 540 x 340, the notices 540 x 940. Only a
/// file picker is wider.
int oink_permission_guide_scene(NSSize dialog) {
    if (dialog.width < 400) return CONFIRM;
    if (dialog.width >= 600) return CHOOSE;
    return dialog.height > dialog.width ? NOTICES : SCOPE;
}

static NSString *text(const char *value) { return value ? [NSString stringWithUTF8String:value] : nil; }
static BOOL reduce_motion(void) { return NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceMotion; }

/// Other processes show some of the dialogs. The names of their executables are
/// the same in every language.
typedef enum { OTHER, ITSELF, PICKER, AUTHENTICATION } OinkOwner;
static OinkOwner owner_of(pid_t process, pid_t settings) {
    if (process == settings) return ITSELF;
    char path[PROC_PIDPATHINFO_MAXSIZE];
    if (proc_pidpath(process, path, sizeof path) <= 0) return OTHER;
    NSString *name = text(path).lastPathComponent;
    if ([name isEqualToString:@"SecurityPrivacyExtension"]) return ITSELF;
    if ([name isEqualToString:@"com.apple.appkit.xpc.openAndSavePanelService"]) return PICKER;
    return [@[@"SecurityAgent", @"coreautha", @"LocalAuthenticationRemoteService"] containsObject:name] ? AUTHENTICATION : OTHER;
}

typedef struct {
    CGWindowID window;  // The main window. 0 while System Settings is not in front.
    NSRect frame;       // Around it and its dialogs, in AppKit coordinates.
    int scene;
} OinkSettings;

static int number_in(NSDictionary *window, CFStringRef key) { return [window[(__bridge id)key] intValue]; }
static CGRect bounds_of(NSDictionary *window) {
    CGRect bounds;
    BOOL visible = [window[(id)kCGWindowAlpha] doubleValue] > 0
        && CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)window[(id)kCGWindowBounds], &bounds);
    return visible ? bounds : CGRectZero;
}

/// `followed` stays the main window as long as it is there, since a file picker
/// can be the wider one.
static OinkSettings look_at_settings(CGWindowID followed) {
    OinkSettings seen = { .scene = LIST };
    pid_t settings = [NSRunningApplication runningApplicationsWithBundleIdentifier:SETTINGS].firstObject.processIdentifier;
    if (settings <= 0 || owner_of(NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier, settings) == OTHER)
        return seen;
    NSArray<NSDictionary *> *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    CGRect all = CGRectZero;
    for (NSDictionary *window in windows) {
        CGRect bounds = bounds_of(window);
        if (number_in(window, kCGWindowOwnerPID) != settings || number_in(window, kCGWindowLayer) != 0
            || bounds.size.width < 320 || bounds.size.height < 240) continue;
        CGWindowID number = number_in(window, kCGWindowNumber);
        if (number != followed && bounds.size.width <= all.size.width) continue;
        seen.window = number;
        all = bounds;
        if (number == followed) break;
    }
    if (!seen.window) return seen;
    const CGFloat page = all.size.width;
    // Front to back, so its dialogs come before the main window.
    for (NSDictionary *window in windows) {
        if ((CGWindowID)number_in(window, kCGWindowNumber) == seen.window) break;
        OinkOwner owner = owner_of(number_in(window, kCGWindowOwnerPID), settings);
        int layer = number_in(window, kCGWindowLayer);
        CGRect bounds = bounds_of(window);
        BOOL menu = owner == ITSELF && layer == NSPopUpMenuWindowLevel;
        if (owner == OTHER || (owner == ITSELF && layer != 0 && !menu)) continue;
        if (!menu && (bounds.size.width < 200 || bounds.size.height < 100)) continue;
        // An extension draws the page in a window of its own, as wide as the main one.
        if (fabs(bounds.size.width - page) < 8) continue;
        if (seen.scene == LIST) seen.scene = menu || owner == PICKER ? CHOOSE
            : owner == AUTHENTICATION ? CONFIRM : oink_permission_guide_scene(bounds.size);
        if (!menu && owner != AUTHENTICATION) all = CGRectUnion(all, bounds);
    }
    // CoreGraphics counts down from the top of the primary screen.
    CGFloat top = NSMaxY(NSScreen.screens.firstObject.frame);
    seen.frame = NSMakeRect(all.origin.x, top - CGRectGetMaxY(all), all.size.width, all.size.height);
    return seen;
}

static NSRect visible_frame(NSRect window) {
    NSScreen *best = NSScreen.screens.firstObject;
    CGFloat most = 0;
    for (NSScreen *screen in NSScreen.screens) {
        NSRect shared = NSIntersectionRect(screen.frame, window);
        if (NSWidth(shared) * NSHeight(shared) > most) { most = NSWidth(shared) * NSHeight(shared); best = screen; }
    }
    return best.visibleFrame;
}

static NSTextField *label(NSString *string, CGFloat size, NSFontWeight weight, NSColor *color) {
    NSTextField *field = [NSTextField wrappingLabelWithString:string ?: @""];
    field.selectable = NO;
    field.font = [NSFont systemFontOfSize:size weight:weight];
    field.textColor = color;
    [field setContentCompressionResistancePriority:NSLayoutPriorityDefaultLow
                                    forOrientation:NSLayoutConstraintOrientationHorizontal];
    return field;
}
static NSImageView *symbol(NSString *name, CGFloat size, NSColor *color) {
    NSImageView *view = [NSImageView imageViewWithImage:
        [NSImage imageWithSystemSymbolName:name accessibilityDescription:nil] ?: [NSImage new]];
    NSImageSymbolConfiguration *look = [NSImageSymbolConfiguration configurationWithPointSize:size weight:NSFontWeightSemibold];
    // A filled circle keeps a white mark on it in dark mode as well.
    if ([name hasSuffix:@".circle.fill"]) look = [look configurationByApplyingConfiguration:
        [NSImageSymbolConfiguration configurationWithPaletteColors:@[NSColor.whiteColor, color]]];
    else view.contentTintColor = color;
    view.symbolConfiguration = look;
    view.accessibilityElement = NO;
    [view setContentHuggingPriority:NSLayoutPriorityRequired forOrientation:NSLayoutConstraintOrientationHorizontal];
    [view setContentCompressionResistancePriority:NSLayoutPriorityRequired
                                   forOrientation:NSLayoutConstraintOrientationHorizontal];
    return view;
}
static NSImageView *app_icon(NSURL *app, CGFloat side) {
    NSImageView *view = [NSImageView imageViewWithImage:[NSWorkspace.sharedWorkspace iconForFile:app.path]];
    [view.widthAnchor constraintEqualToConstant:side].active = YES;
    [view.heightAnchor constraintEqualToConstant:side].active = YES;
    view.accessibilityElement = NO;
    return view;
}

@interface OinkGuidePanel : NSPanel
@end
@implementation OinkGuidePanel
- (BOOL)canBecomeKeyWindow { return NO; }
- (BOOL)canBecomeMainWindow { return NO; }
@end

@interface OinkGuideClose : NSButton
@end
@implementation OinkGuideClose
// Meldow stays in the background, so the first click has to count.
- (BOOL)acceptsFirstMouse:(NSEvent *)event { (void)event; return YES; }
@end

/// Offers the app the way the Finder does. The lists accept that form.
@interface OinkGuideApp : NSObject <NSPasteboardWriting>
@property (copy) NSURL *url;
@end
@implementation OinkGuideApp
- (NSArray<NSPasteboardType> *)writableTypesForPasteboard:(NSPasteboard *)pasteboard {
    (void)pasteboard;
    return @[NSPasteboardTypeFileURL, NSPasteboardTypeURL, @"NSFilenamesPboardType",
             @"com.apple.pasteboard.promised-file-url", NSPasteboardTypeString];
}
- (id)pasteboardPropertyListForType:(NSPasteboardType)type {
    if ([type isEqualToString:@"NSFilenamesPboardType"]) return @[self.url.path];
    return [type isEqualToString:NSPasteboardTypeString] ? self.url.path : self.url.absoluteString;
}
@end

@class OinkPermissionGuide;
@interface OinkGuideCard : NSView <NSDraggingSource>
@property (weak) OinkPermissionGuide *guide;
@property (copy) NSURL *app;
@property (strong) NSEvent *pressed;
@end

@interface OinkPermissionGuide : NSObject
@property uint64_t identifier;
@property void (*closed)(uint64_t);
@property (copy) NSURL *app;
@property (copy) NSString *drag, *title, *hint, *lateHint, *dropped, *missed, *done, *doneHint, *closeLabel;
@property (copy) NSArray<NSString *> *steps;
@property OinkGuideScenes scenes;
@property NSUInteger step;
@property BOOL beside;
@property (strong) OinkGuidePanel *panel;
@property (strong) NSStackView *root;
@property (strong) NSTextField *hintLabel;
@property (strong) NSImageView *mark;
@property (strong) NSView *card;
@property (strong) NSTimer *timer;
@property OinkSettings settings;
@property int scene;
@property BOOL seen, dragging, finished;
@property NSTimeInterval sceneSince, lastSeen, waited, lastTick;
- (void)dragBegan;
- (void)dragEndedAt:(NSPoint)point accepted:(BOOL)accepted;
- (void)nudge;
@end

@implementation OinkGuideCard
- (instancetype)initWithApp:(NSURL *)app label:(NSString *)drag {
    if (!(self = [super initWithFrame:NSZeroRect])) return nil;
    self.app = app;
    NSString *name = [NSFileManager.defaultManager displayNameAtPath:app.path].stringByDeletingPathExtension;
    NSTextField *title = label(name, 13.5, NSFontWeightSemibold, NSColor.labelColor);
    NSTextField *detail = label(drag, 12, NSFontWeightRegular, NSColor.secondaryLabelColor);
    NSStackView *texts = [NSStackView stackViewWithViews:@[title, detail]];
    texts.orientation = NSUserInterfaceLayoutOrientationVertical;
    texts.alignment = NSLayoutAttributeLeading;
    texts.spacing = 1;
    NSImageView *grip = symbol(@"hand.draw", 17, NSColor.secondaryLabelColor);
    NSStackView *row = [NSStackView stackViewWithViews:@[app_icon(app, 44), texts, grip]];
    row.distribution = NSStackViewDistributionFill;
    row.spacing = 11;
    row.edgeInsets = NSEdgeInsetsMake(8, 10, 8, 16);
    row.translatesAutoresizingMaskIntoConstraints = NO;
    [texts setHuggingPriority:NSLayoutPriorityDefaultLow - 1 forOrientation:NSLayoutConstraintOrientationHorizontal];
    [self addSubview:row];
    [NSLayoutConstraint activateConstraints:@[
        [row.leadingAnchor constraintEqualToAnchor:self.leadingAnchor],
        [row.trailingAnchor constraintEqualToAnchor:self.trailingAnchor],
        [row.topAnchor constraintEqualToAnchor:self.topAnchor],
        [row.bottomAnchor constraintEqualToAnchor:self.bottomAnchor],
    ]];
    [self addTrackingArea:[[NSTrackingArea alloc] initWithRect:NSZeroRect
        options:NSTrackingCursorUpdate | NSTrackingActiveAlways | NSTrackingInVisibleRect owner:self userInfo:nil]];
    self.accessibilityElement = YES;
    self.accessibilityRole = NSAccessibilityImageRole;
    self.accessibilityLabel = [NSString stringWithFormat:@"%@, %@", name, drag];
    return self;
}
- (void)drawRect:(NSRect)dirty {
    (void)dirty;
    NSBezierPath *shape = [NSBezierPath bezierPathWithRoundedRect:NSInsetRect(self.bounds, .75, .75) xRadius:11 yRadius:11];
    [[NSColor.controlBackgroundColor colorWithAlphaComponent:.72] setFill];
    [shape fill];
    shape.lineWidth = 1.5;
    [shape setLineDash:(CGFloat[]){5, 4} count:2 phase:0];
    [[NSColor.controlAccentColor colorWithAlphaComponent:.75] setStroke];
    [shape stroke];
}
// The labels and the icon are part of one handle.
- (NSView *)hitTest:(NSPoint)point { return NSPointInRect([self convertPoint:point fromView:self.superview], self.bounds) ? self : nil; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { (void)event; return YES; }
- (BOOL)mouseDownCanMoveWindow { return NO; }
- (void)cursorUpdate:(NSEvent *)event { (void)event; [NSCursor.openHandCursor set]; }
- (void)mouseDown:(NSEvent *)event { self.pressed = event; }
- (void)mouseUp:(NSEvent *)event {
    (void)event;
    // A click does nothing by itself. Show the movement that does.
    if (self.pressed) [self.guide nudge];
    self.pressed = nil;
}
- (void)mouseDragged:(NSEvent *)event {
    NSEvent *start = self.pressed;
    if (!start) return;
    NSPoint from = start.locationInWindow, to = event.locationInWindow;
    if (hypot(to.x - from.x, to.y - from.y) < 3) return;
    self.pressed = nil;
    OinkGuideApp *offer = [OinkGuideApp new];
    offer.url = self.app;
    // A file picker takes a plain file.
    NSDraggingItem *item = [[NSDraggingItem alloc] initWithPasteboardWriter:self.guide.beside ? self.app : offer];
    const CGFloat side = 60;
    NSPoint at = [self convertPoint:to fromView:nil];
    [item setDraggingFrame:NSMakeRect(at.x - side / 2, at.y - side / 2, side, side)
                  contents:[NSWorkspace.sharedWorkspace iconForFile:self.app.path]];
    NSDraggingSession *session = [self beginDraggingSessionWithItems:@[item] event:event source:self];
    session.animatesToStartingPositionsOnCancelOrFail = YES;
    session.draggingFormation = NSDraggingFormationNone;
}
- (NSDragOperation)draggingSession:(NSDraggingSession *)session
        sourceOperationMaskForDraggingContext:(NSDraggingContext)context {
    (void)session; (void)context;
    return self.guide.beside ? NSDragOperationCopy | NSDragOperationGeneric : NSDragOperationCopy;
}
- (BOOL)ignoreModifierKeysForDraggingSession:(NSDraggingSession *)session { (void)session; return YES; }
- (void)draggingSession:(NSDraggingSession *)session willBeginAtPoint:(NSPoint)point {
    (void)session; (void)point;
    [self.guide dragBegan];
}
- (void)draggingSession:(NSDraggingSession *)session endedAtPoint:(NSPoint)point operation:(NSDragOperation)operation {
    (void)session;
    [self.guide dragEndedAt:point accepted:operation != NSDragOperationNone];
}
@end

@implementation OinkPermissionGuide
- (CGFloat)width { return self.beside ? 304 : 452; }
- (NSView *)stepRow:(NSUInteger)index {
    BOOL current = index == self.step;
    NSString *name = index < self.step ? @"checkmark.circle"
        : [NSString stringWithFormat:@"%lu.circle%@", (unsigned long)index + 1, current ? @".fill" : @""];
    NSImageView *digit = symbol(name, 14, current ? NSColor.controlAccentColor : NSColor.secondaryLabelColor);
    NSTextField *line = label(self.steps[index], 12.5, NSFontWeightRegular, current ? NSColor.labelColor : NSColor.secondaryLabelColor);
    line.preferredMaxLayoutWidth = self.width - 2 * INSET - 44;
    NSStackView *row = [NSStackView stackViewWithViews:@[digit, line]];
    row.alignment = NSLayoutAttributeFirstBaseline;
    row.spacing = 8;
    row.edgeInsets = NSEdgeInsetsMake(6, 8, 6, 8);
    [NSLayoutConstraint activateConstraints:@[
        [digit.widthAnchor constraintEqualToConstant:20],
        // Aligned at the first line, the row does not go around the others by itself.
        [line.bottomAnchor constraintEqualToAnchor:row.bottomAnchor constant:-row.edgeInsets.bottom]]];
    if (current) {
        row.wantsLayer = YES;
        row.layer.cornerRadius = 9;
        row.layer.backgroundColor = [NSColor.controlAccentColor colorWithAlphaComponent:.14].CGColor;
    }
    return row;
}
- (NSStackView *)content {
    self.mark = self.finished ? symbol(@"checkmark.circle.fill", 18, NSColor.systemGreenColor)
        : self.steps ? app_icon(self.app, 22)
        : symbol(self.drag ? @"arrow.up.circle.fill" : @"hand.point.up.left.fill", 18, NSColor.controlAccentColor);
    self.mark.wantsLayer = YES;
    NSTextField *heading = label(self.title, 13.5, NSFontWeightSemibold, NSColor.labelColor);
    heading.preferredMaxLayoutWidth = self.width - 2 * INSET - 62;
    OinkGuideClose *close = [OinkGuideClose buttonWithImage:
        [NSImage imageWithSystemSymbolName:@"xmark" accessibilityDescription:self.closeLabel] ?: [NSImage new]
        target:self action:@selector(dismiss)];
    close.bordered = NO;
    close.contentTintColor = NSColor.secondaryLabelColor;
    close.symbolConfiguration = [NSImageSymbolConfiguration configurationWithPointSize:11 weight:NSFontWeightSemibold];
    close.accessibilityLabel = self.closeLabel;
    close.toolTip = self.closeLabel;
    [NSLayoutConstraint activateConstraints:@[
        [close.widthAnchor constraintEqualToConstant:22], [close.heightAnchor constraintEqualToConstant:22]]];
    NSStackView *header = [NSStackView stackViewWithViews:@[self.mark, heading, close]];
    header.spacing = 8;
    [heading setContentHuggingPriority:NSLayoutPriorityDefaultLow - 1
                        forOrientation:NSLayoutConstraintOrientationHorizontal];

    NSMutableArray<NSView *> *rows = [NSMutableArray arrayWithObject:header];
    for (NSUInteger index = 0; index < self.steps.count; index++) [rows addObject:[self stepRow:index]];
    self.card = nil;
    // Where only a file picker takes the app, offer it when the picker can be open.
    if (self.drag && (!self.steps || self.step == self.scenes.step[CHOOSE])) {
        OinkGuideCard *card = [[OinkGuideCard alloc] initWithApp:self.app label:self.drag];
        card.guide = self;
        self.card = card;
        [rows insertObject:card atIndex:self.steps ? self.step + 2 : 1];
    }
    self.hintLabel = label(self.hint, 11.5, NSFontWeightRegular, NSColor.secondaryLabelColor);
    self.hintLabel.preferredMaxLayoutWidth = self.width - 2 * INSET;
    self.hintLabel.hidden = !self.hint;
    [rows addObject:self.hintLabel];

    NSStackView *root = [NSStackView stackViewWithViews:rows];
    root.orientation = NSUserInterfaceLayoutOrientationVertical;
    root.alignment = NSLayoutAttributeLeading;
    root.spacing = self.steps ? 4 : 10;
    root.edgeInsets = NSEdgeInsetsMake(12, INSET, 13, INSET);
    if (self.steps) {
        [root setCustomSpacing:8 afterView:header];
        [root setCustomSpacing:9 afterView:rows[rows.count - 2]];
    }
    root.translatesAutoresizingMaskIntoConstraints = NO;
    for (NSView *row in rows) [row.widthAnchor constraintEqualToAnchor:root.widthAnchor constant:-2 * INSET].active = YES;
    [root.widthAnchor constraintEqualToConstant:self.width].active = YES;
    return root;
}
- (void)build {
    if (!self.panel) {
        OinkGuidePanel *panel = [[OinkGuidePanel alloc] initWithContentRect:NSMakeRect(0, 0, self.width, 100)
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        panel.opaque = NO;
        panel.backgroundColor = NSColor.clearColor;
        panel.hasShadow = YES;
        panel.level = NSFloatingWindowLevel;
        panel.hidesOnDeactivate = NO;
        panel.canHide = NO;
        panel.releasedWhenClosed = NO;
        panel.animationBehavior = NSWindowAnimationBehaviorNone;
        panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces
            | NSWindowCollectionBehaviorFullScreenAuxiliary | NSWindowCollectionBehaviorIgnoresCycle;
        panel.title = @"Meldow";
        const CGFloat radius = 16;
        NSVisualEffectView *back = [NSVisualEffectView new];
        back.material = NSVisualEffectMaterialPopover;
        back.state = NSVisualEffectStateActive;
        NSImage *mask = [NSImage imageWithSize:NSMakeSize(2 * radius + 1, 2 * radius + 1) flipped:NO
            drawingHandler:^BOOL(NSRect rect) {
                [[NSBezierPath bezierPathWithRoundedRect:rect xRadius:radius yRadius:radius] fill];
                return YES;
            }];
        mask.capInsets = NSEdgeInsetsMake(radius, radius, radius, radius);
        mask.resizingMode = NSImageResizingModeStretch;
        back.maskImage = mask;
        panel.contentView = back;
        self.panel = panel;
    }
    [self.root removeFromSuperview];
    self.root = [self content];
    NSView *back = self.panel.contentView;
    [back addSubview:self.root];
    [NSLayoutConstraint activateConstraints:@[
        [self.root.leadingAnchor constraintEqualToAnchor:back.leadingAnchor],
        [self.root.topAnchor constraintEqualToAnchor:back.topAnchor]]];
}
- (void)bounce {
    if (self.steps || reduce_motion()) return;
    CABasicAnimation *move = [CABasicAnimation animationWithKeyPath:@"transform.translation.y"];
    move.fromValue = @(-1.5);
    move.toValue = @2.5;
    move.duration = .62;
    move.autoreverses = YES;
    move.repeatCount = HUGE_VALF;
    move.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseInEaseOut];
    [self.mark.layer addAnimation:move forKey:@"bounce"];
}
- (void)place {
    [self.root layoutSubtreeIfNeeded];
    NSRect settings = self.settings.frame;
    NSSize size = NSMakeSize(self.width, ceil(self.root.fittingSize.height));
    NSRect frame = { oink_permission_guide_origin(settings, visible_frame(settings), size, self.beside), size };
    if (NSEqualRects(frame, self.panel.frame)) return;
    [self.panel setFrame:frame display:YES];
    [self.panel invalidateShadow];
}
- (void)reveal {
    if (self.panel.isVisible) return;
    [self place];
    self.panel.alphaValue = 0;
    [self.panel orderFrontRegardless];
    [self bounce];
    [NSAnimationContext runAnimationGroup:^(NSAnimationContext *context) {
        context.duration = reduce_motion() ? 0 : .2;
        self.panel.animator.alphaValue = 1;
    }];
}
- (void)hide {
    if (self.panel.isVisible) [self.panel orderOut:nil];
}
/// Marks the step that belongs to what System Settings shows now.
- (void)follow:(int)scene at:(NSTimeInterval)now {
    if (scene != self.scene) {
        self.scene = scene;
        self.sceneSince = now;
    }
    // Windows change their size while they open, and one dialog follows the
    // other after a gap.
    if (!self.steps || now - self.sceneSince < (scene == LIST ? 1.5 : .3)) return;
    // A file picker is not always reported, so the choice of the app stays until
    // something follows it.
    if (scene == LIST && self.step == self.scenes.step[CHOOSE]) return;
    if (self.step == self.scenes.step[scene]) return;
    self.step = self.scenes.step[scene];
    [self build];
    [self place];
    [self announce:self.steps[self.step]];
}
/// Runs often enough to follow a moving window, and rarely while hidden.
- (void)tick {
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime, passed = now - self.lastTick, next = .1;
    self.lastTick = now;
    OinkSettings settings;
    if (self.dragging) {
        // The window has to stay where the drag began.
        self.lastSeen = now;
    } else if ((settings = look_at_settings(self.settings.window)).window) {
        BOOL moved = !NSEqualRects(settings.frame, self.settings.frame);
        self.settings = settings;
        if (moved) {
            [self place];
            next = 1. / 60;
        }
        [self follow:settings.scene at:now];
        [self reveal];
        self.seen = YES;
        self.lastSeen = now;
        self.waited += passed;
        if (self.waited > (self.beside ? 90 : 20) && self.lateHint && !self.finished) {
            self.hint = self.lateHint;
            self.lateHint = nil;
            [self say:self.hint];
        }
    } else {
        [self hide];
        next = .4;
        // Closing System Settings ends the guide. In the background it may wait
        // for a while, and a first start of System Settings takes some seconds.
        BOOL running = [NSRunningApplication runningApplicationsWithBundleIdentifier:SETTINGS].count > 0;
        if (now - self.lastSeen > (running ? 600 : self.seen ? 1 : 20)) { [self dismiss]; return; }
    }
    atomic_store(&showing, self.panel.isVisible);
    [self schedule:next];
}
- (void)schedule:(NSTimeInterval)delay {
    [self.timer invalidate];
    __weak OinkPermissionGuide *weak = self;
    self.timer = [NSTimer timerWithTimeInterval:delay repeats:NO block:^(NSTimer *timer) { (void)timer; [weak tick]; }];
    [NSRunLoop.mainRunLoop addTimer:self.timer forMode:NSRunLoopCommonModes];
}
- (void)announce:(NSString *)message {
    if (message) NSAccessibilityPostNotificationWithUserInfo(self.panel, NSAccessibilityAnnouncementRequestedNotification,
        @{NSAccessibilityAnnouncementKey: message, NSAccessibilityPriorityKey: @(NSAccessibilityPriorityHigh)});
}
- (void)say:(NSString *)message {
    self.hintLabel.stringValue = message ?: @"";
    self.hintLabel.hidden = !message;
    if (self.panel.isVisible) [self place];
    [self announce:message];
}
- (void)start {
    self.lastTick = self.lastSeen = NSProcessInfo.processInfo.systemUptime;
    [self build];
    if (self.panel.isVisible) { [self place]; [self bounce]; }
    [self announce:[@[self.title, self.steps.firstObject ?: self.drag ?: @""] componentsJoinedByString:@". "]];
    [self tick];
}
- (void)dragBegan {
    self.dragging = YES;
    // The guide may cover a part of the list. Let the drop through.
    self.panel.ignoresMouseEvents = YES;
    self.panel.animator.alphaValue = .45;
}
- (void)dragEndedAt:(NSPoint)point accepted:(BOOL)accepted {
    self.dragging = NO;
    self.panel.ignoresMouseEvents = NO;
    self.panel.animator.alphaValue = 1;
    if (self.finished) return;
    // Another app can accept the drop as well, for example the Finder. The place
    // of a file picker is not always known.
    BOOL inside = self.beside || NSPointInRect(point, self.settings.frame);
    [self say:accepted && inside ? self.dropped : self.missed];
}
- (void)nudge {
    if (reduce_motion() || !self.card) return;
    self.card.wantsLayer = YES;
    CAKeyframeAnimation *move = [CAKeyframeAnimation animationWithKeyPath:@"transform.translation.y"];
    move.values = @[@0, @9, @0, @5, @0];
    move.duration = .5;
    [self.card.layer addAnimation:move forKey:@"nudge"];
}
- (void)finish {
    if (self.finished) return;
    self.finished = YES;
    self.title = self.done;
    self.steps = nil;
    self.drag = nil;
    self.hint = self.doneHint;
    [self build];
    if (self.panel.isVisible) [self place];
    [self announce:self.done];
}
- (void)dismiss {
    void (*closed)(uint64_t) = self.closed;
    [self end];
    if (closed) closed(self.identifier);
}
- (void)end {
    self.closed = NULL;
    [self.timer invalidate];
    self.timer = nil;
    atomic_store(&showing, false);
    OinkGuidePanel *panel = self.panel;
    if (!panel.isVisible || reduce_motion()) { [panel orderOut:nil]; return; }
    [NSAnimationContext runAnimationGroup:^(NSAnimationContext *context) {
        context.duration = .16;
        panel.animator.alphaValue = 0;
    } completionHandler:^{ [panel orderOut:nil]; }];
}
@end

// Main thread only.
static OinkPermissionGuide *current;

/// Shows the guide for one grant and replaces an open one. `closed` runs on the
/// main thread when the person closes it or System Settings goes away.
void oink_permission_guide_show(uint64_t identifier, const char *app, const OinkPermissionGuideText *texts,
                                void (*closed)(uint64_t)) {
    OinkPermissionGuide *guide = [OinkPermissionGuide new];
    guide.identifier = identifier;
    guide.closed = closed;
    guide.app = [NSURL fileURLWithPath:text(app) isDirectory:YES];
    guide.title = text(texts->title);
    guide.steps = [text(texts->steps) componentsSeparatedByString:@"\n"];
    guide.beside = guide.steps != nil;
    guide.scenes = texts->scenes;
    guide.drag = text(texts->drag);
    guide.hint = text(texts->hint);
    guide.lateHint = text(texts->late_hint);
    guide.dropped = text(texts->dropped);
    guide.missed = text(texts->missed);
    guide.done = text(texts->done);
    guide.doneHint = text(texts->done_hint);
    guide.closeLabel = text(texts->close);
    dispatch_async(dispatch_get_main_queue(), ^{
        // One window for a chain of grants: the next one takes it over.
        guide.panel = current.panel;
        guide.settings = current.settings;
        guide.seen = current.seen;
        current.panel = nil;
        [current end];
        current = guide;
        [guide start];
    });
}

void oink_permission_guide_finish(uint64_t identifier) {
    dispatch_async(dispatch_get_main_queue(), ^{ if (current.identifier == identifier) [current finish]; });
}

void oink_permission_guide_close(uint64_t identifier) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (current.identifier != identifier) return;
        [current end];
        current = nil;
    });
}

/// The person can only act while the guide shows, so nothing else needs checks.
bool oink_permission_guide_showing(void) { return atomic_load(&showing); }
