// mac-desk.m, for mac.py: a high-resolution screen for a Mac that has none, and
// what is on it.
//   desk screen WIDTH HEIGHT  adds a screen of that many points at 2x, makes it
//                             the main one and keeps it until this program ends
//   desk backdrop FILE        shows a wallpaper at the desktop's level, under every
//                             window, in the version for the system's appearance
//   desk windows PID          each window's number, layer, place and size
//   desk above NUMBER         every window that lies over that one: its layer,
//                             place, size and owner
//   desk settings             whether transparency is reduced, whether motion is,
//                             and whether photographs of the screen are allowed
//   desk front                the process whose app is the active one
//   desk pointer X Y          moves the pointer
//   desk click X Y            clicks there
//   desk up X Y               turns the wheel up there
//   desk choose FILE          names it in the dialog that asks for a file
//   desk escape               presses Escape
#import <Cocoa/Cocoa.h>
#import <ImageIO/ImageIO.h>
#import <QuartzCore/QuartzCore.h>
// Not in the headers of the SDK. As Chromium's tests declare them
// (ui/display/mac/test/virtual_display_util_mac.mm).
@interface CGVirtualDisplayDescriptor : NSObject
@property(nonatomic) unsigned int vendorID, productID, serialNum, maxPixelsWide, maxPixelsHigh;
@property(strong, nonatomic) NSString *name;
@property(nonatomic) CGSize sizeInMillimeters;
@property(nonatomic) CGPoint redPrimary, greenPrimary, bluePrimary, whitePoint;
@property(strong, nonatomic) id queue;
@end
@interface CGVirtualDisplayMode : NSObject
- (id)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)rate;
@end
@interface CGVirtualDisplaySettings : NSObject
@property(strong, nonatomic) NSArray *modes;
@property(nonatomic) unsigned int hiDPI;
@end
@interface CGVirtualDisplay : NSObject
@property(readonly, nonatomic) unsigned int displayID;
- (id)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
@end
static void settle(double seconds) { [NSRunLoop.mainRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:seconds]]; }
static int fail(NSString *words) { fprintf(stderr, "%s\n", words.UTF8String); return 1; }

static void press(CGKeyCode key, CGEventFlags with) {
    for (int down = 1; down >= 0; down--) {
        CGEventRef one = CGEventCreateKeyboardEvent(NULL, key, down);
        CGEventSetFlags(one, with);
        CGEventPost(kCGHIDEventTap, one);
        CFRelease(one);
        settle(0.1);
    }
}

// Makes the added screen the main one, at 2x. This runs in a process of its own:
// on macOS 27 the one that added a screen gets no modes for it.
static int arrange(CGDirectDisplayID mine, unsigned width, unsigned height) {
    NSArray *modes = CFBridgingRelease(CGDisplayCopyAllDisplayModes(
        mine, (__bridge CFDictionaryRef) @{(__bridge id)kCGDisplayShowDuplicateLowResolutionModes : @YES}));
    CGDisplayModeRef sharp = NULL;
    for (id one in modes) {
        CGDisplayModeRef mode = (__bridge CGDisplayModeRef)one;
        printf("mode %zux%zu points, %zux%zu pixels\n", CGDisplayModeGetWidth(mode), CGDisplayModeGetHeight(mode),
               CGDisplayModeGetPixelWidth(mode), CGDisplayModeGetPixelHeight(mode));
        if (CGDisplayModeGetWidth(mode) == width && CGDisplayModeGetPixelWidth(mode) == 2 * width) sharp = mode;
    }
    if (!sharp) return fail(modes.count ? @"the virtual screen has no 2x mode" : @"the virtual screen has no modes yet");
    CGDisplayConfigRef change;
    CGBeginDisplayConfiguration(&change);
    CGConfigureDisplayWithDisplayMode(change, mine, sharp, NULL);
    CGConfigureDisplayOrigin(change, mine, 0, 0);
    CGDirectDisplayID all[16];
    uint32_t count = 0;
    CGGetActiveDisplayList(16, all, &count);
    int x = (int)width;
    for (uint32_t i = 0; i < count; i++) {
        if (all[i] == mine) continue;
        CGConfigureDisplayOrigin(change, all[i], x, 0);
        x += (int)CGDisplayPixelsWide(all[i]);
    }
    if (CGCompleteDisplayConfiguration(change, kCGConfigureForSession) != kCGErrorSuccess)
        return fail(@"macOS refuses the arrangement of the screens");
    settle(2);
    if (CGMainDisplayID() != mine) return fail(@"the virtual screen isn't the main one");
    for (NSScreen *one in NSScreen.screens)
        printf("screen %s at %gx\n", NSStringFromRect(one.frame).UTF8String, one.backingScaleFactor);
    return 0;
}

