// touch DEVICE DEVELOPER_DIR FOLDER: puts a finger on the inner display of an iPhone Duo's simulator. XCUITest names places of
// the outer one there, so its taps miss. It runs on the Mac. A test writes one line into FOLDER/tap, "0.25 0.5 60" (how far
// across the upright display, how far down, for how many ms), and waits for FOLDER/tapped. What is sent is what Xcode's Device
// Hub sends, as the makers of serve-sim found out (https://github.com/EvanBacon/serve-sim, Apache-2.0).
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <unistd.h>

// The outer display is 0x40000001.
enum { INNER = 0x40000003, DOWN = 1, UP = 2 };
// The finger, a second one, the display, what it does, a scale of 1 for both directions, and the edge that it comes from.
typedef void *(*Maker)(CGPoint *, CGPoint *, uint32_t, int32_t, CGFloat, CGFloat, uint32_t);

static int fail(NSString *what, NSError *error) {
    fprintf(stderr, "touch: %s %s\n", what.UTF8String, error.description.UTF8String ?: "");
    return 1;
}
int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 4) return fail(@"wants a device, the folder of Xcode and a folder", nil);
        setvbuf(stdout, NULL, _IOLBF, 0);
        NSString *xcode = @(argv[2]), *asked = [@(argv[3]) stringByAppendingPathComponent:@"tap"], *done = [@(argv[3]) stringByAppendingPathComponent:@"tapped"];
        if (!dlopen("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", RTLD_NOW)) return fail(@(dlerror()), nil);
        // Its place in Xcode 27 and in the ones before.
        for (NSString *place in @[@"../SharedFrameworks", @"Library/PrivateFrameworks"])
            dlopen([xcode stringByAppendingFormat:@"/%@/SimulatorKit.framework/SimulatorKit", place].UTF8String, RTLD_NOW);
        Maker make = (Maker)dlsym(RTLD_DEFAULT, "IndigoHIDMessageForMouseNSEvent");
        Class kind = NSClassFromString(@"_TtC12SimulatorKit24SimDeviceLegacyHIDClient");
        if (!make || !kind) return fail([NSString stringWithFormat:@"no way to do it: %d %d", make != NULL, kind != Nil], nil);

        NSError *error = nil;
        id context = ((id(*)(id, SEL, id, NSError **))objc_msgSend)(NSClassFromString(@"SimServiceContext"), NSSelectorFromString(@"sharedServiceContextForDeveloperDir:error:"), xcode, &error);
        if (!context) return fail(@"no service", error);
        id set = ((id(*)(id, SEL, NSError **))objc_msgSend)(context, NSSelectorFromString(@"defaultDeviceSetWithError:"), &error), device = nil;
        for (id one in [set valueForKey:@"devices"])
            if ([[[one valueForKey:@"UDID"] UUIDString] isEqualToString:@(argv[1])]) device = one;
        if (!device) return fail(@"no such device", error);
        id client = ((id(*)(id, SEL, id, NSError **))objc_msgSend)([kind alloc], NSSelectorFromString(@"initWithDevice:error:"), device, &error);
        SEL sends = NSSelectorFromString(@"sendWithMessage:freeWhenDone:completionQueue:completion:");
        if (![client respondsToSelector:sends]) return fail(@"no client", error);

        dispatch_queue_t queue = dispatch_queue_create("touch", DISPATCH_QUEUE_SERIAL);
        __block NSString *refused = nil;
        BOOL (^finger)(CGPoint, int32_t) = ^BOOL(CGPoint at, int32_t does) {
            void *message = make(&at, NULL, INNER, does, 1, 1, 0);
            if (!message) return NO;
            ((void (*)(id, SEL, void *, BOOL, dispatch_queue_t, void (^)(NSError *)))objc_msgSend)(client, sends, message, YES, queue, ^(NSError *error) { refused = error.description; });
            return YES;
        };
        printf("touch: ready\n");
        NSFileManager *files = NSFileManager.defaultManager;
        for (;; usleep(20000)) @autoreleasepool {
            NSString *line = [NSString stringWithContentsOfFile:asked encoding:NSUTF8StringEncoding error:nil];
            NSArray<NSString *> *parts = [[line stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet] componentsSeparatedByString:@" "];
            if (parts.count != 3) continue;
            [files removeItemAtPath:asked error:nil];
            CGPoint at = CGPointMake(parts[0].doubleValue, parts[1].doubleValue);
            BOOL sent = finger(at, DOWN);
            usleep(parts[2].intValue * 1000);
            sent &= finger(at, UP);
            dispatch_sync(queue, ^{});
            NSString *answer = [NSString stringWithFormat:@"%@ a finger at %.4f, %.4f for %@ ms %@", sent ? @"sent" : @"NOT SENT", at.x, at.y, parts[2], refused ?: @""];
            printf("touch: %s\n", answer.UTF8String);
            [answer writeToFile:done atomically:YES encoding:NSUTF8StringEncoding error:nil];
        }
    }
}
