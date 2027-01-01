// Throwaway: what the accessibility interface of this Mac says. Every call prints one JSON value.
#import <Cocoa/Cocoa.h>

static id ax(id element, NSString *name) {
    CFTypeRef value = NULL;
    if (!element || AXUIElementCopyAttributeValue((__bridge AXUIElementRef)element, (__bridge CFStringRef)name, &value) != kAXErrorSuccess) return nil;
    return CFBridgingRelease(value);
}

static NSString *words(id element, NSString *name) {
    id value = ax(element, name);
    return [value isKindOfClass:NSString.class] ? value : @"";
}

static NSArray *children(id element) {
    id value = ax(element, NSAccessibilityChildrenAttribute);
    return [value isKindOfClass:NSArray.class] ? value : @[];
}

static NSArray *frame(id element) {
    CGPoint at = CGPointZero;
    CGSize size = CGSizeZero;
    id place = ax(element, NSAccessibilityPositionAttribute), extent = ax(element, NSAccessibilitySizeAttribute);
    if (!place || !extent) return @[];
    AXValueGetValue((__bridge AXValueRef)place, kAXValueTypeCGPoint, &at);
    AXValueGetValue((__bridge AXValueRef)extent, kAXValueTypeCGSize, &size);
    return @[ @(at.x), @(at.y), @(size.width), @(size.height) ];
}

static id told(id element) {
    if (!element) return nil;
    return @{ @"role": words(element, NSAccessibilityRoleAttribute), @"title": words(element, NSAccessibilityTitleAttribute),
              @"about": words(element, NSAccessibilityDescriptionAttribute), @"frame": frame(element) };
}

// By a part of the title, or by the kind: the system's own mark on a shared window is a dialog too.
static NSArray *windows_of(pid_t pid, NSString *title) {
    NSMutableArray *all = [NSMutableArray array];
    id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    for (id window in ax(app, NSAccessibilityWindowsAttribute))
        if ([words(window, NSAccessibilityTitleAttribute) containsString:title] || [words(window, NSAccessibilitySubroleAttribute) isEqual:title]) [all addObject:window];
    return all;
}

static id find(id element, NSString *role, NSString *name, int deep) {
    if (!element) return nil;
    if ([words(element, NSAccessibilityRoleAttribute) isEqual:role]
        && (!name.length || [words(element, NSAccessibilityTitleAttribute) isEqual:name] || [words(element, NSAccessibilityDescriptionAttribute) isEqual:name])) return element;
    if (deep) for (id child in children(element)) {
        id found = find(child, role, name, deep - 1);
        if (found) return found;
    }
    return nil;
}

static NSArray *parts_of(id element, int deep) {
    NSMutableArray *all = [NSMutableArray array];
    for (id child in children(element)) {
        if (all.count == 24) break;
        NSString *name = [NSString stringWithFormat:@"%@ '%@'", words(child, NSAccessibilityRoleAttribute), words(child, NSAccessibilityTitleAttribute)];
        [all addObject:deep ? @{ name: parts_of(child, deep - 1) } : (id)name];
    }
    return all;
}

static NSArray *windows(pid_t pid) {
    NSMutableArray *all = [NSMutableArray array];
    CGWindowListOption which = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    for (NSDictionary *w in CFBridgingRelease(CGWindowListCopyWindowInfo(which, kCGNullWindowID))) {
        CGRect r;
        if ([w[(id)kCGWindowOwnerPID] intValue] != pid || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)w[(id)kCGWindowBounds], &r)) continue;
        [all addObject:@{ @"n": w[(id)kCGWindowNumber], @"layer": w[(id)kCGWindowLayer], @"title": w[(id)kCGWindowName] ?: @"",
                          @"frame": @[ @(r.origin.x), @(r.origin.y), @(r.size.width), @(r.size.height) ] }];
    }
    return all;
}