static int screen(unsigned width, unsigned height) {
    CGVirtualDisplayDescriptor *about = [CGVirtualDisplayDescriptor new];
    about.name = @"Screen";
    about.vendorID = 505;
    about.productID = 1;
    about.serialNum = 1;
    about.queue = dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0);
    about.maxPixelsWide = 2 * width;
    about.maxPixelsHigh = 2 * height;
    about.sizeInMillimeters = CGSizeMake(25.4 * width / 127, 25.4 * height / 127);
    // sRGB's.
    about.redPrimary = CGPointMake(0.64, 0.33);
    about.greenPrimary = CGPointMake(0.30, 0.60);
    about.bluePrimary = CGPointMake(0.15, 0.06);
    about.whitePoint = CGPointMake(0.3127, 0.3290);
    static CGVirtualDisplay *display;
    display = [[CGVirtualDisplay alloc] initWithDescriptor:about];
    if (!display) return fail(@"macOS gives no virtual screen");
    CGVirtualDisplaySettings *settings = [CGVirtualDisplaySettings new];
    settings.hiDPI = 1;
    settings.modes = @[ [[CGVirtualDisplayMode alloc] initWithWidth:width height:height refreshRate:60] ];
    if (![display applySettings:settings]) return fail(@"the virtual screen takes no settings");
    settle(2);
    for (int tries = 0; ; tries++) {
        NSTask *other = [NSTask new];
        other.executableURL = NSBundle.mainBundle.executableURL;
        other.arguments = @[ @"arrange", @(display.displayID).stringValue, @(width).stringValue, @(height).stringValue ];
        if (![other launchAndReturnError:nil]) return fail(@"the second process doesn't start");
        [other waitUntilExit];
        if (!other.terminationStatus) break;
        if (tries == 9) return fail(@"the virtual screen can't be arranged");
        settle(1);
    }
    printf("ready\n");
    fflush(stdout);
    [NSRunLoop.mainRunLoop addPort:[NSPort port] forMode:NSDefaultRunLoopMode];
    [NSRunLoop.mainRunLoop run];
    return 0;
}

static int backdrop(NSString *file) {
    CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)[NSURL fileURLWithPath:file], NULL);
    if (!source) return fail(@"no such picture");
    size_t versions = CGImageSourceGetCount(source), chosen = 0;
    BOOL dark = [[NSUserDefaults.standardUserDefaults stringForKey:@"AppleInterfaceStyle"] isEqual:@"Dark"];
    // Which of the file's pictures is for which appearance, as the file says it.
    CGImageMetadataRef about = CGImageSourceCopyMetadataAtIndex(source, 0, NULL);
    NSDictionary *which = nil;
    for (NSString *key in @[ @"apr", @"solar", @"h24" ]) {
        NSString *text = about ? CFBridgingRelease(CGImageMetadataCopyStringValueWithPath(
                                     about, NULL, (__bridge CFStringRef)[@"apple_desktop:" stringByAppendingString:key])) : nil;
        if (!text) continue;
        NSDictionary *found = [NSPropertyListSerialization propertyListWithData:[[NSData alloc] initWithBase64EncodedString:text options:NSDataBase64DecodingIgnoreUnknownCharacters]
                                                                        options:0 format:NULL error:NULL];
        which = [key isEqual:@"apr"] ? found : found[@"ap"];
        if (which) break;
    }
    if (which[dark ? @"d" : @"l"]) chosen = [which[dark ? @"d" : @"l"] unsignedIntegerValue];
    else if (versions > 1) return fail(@"the picture doesn't say which version is for which appearance");
    if (chosen >= versions) return fail(@"the picture has no such version");
    CGImageRef picture = CGImageSourceCreateImageAtIndex(source, chosen, NULL);
    if (!picture) return fail(@"the picture can't be read");
    NSScreen *screen = NSScreen.screens.firstObject;
    NSWindow *window = [[NSWindow alloc] initWithContentRect:screen.frame styleMask:NSWindowStyleMaskBorderless
                                                     backing:NSBackingStoreBuffered defer:NO];
    window.level = CGWindowLevelForKey(kCGDesktopWindowLevelKey);
    window.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorStationary | NSWindowCollectionBehaviorIgnoresCycle;
    window.ignoresMouseEvents = YES;
    window.contentView.wantsLayer = YES;
    // Fills the screen, as macOS does by default.
    window.contentView.layer.contentsGravity = kCAGravityResizeAspectFill;
    window.contentView.layer.contents = (__bridge id)picture;
    [window setFrame:screen.frame display:YES];
    [window orderFrontRegardless];
    settle(1.5);
    printf("backdrop %s, %zux%zu, version %zu of %zu for %s, versions %s\n", file.stringByResolvingSymlinksInPath.UTF8String,
           CGImageGetWidth(picture), CGImageGetHeight(picture), chosen, versions, dark ? "dark" : "light",
           [[which.description componentsSeparatedByCharactersInSet:NSCharacterSet.newlineCharacterSet] componentsJoinedByString:@" "].UTF8String);
    fflush(stdout);
    [NSApp run];
    return 0;
}

