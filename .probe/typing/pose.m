// pose.m FOLDER: folds and turns a simulator of the iPhone Duo, which XCUITest can't do there. It runs inside the simulator
// (simctl spawn DEVICE pose FOLDER). A test writes one line into FOLDER/ask, "angle 180" or "turn landscape-left", and waits
// for FOLDER/done, which has the angle that iOS tells afterwards. What is sent is what Xcode's Device Hub sends, as the makers
// of serve-sim found out (https://github.com/EvanBacon/serve-sim, Apache-2.0).
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <mach/mach_time.h>
#import <objc/message.h>
#import <unistd.h>

// The service of Device Hub's own controls.
enum { PAGE = 0xff61, USAGE = 0x5b };

@interface Service : NSObject
@property NSDictionary *about;
@end
@implementation Service
- (id)propertyForKey:(NSString *)key forService:(id)service { return self.about[key]; }
- (BOOL)setProperty:(id)value forKey:(NSString *)key forService:(id)service { return YES; }
- (id)copyEventMatching:(id)matching forService:(id)service { return nil; }
- (BOOL)setOutputEvent:(id)event forService:(id)service { return YES; }
- (void)notification:(uint32_t)type withProperty:(id)property forService:(id)service {}
@end

@protocol Private
- (void)setDelegate:(id)delegate;
- (void)setDispatchQueue:(dispatch_queue_t)queue;
- (void)activate;
- (uint64_t)serviceID;
- (BOOL)dispatchEvent:(id)event;
+ (BOOL)isAvailable;
- (void)startAngleUpdatesToQueue:(NSOperationQueue *)queue handler:(void (^)(id angle))handler;
- (float)angleDegrees;
@end

// IOKit's binary form of a dictionary with four entries: a word for each thing with its kind in the upper byte and its length
// in the others, then its bytes, filled up to whole words. The uppermost bit marks the last thing.
static NSData *message(NSString *control, NSString *type, id value) {
    NSMutableData *data = [NSMutableData data];
    void (^word)(uint32_t) = ^(uint32_t it) { [data appendBytes:&it length:4]; };
    void (^text)(NSString *, uint32_t) = ^(NSString *it, uint32_t kind) {
        // A key's length counts its closing zero.
        uint32_t length = (uint32_t)strlen(it.UTF8String) + (kind == 0x08000000 ? 1 : 0);
        word(kind | length); [data appendBytes:it.UTF8String length:length];
        while (data.length % 4) [data appendBytes:"" length:1];
    };
    word(0xd3); word(0x81000004);
    NSArray *pairs = @[@"provider", @"com.apple.Virtualization.VirtualMachines", @"source", control, @"type", type];
    for (NSUInteger n = 0; n < pairs.count; n++) text(pairs[n], n % 2 ? 0x09000000 : 0x08000000);
    text(@"value", 0x08000000);
    if ([value isKindOfClass:NSNumber.class]) { double it = [value doubleValue]; word(0x8400003f); [data appendBytes:&it length:8]; }
    else text(value, 0x89000000);
    return data;
}

int main(int count, char **words) {
    @autoreleasepool {
        if (count != 2) return 64;
        NSString *folder = @(words[1]), *ask = [folder stringByAppendingPathComponent:@"ask"], *done = [folder stringByAppendingPathComponent:@"done"];
        setvbuf(stdout, NULL, _IOLBF, 0);
        dlopen("/System/Library/PrivateFrameworks/HID.framework/HID", RTLD_NOW);
        dlopen("/System/Library/Frameworks/CoreMotion.framework/CoreMotion", RTLD_NOW);
        void *kit = dlopen("/System/Library/Frameworks/IOKit.framework/IOKit", RTLD_NOW);
        CFTypeRef (*event)(CFAllocatorRef, uint64_t, uint32_t, uint32_t, uint32_t, const void *, CFIndex, uint32_t) = dlsym(kit, "IOHIDEventCreateVendorDefinedEvent");
        Class kind = NSClassFromString(@"HIDVirtualEventService"), motion = NSClassFromString(@"CMAngleManager");
        printf("the event's maker %d, the service's class %d, the angle's class %d, available %d\n", event != NULL, kind != Nil, motion != Nil, motion && [(Class<Private>)motion isAvailable]);
        if (!event || !kind) return 1;

        Service *about = [Service new];
        about.about = @{
            @"PrimaryUsagePage": @(PAGE), @"PrimaryUsage": @(USAGE), @"DeviceUsagePairs": @[@{@"DeviceUsagePage": @(PAGE), @"DeviceUsage": @(USAGE)}],
            @"Transport": @"CoreDevice", @"Product": @"pose", @"Built-In": @NO, @"VendorID": @0, @"ProductID": @0, @"VersionNumber": @0, @"ReportInterval": @8000,
        };
        id<Private> service = (id)[[kind alloc] init];
        [service setDelegate:about]; [service setDispatchQueue:dispatch_queue_create("pose", DISPATCH_QUEUE_SERIAL)]; [service activate];
        printf("the service is %llu\n", [service serviceID]);
        usleep(500000);

        // What the apps are told.
        __block double told = -1;
        id<Private> reader = nil;
        if (motion && [(Class<Private>)motion isAvailable]) {
            reader = (id)[motion new];
            [reader startAngleUpdatesToQueue:[NSOperationQueue new] handler:^(id angle) { told = [(id<Private>)angle angleDegrees]; }];
        }
        BOOL (^send)(NSData *) = ^BOOL(NSData *data) {
            id it = CFBridgingRelease(event(NULL, mach_absolute_time(), PAGE, USAGE, 0, data.bytes, (CFIndex)data.length, 0));
            return it && [service dispatchEvent:it];
        };
        double angle = 0;
        NSFileManager *files = NSFileManager.defaultManager;
        for (;; usleep(50000)) @autoreleasepool {
            NSString *line = [NSString stringWithContentsOfFile:ask encoding:NSUTF8StringEncoding error:nil];
            NSArray<NSString *> *parts = [[line stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet] componentsSeparatedByString:@" "];
            if (parts.count != 2) continue;
            [files removeItemAtPath:ask error:nil];
            BOOL sent = YES;
            if ([parts[0] isEqual:@"angle"]) {
                // As a hand does it, in 0.8 s.
                double to = parts[1].doubleValue, from = angle;
                for (int n = 1; n <= 50; n++, usleep(16000)) sent &= send(message(@"hinge-slider-control", @"range", @(from + (to - from) * n / 50)));
                angle = to;
            } else {
                sent = send(message(@"orientation-picker-control", @"enum", parts[1]));
            }
            usleep(700000);
            NSString *answer = [NSString stringWithFormat:@"%@ %@ %@, iOS tells %.1f", sent ? @"sent" : @"NOT SENT", parts[0], parts[1], told];
            printf("%s\n", answer.UTF8String);
            [answer writeToFile:done atomically:YES encoding:NSUTF8StringEncoding error:nil];
        }
    }
}