// Every change of place of a program's windows, also of those that no list has: a question asked
// again and again by a process of its own comes too late for a full screen that ends at once.
static NSDictionary *watch(pid_t pid, double ms) {
    NSDictionary *last = @{};
    NSMutableArray *steps = [NSMutableArray array];
    NSDate *began = NSDate.date;
    int samples = 0;
    while (-began.timeIntervalSinceNow * 1000 < ms && steps.count < 300) {
        @autoreleasepool {
            int at = (int)(-began.timeIntervalSinceNow * 1000);
            NSMutableDictionary *now = [NSMutableDictionary dictionary];
            for (NSDictionary *w in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionAll, kCGNullWindowID))) {
                CGRect r;
                if ([w[(id)kCGWindowOwnerPID] intValue] != pid || [w[(id)kCGWindowLayer] intValue] || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)w[(id)kCGWindowBounds], &r)) continue;
                now[w[(id)kCGWindowNumber]] = [NSString stringWithFormat:@"%.0f,%.0f %.0fx%.0f%@", r.origin.x, r.origin.y, r.size.width, r.size.height, [w[(id)kCGWindowIsOnscreen] boolValue] ? @"" : @" not on screen"];
            }
            for (id n in [NSSet setWithArray:[now.allKeys arrayByAddingObjectsFromArray:last.allKeys]])
                if (![now[n] isEqual:last[n]]) [steps addObject:[NSString stringWithFormat:@"%d ms %@: %@", at, n, now[n] ?: @"gone"]];
            last = now;
            samples++;
        }
        usleep(12000);
    }
    return @{ @"samples": @(samples), @"steps": steps };
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        NSString *what = argc > 1 ? @(argv[1]) : @"";
        NSString *(^word)(int) = ^NSString *(int n) { return argc > n ? @(argv[n]) : @""; };
        pid_t pid = word(2).intValue;
        NSArray *named = argc > 3 && ![what isEqual:@"watch"] ? windows_of(pid, word(3)) : @[];
        id value = nil, window = named.firstObject;
        if ([what isEqual:@"text"]) value = words(find(window, NSAccessibilityTextAreaRole, @"", 6), NSAccessibilityValueAttribute);
        if ([what isEqual:@"find"]) for (id one in named) value = value ?: told(find(one, word(4), word(5), 24));
        // place <pid> <title> <x> <y>
        if ([what isEqual:@"place"] && window) {
            CGPoint to = CGPointMake(word(4).doubleValue, word(5).doubleValue);
            id place = CFBridgingRelease(AXValueCreate(kAXValueTypeCGPoint, &to));
            value = @(AXUIElementSetAttributeValue((__bridge AXUIElementRef)window, kAXPositionAttribute, (__bridge CFTypeRef)place));
        }
        if ([what isEqual:@"tree"]) {
            NSMutableArray *all = [NSMutableArray array];
            for (id one in ax(CFBridgingRelease(AXUIElementCreateApplication(pid)), NSAccessibilityWindowsAttribute))
                [all addObject:@{ @"window": told(one), @"kind": words(one, NSAccessibilitySubroleAttribute), @"parts": parts_of(one, 3) }];
            value = all;
        }
        if ([what isEqual:@"light"]) value = told(ax(window, word(4)));
        if ([what isEqual:@"title"] && window) value = words(window, NSAccessibilityTitleAttribute);
        if ([what isEqual:@"press"] && window)
            value = @(AXUIElementPerformAction((__bridge AXUIElementRef)ax(window, word(4)), kAXPressAction));
        if ([what isEqual:@"windows"]) value = windows(pid);
        if ([what isEqual:@"state"] && window) {
            NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
            value = @{ @"minimized": ax(window, NSAccessibilityMinimizedAttribute) ?: @0, @"full": ax(window, @"AXFullScreen") ?: @0,
                       @"main": ax(window, NSAccessibilityMainAttribute) ?: @0, @"frame": frame(window), @"front": @(front.processIdentifier == pid),
                       @"hidden": ax(CFBridgingRelease(AXUIElementCreateApplication(pid)), NSAccessibilityHiddenAttribute) ?: @0 };
        }
        if ([what isEqual:@"watch"]) value = watch(pid, word(3).doubleValue);
        if ([what isEqual:@"full"] && window)
            value = @(AXUIElementSetAttributeValue((__bridge AXUIElementRef)window, CFSTR("AXFullScreen"), kCFBooleanTrue));
        // The shortcut of an entry of the menu bar: entry <pid> - <name>
        if ([what isEqual:@"entry"]) {
            id item = find(ax(CFBridgingRelease(AXUIElementCreateApplication(pid)), NSAccessibilityMenuBarAttribute), NSAccessibilityMenuItemRole, word(4), 4);
            if (item) value = @{ @"char": words(item, @"AXMenuItemCmdChar"), @"with": ax(item, @"AXMenuItemCmdModifiers") ?: @0, @"enabled": ax(item, NSAccessibilityEnabledAttribute) ?: @0 };
        }
        if ([what isEqual:@"leave"] && window)
            value = @(AXUIElementSetAttributeValue((__bridge AXUIElementRef)window, CFSTR("AXFullScreen"), kCFBooleanFalse));
        // An entry of an open menu: under <x> <y> <width> <height> <name>
        if ([what isEqual:@"under"]) {
            id everything = CFBridgingRelease(AXUIElementCreateSystemWide());
            double x = word(2).doubleValue + word(4).doubleValue / 2, y = word(3).doubleValue;
            for (double down = 4; down < word(5).doubleValue && !value; down += 5) {
                AXUIElementRef at = NULL;
                if (AXUIElementCopyElementAtPosition((__bridge AXUIElementRef)everything, (float)x, (float)(y + down), &at) != kAXErrorSuccess) continue;
                id element = CFBridgingRelease(at);
                if ([words(element, NSAccessibilityTitleAttribute) isEqual:word(6)]) value = told(element);
            }
        }
        NSData *data = [NSJSONSerialization dataWithJSONObject:value ?: NSNull.null options:NSJSONWritingFragmentsAllowed error:NULL];
        printf("%s\n", [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding].UTF8String);
    }
    return 0;
}