static int windows(int pid) {
    for (NSDictionary *one in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID))) {
        if ([one[(id)kCGWindowOwnerPID] intValue] != pid) continue;
        CGRect place;
        CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)one[(id)kCGWindowBounds], &place);
        printf("%d %d %g %g %g %g\n", [one[(id)kCGWindowNumber] intValue], [one[(id)kCGWindowLayer] intValue],
               place.origin.x, place.origin.y, place.size.width, place.size.height);
    }
    return 0;
}

static int above(CGWindowID number) {
    CGRect mine = CGRectNull, place;
    for (NSDictionary *one in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, number)))
        CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)one[(id)kCGWindowBounds], &mine);
    if (CGRectIsNull(mine)) return fail(@"no such window");
    for (NSDictionary *one in CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenAboveWindow, number))) {
        CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)one[(id)kCGWindowBounds], &place);
        if ([one[(id)kCGWindowAlpha] doubleValue] == 0 || !CGRectIntersectsRect(mine, place)) continue;
        printf("%d %g %g %g %g %s\n", [one[(id)kCGWindowLayer] intValue], place.origin.x, place.origin.y,
               place.size.width, place.size.height, [one[(id)kCGWindowOwnerName] UTF8String]);
    }
    return 0;
}

int main(int count, char **words) {
    @autoreleasepool {
        if (count == 4 && !strcmp(words[1], "screen")) {
            [NSApplication sharedApplication];
            NSApp.activationPolicy = NSApplicationActivationPolicyProhibited;
            return screen(atoi(words[2]), atoi(words[3]));
        }
        if (count == 5 && !strcmp(words[1], "arrange")) {
            [NSApplication sharedApplication];
            NSApp.activationPolicy = NSApplicationActivationPolicyProhibited;
            return arrange(atoi(words[2]), atoi(words[3]), atoi(words[4]));
        }
        if (count == 3 && !strcmp(words[1], "backdrop")) {
            [NSApplication sharedApplication];
            NSApp.activationPolicy = NSApplicationActivationPolicyAccessory;
            return backdrop(@(words[2]));
        }
        if (count == 4 && !strcmp(words[1], "pointer")) {
            CGPoint spot = CGPointMake(atof(words[2]), atof(words[3]));
            CGEventRef move = CGEventCreateMouseEvent(NULL, kCGEventMouseMoved, spot, kCGMouseButtonLeft);
            CGEventPost(kCGHIDEventTap, move);
            CFRelease(move);
            settle(0.3);
            return 0;
        }
        if (count == 4 && !strcmp(words[1], "click")) {
            CGPoint spot = CGPointMake(atof(words[2]), atof(words[3]));
            for (NSNumber *kind in @[ @(kCGEventMouseMoved), @(kCGEventLeftMouseDown), @(kCGEventLeftMouseUp) ]) {
                CGEventRef one = CGEventCreateMouseEvent(NULL, kind.unsignedIntValue, spot, kCGMouseButtonLeft);
                CGEventPost(kCGHIDEventTap, one);
                CFRelease(one);
                settle(0.15);
            }
            return 0;
        }
        if (count == 4 && !strcmp(words[1], "up")) {
            CGPoint spot = CGPointMake(atof(words[2]), atof(words[3]));
            CGEventRef move = CGEventCreateMouseEvent(NULL, kCGEventMouseMoved, spot, kCGMouseButtonLeft);
            CGEventPost(kCGHIDEventTap, move);
            CFRelease(move);
            settle(0.3);
            for (int turn = 0; turn < 20; turn++) {
                CGEventRef one = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 1, 40);
                CGEventPost(kCGHIDEventTap, one);
                CFRelease(one);
                settle(0.05);
            }
            settle(1);
            return 0;
        }
        if (count == 3 && !strcmp(words[1], "choose")) {
            [NSPasteboard.generalPasteboard clearContents];
            [NSPasteboard.generalPasteboard setString:@(words[2]) forType:NSPasteboardTypeString];
            press(5, kCGEventFlagMaskCommand | kCGEventFlagMaskShift);
            settle(5);
            press(0, kCGEventFlagMaskCommand);
            press(9, kCGEventFlagMaskCommand);
            settle(3);
            press(36, 0);
            settle(2);
            press(36, 0);
            return 0;
        }
        if (count == 2 && !strcmp(words[1], "escape")) {
            press(53, 0);
            return 0;
        }
        if (count == 3 && !strcmp(words[1], "windows")) return windows(atoi(words[2]));
        if (count == 3 && !strcmp(words[1], "above")) return above(atoi(words[2]));
        if (count == 2 && !strcmp(words[1], "settings")) {
            NSWorkspace *all = NSWorkspace.sharedWorkspace;
            printf("%d %d %d\n", all.accessibilityDisplayShouldReduceTransparency, all.accessibilityDisplayShouldReduceMotion,
                   CGPreflightScreenCaptureAccess());
            return 0;
        }
        if (count == 2 && !strcmp(words[1], "front")) {
            printf("%d\n", NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier);
            return 0;
        }
        return fail(@"usage: desk screen WIDTH HEIGHT | backdrop FILE | windows PID | above NUMBER | settings | front | pointer X Y | click X Y | up X Y | choose FILE | escape");
    }
}
