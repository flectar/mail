// unplug DEVICE DEVELOPER_DIR [back]: takes the hardware keyboard away from a simulator, as "Connect Hardware Keyboard"
// in the Simulator app's menu did, or plugs it in again. Xcode 27 no longer has that app, and an iPad with such a
// keyboard shows only a bar.
#import <Foundation/Foundation.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>

static int fail(NSString *what, NSError *error) {
    fprintf(stderr, "unplug: %s %s\n", what.UTF8String, error.description.UTF8String ?: "");
    return 1;
}
int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc < 3) return fail(@"wants a device and the folder of Xcode", nil);
        if (!dlopen("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", RTLD_NOW)) return fail(@(dlerror()), nil);
        NSError *error = nil;
        id context = ((id(*)(id, SEL, id, NSError **))objc_msgSend)(NSClassFromString(@"SimServiceContext"), NSSelectorFromString(@"sharedServiceContextForDeveloperDir:error:"), @(argv[2]), &error);
        if (!context) return fail(@"no service", error);
        id set = ((id(*)(id, SEL, NSError **))objc_msgSend)(context, NSSelectorFromString(@"defaultDeviceSetWithError:"), &error);
        if (!set) return fail(@"no devices", error);
        for (id device in [set valueForKey:@"devices"]) {
            if (![[[device valueForKey:@"UDID"] UUIDString] isEqualToString:@(argv[1])]) continue;
            for (Class class = [device class]; class && class != NSObject.class; class = class_getSuperclass(class)) {
                unsigned count = 0;
                Method *methods = class_copyMethodList(class, &count);
                for (unsigned n = 0; n < count; n++) {
                    NSString *name = NSStringFromSelector(method_getName(methods[n]));
                    if ([name localizedCaseInsensitiveContainsString:@"keyboard"]) printf("unplug: %s %s\n", name.UTF8String, method_getTypeEncoding(methods[n]));
                }
                free(methods);
            }
            SEL sets = NSSelectorFromString(@"setHardwareKeyboardEnabled:keyboardType:error:");
            if (![device respondsToSelector:sets]) return fail(@"no way to do it", nil);
            BOOL done = ((BOOL(*)(id, SEL, BOOL, unsigned char, NSError **))objc_msgSend)(device, sets, argc > 3, 0, &error);
            printf("unplug: %s\n", done ? "done" : "not done");
            return done ? 0 : fail(@"refused", error);
        }
        return fail(@"no such device", nil);
    }
}
