// Throwaway: the text of a window of this Mac. Every call prints one JSON value.
#import <Cocoa/Cocoa.h>

static id ax(id element, NSString *name) {
    CFTypeRef value = NULL;
    if (!element || AXUIElementCopyAttributeValue((__bridge AXUIElementRef)element, (__bridge CFStringRef)name, &value) != kAXErrorSuccess) return nil;
    return CFBridgingRelease(value);
}

static id area_of(id element, int deep) {
    if ([ax(element, NSAccessibilityRoleAttribute) isEqual:NSAccessibilityTextAreaRole]) return element;
    if (deep) for (id child in ax(element, NSAccessibilityChildrenAttribute)) {
        id found = area_of(child, deep - 1);
        if (found) return found;
    }
    return nil;
}

// <what> <pid> <start of the title> ...
int main(int argc, const char **argv) {
    @autoreleasepool {
        NSString *(^word)(int) = ^NSString *(int n) { return argc > n ? @(argv[n]) : @""; };
        NSString *what = word(1);
        id app = CFBridgingRelease(AXUIElementCreateApplication(word(2).intValue)), area = nil, value = nil;
        for (id window in ax(app, NSAccessibilityWindowsAttribute)) {
            NSString *title = ax(window, NSAccessibilityTitleAttribute);
            if (!area && [title hasPrefix:word(3)]) area = area_of(window, 6);
        }
        if (area && [what isEqual:@"text"]) value = ax(area, NSAccessibilityValueAttribute);
        if (area && [what isEqual:@"chosen"]) value = ax(area, NSAccessibilitySelectedTextAttribute);
        if (area && [what isEqual:@"write"]) {
            NSString *text = word(4);
            value = @(AXUIElementSetAttributeValue((__bridge AXUIElementRef)area, kAXValueAttribute, (__bridge CFTypeRef)text));
        }
        if (area && [what isEqual:@"place"]) {
            CFRange range = CFRangeMake(word(4).intValue, word(5).intValue);
            id asked = CFBridgingRelease(AXValueCreate(kAXValueTypeCFRange, &range));
            CFTypeRef said = NULL;
            CGRect r = CGRectZero;
            if (AXUIElementCopyParameterizedAttributeValue((__bridge AXUIElementRef)area, kAXBoundsForRangeParameterizedAttribute, (__bridge CFTypeRef)asked, &said) == kAXErrorSuccess) {
                AXValueGetValue((AXValueRef)said, kAXValueTypeCGRect, &r);
                CFRelease(said);
                value = @{ @"frame": @[ @(r.origin.x), @(r.origin.y), @(r.size.width), @(r.size.height) ] };
            }
        }
        NSData *data = [NSJSONSerialization dataWithJSONObject:value ?: NSNull.null options:NSJSONWritingFragmentsAllowed error:NULL];
        printf("%s\n", [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding].UTF8String);
    }
    return 0;
}
