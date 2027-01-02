// What iOS puts on the screen for a word that the keyboard corrected, and which view gets a finger there. A probe
// only, for the test apps: the names are iOS's private ones.
#import "Views.h"
#import <QuartzCore/QuartzCore.h>
#import <mach-o/dyld.h>
#import <objc/message.h>
#import <objc/runtime.h>

@interface UIWindow (Internal)
+ (NSArray<UIWindow *> *)allWindowsIncludingInternalWindows:(BOOL)internal onlyVisibleWindows:(BOOL)visible;
@end
static UIWindow *app_window(void);

static NSString *said(UIView *view) {
    CGRect at = [view convertRect:view.bounds toView:nil];
    NSMutableString *line = [NSMutableString stringWithFormat:@"%@ %d,%d %dx%d", view.class, (int)at.origin.x, (int)at.origin.y, (int)at.size.width, (int)at.size.height];
    if (view.hidden) [line appendString:@" hidden"];
    if (view.alpha < 1) [line appendFormat:@" alpha %.2f", view.alpha];
    if (!view.userInteractionEnabled) [line appendString:@" untouchable"];
    if (view.maskView || view.layer.mask) [line appendString:@" masked"];
    if ([view isKindOfClass:UILabel.class]) [line appendFormat:@" \"%@\"", ((UILabel *)view).text];
    return line;
}
static void find(UIView *view, NSArray<NSString *> *words, BOOL inside, NSMutableArray *found) {
    BOOL is_one = inside && [view isKindOfClass:UILabel.class];
    for (NSString *word in words) is_one |= [NSStringFromClass(view.class) containsString:word];
    if (is_one) [found addObject:said(view)];
    for (UIView *one in view.subviews) find(one, words, inside || is_one, found);
}
/// With the windows of the keyboard and of the menus.
static NSArray<UIWindow *> *windows(void) {
    if ([UIWindow respondsToSelector:@selector(allWindowsIncludingInternalWindows:onlyVisibleWindows:)])
        return [UIWindow allWindowsIncludingInternalWindows:YES onlyVisibleWindows:NO];
    NSMutableArray *all = [NSMutableArray array];
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes)
        if ([scene isKindOfClass:UIWindowScene.class]) [all addObjectsFromArray:((UIWindowScene *)scene).windows];
    return all;
}
static NSString *all(NSArray<NSString *> *words) {
    NSMutableArray *found = [NSMutableArray array];
    for (UIWindow *window in windows()) {
        NSUInteger before = found.count;
        for (UIView *view in window.subviews) find(view, words, NO, found);
        if (found.count > before) [found insertObject:[NSString stringWithFormat:@"in a %@ at level %.0f%@:", window.class, window.windowLevel, window.hidden ? @", hidden" : @""] atIndex:before];
    }
    return found.count ? [found componentsJoinedByString:@"; "] : @"none";
}
void views_listen(id delegate, void (^say)(NSString *line)) {
    Class class = [delegate class];
    say([NSString stringWithFormat:@"the keyboard's delegate is a %@", class]);
    for (NSString *name in @[ @"selectionWillChange:", @"selectionDidChange:", @"textWillChange:", @"textDidChange:" ]) {
        SEL selector = NSSelectorFromString(name);
        Method method = class_getInstanceMethod(class, selector);
        if (!method) { say([@"NO " stringByAppendingString:name]); continue; }
        IMP old = method_getImplementation(method);
        class_replaceMethod(class, selector, imp_implementationWithBlock(^(id self, id input) {
          say([NSString stringWithFormat:@"%@ {", name]);
          ((void (*)(id, SEL, id))old)(self, selector, input);
          say([NSString stringWithFormat:@"} %@", name]);
        }), method_getTypeEncoding(method));
    }
}
void views_follow(void (^say)(NSString *line)) {
    __block NSString *last = @"";
    NSTimer *timer = [NSTimer timerWithTimeInterval:1. / 60 repeats:YES block:^(NSTimer *_) {
      NSMutableArray *found = [NSMutableArray array];
      for (UIWindow *window in windows())
          for (UIView *view in window.subviews) find(view, @[ @"Lollipop", @"TextCursorView", @"Loupe", @"Magnif", @"Undrawn", @"HighlightView" ], NO, found);
      NSString *now = [found componentsJoinedByString:@"; "];
      if (![now isEqualToString:last]) say([@"VIEWS: " stringByAppendingString:now]);
      last = now;
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
}
void views_watch(void (^say)(NSString *line)) {
    if (![UIWindow respondsToSelector:@selector(allWindowsIncludingInternalWindows:onlyVisibleWindows:)]) say(@"NO windows of iOS's own");
    NSArray *few = @[ @"TextChoice", @"Autocorrect", @"nderline" ];
    NSArray *more = [few arrayByAddingObjectsFromArray:@[ @"EditMenu", @"Callout", @"ContextMenu" ]];
    SEL sends = @selector(sendEvent:);
    Method method = class_getInstanceMethod(UIApplication.class, sends);
    void (*old)(id, SEL, id) = (void (*)(id, SEL, id))method_getImplementation(method);
    method_setImplementation(method, imp_implementationWithBlock(^(UIApplication *self, UIEvent *event) {
      if (event.type == UIEventTypeTouches)
          for (UITouch *touch in event.allTouches) {
              if (touch.phase != UITouchPhaseBegan) continue;
              NSMutableArray *chain = [NSMutableArray array];
              for (UIView *view = touch.view; view; view = view.superview) [chain addObject:said(view)];
              say([@"it lands on: " stringByAppendingString:[chain componentsJoinedByString:@" < "]]);
              say([@"there are: " stringByAppendingString:all(more)]);
          }
      old(self, sends, event);
    }));
    __block NSString *last = @"none";
    NSTimer *timer = [NSTimer timerWithTimeInterval:0.05 repeats:YES block:^(NSTimer *_) {
      NSString *now = all(few);
      if (![now isEqualToString:last]) say([@"CORRECTION'S VIEWS: " stringByAppendingString:now]);
      last = now;
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
}

static NSString *way_of(CATransform3D t) {
    return CATransform3DIsIdentity(t) ? @"" : [NSString stringWithFormat:@" x%.3f,%.3f by %.0f,%.0f", t.m11, t.m22, t.m41, t.m42];
}
static void tree(CALayer *layer, NSUInteger depth, NSMutableArray<NSString *> *rows) {
    if (rows.count >= 90) return;
    CALayer *now = layer.presentationLayer ?: layer;
    id view = layer.delegate;
    NSMutableString *row = [[@"" stringByPaddingToLength:depth * 2 withString:@" " startingAtIndex:0] mutableCopy];
    [row appendFormat:@"%@", [view isKindOfClass:UIView.class] ? [view class] : layer.class];
    [row appendFormat:@" at %.0f,%.0f %.0fx%.0f%@", layer.position.x, layer.position.y, layer.bounds.size.width, layer.bounds.size.height, way_of(layer.transform)];
    if (!CGPointEqualToPoint(layer.bounds.origin, CGPointZero)) [row appendFormat:@" from %.0f,%.0f", layer.bounds.origin.x, layer.bounds.origin.y];
    if (!CATransform3DIsIdentity(layer.sublayerTransform)) [row appendFormat:@" inside%@", way_of(layer.sublayerTransform)];
    if (!CATransform3DEqualToTransform(now.transform, layer.transform)) [row appendFormat:@" (now%@)", CATransform3DIsIdentity(now.transform) ? @" x1" : way_of(now.transform)];
    if (!CGPointEqualToPoint(now.position, layer.position) || !CGSizeEqualToSize(now.bounds.size, layer.bounds.size)) [row appendFormat:@" (now at %.0f,%.0f %.0fx%.0f)", now.position.x, now.position.y, now.bounds.size.width, now.bounds.size.height];
    if (layer.hidden) [row appendString:@" hidden"];
    if (now.opacity < 1) [row appendFormat:@" opacity %.2f", now.opacity];
    if ([NSStringFromClass(layer.class) containsString:@"Portal"])
        for (NSString *key in @[ @"matchesPosition", @"matchesTransform", @"matchesOpacity", @"hidesSourceLayer" ])
            if ([layer respondsToSelector:NSSelectorFromString(key)] && [[layer valueForKey:key] boolValue]) [row appendFormat:@" %@", key];
    if (layer.animationKeys.count) [row appendFormat:@" moves: %@", [layer.animationKeys componentsJoinedByString:@","]];
    [rows addObject:row];
    for (CALayer *one in layer.sublayers) tree(one, depth + 1, rows);
}
static void glasses(UIView *view, NSMutableArray<UIView *> *found) {
    NSString *name = NSStringFromClass(view.class);
    if ([name containsString:@"Loupe"] || [name containsString:@"Magnif"]) return [found addObject:view];
    for (UIView *one in view.subviews) glasses(one, found);
}
static NSArray<UIView *> *all_glasses(void) {
    NSMutableArray *found = [NSMutableArray array];
    for (UIWindow *window in windows()) glasses(window, found);
    return found;
}
static NSArray<NSString *> *names_of(Class class) {
    unsigned count = 0;
    Method *all = class_copyMethodList(class, &count);
    NSMutableArray *names = [NSMutableArray array];
    for (unsigned n = 0; n < count; n++) [names addObject:NSStringFromSelector(method_getName(all[n]))];
    free(all);
    return [names sortedArrayUsingSelector:@selector(compare:)];
}
/// The methods that led here, without this file's own.
static NSString *callers(void) {
    NSMutableArray *found = [NSMutableArray array];
    for (NSString *row in NSThread.callStackSymbols) {
        NSRange from = [row rangeOfString:@"-["], plus = [row rangeOfString:@"+["], to = [row rangeOfString:@"]" options:NSBackwardsSearch];
        NSUInteger at = MIN(from.location, plus.location);
        if (at == NSNotFound || to.location == NSNotFound || to.location < at) continue;
        [found addObject:[row substringWithRange:NSMakeRange(at, to.location - at + 1)]];
        if (found.count == 7) break;
    }
    return found.count ? [@", by " stringByAppendingString:[found componentsJoinedByString:@" < "]] : @"";
}
/// Has each call of a class's own methods said whose names hold WORD, if they give nothing back and take nothing but
/// yes or no and what to do afterwards.
static void listen_to_all(Class class, NSString *word, void (^say)(NSString *line)) {
    unsigned count = 0;
    Method *all = class_copyMethodList(class, &count);
    for (unsigned n = 0; n < count; n++) {
        Method method = all[n]; SEL selector = method_getName(method); NSString *name = NSStringFromSelector(selector);
        if ([name rangeOfString:word options:NSCaseInsensitiveSearch].location == NSNotFound) continue;
        char gives[64] = {0}; NSMutableString *takes = [NSMutableString string];
        method_getReturnType(method, gives, sizeof gives);
        for (unsigned k = 2; k < method_getNumberOfArguments(method); k++) {
            char type[64] = {0}; method_getArgumentType(method, k, type, sizeof type);
            [takes appendFormat:@"%c", type[0]];
        }
        if (gives[0] != 'v') continue;
        IMP old = method_getImplementation(method);
        if (takes.length == 0)
            method_setImplementation(method, imp_implementationWithBlock(^(id self) { say([NSString stringWithFormat:@"GLASS %@%@", name, callers()]); ((void (*)(id, SEL))old)(self, selector); }));
        else if ([takes isEqualToString:@"B"])
            method_setImplementation(method, imp_implementationWithBlock(^(id self, BOOL a) { say([NSString stringWithFormat:@"GLASS %@ %d%@", name, a, callers()]); ((void (*)(id, SEL, BOOL))old)(self, selector, a); }));
        else if ([takes isEqualToString:@"BB"])
            method_setImplementation(method, imp_implementationWithBlock(^(id self, BOOL a, BOOL b) { say([NSString stringWithFormat:@"GLASS %@ %d %d%@", name, a, b, callers()]); ((void (*)(id, SEL, BOOL, BOOL))old)(self, selector, a, b); }));
        else if ([takes isEqualToString:@"B@"])
            method_setImplementation(method, imp_implementationWithBlock(^(id self, BOOL a, id b) { say([NSString stringWithFormat:@"GLASS %@ %d%@", name, a, callers()]); ((void (*)(id, SEL, BOOL, id))old)(self, selector, a, b); }));
        else if ([takes isEqualToString:@"BB@"])
            method_setImplementation(method, imp_implementationWithBlock(^(id self, BOOL a, BOOL b, id c) { say([NSString stringWithFormat:@"GLASS %@ %d %d%@", name, a, b, callers()]); ((void (*)(id, SEL, BOOL, BOOL, id))old)(self, selector, a, b, c); }));
        else say([NSString stringWithFormat:@"GLASS has %@, which takes %@", name, takes]);
    }
    free(all);
}
void views_beat(NSString *path) {
    NSTimer *timer = [NSTimer timerWithTimeInterval:0.25 repeats:YES block:^(NSTimer *_) {
      [[NSString stringWithFormat:@"%d", NSProcessInfo.processInfo.processIdentifier] writeToFile:path atomically:NO encoding:NSUTF8StringEncoding error:nil];
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
}
/// How bright a window is as the system draws it, from 0 to 255, or -1 where it can't say.
static int brightness_of(UIWindow *window) {
    if (window.bounds.size.width < 1) return -1;
    UIGraphicsImageRendererFormat *format = [UIGraphicsImageRendererFormat new];
    format.scale = 1;
    __block BOOL is_drawn = NO;
    UIImage *image = [[[UIGraphicsImageRenderer alloc] initWithSize:window.bounds.size format:format] imageWithActions:^(UIGraphicsImageRendererContext *_) {
      is_drawn = [window drawViewHierarchyInRect:window.bounds afterScreenUpdates:NO];
    }];
    uint8_t dots[16 * 16] = {0};
    CGColorSpaceRef gray = CGColorSpaceCreateDeviceGray();
    CGContextRef context = CGBitmapContextCreate(dots, 16, 16, 8, 16, gray, (CGBitmapInfo)kCGImageAlphaNone);
    CGContextDrawImage(context, CGRectMake(0, 0, 16, 16), image.CGImage);
    CGContextRelease(context);
    CGColorSpaceRelease(gray);
    int sum = 0;
    for (int at = 0; at < 16 * 16; at++) sum += dots[at];
    return is_drawn ? sum / (16 * 16) : -1;
}
/// What a private property says, in one line.
static NSString *told_by(id object, NSString *key) {
    @try {
        NSString *all = [[object valueForKey:key] description] ?: @"nothing";
        NSArray *words = [all componentsSeparatedByCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
        all = [[words filteredArrayUsingPredicate:[NSPredicate predicateWithFormat:@"length > 0"]] componentsJoinedByString:@" "];
        return all.length > 2500 ? [all substringToIndex:2500] : all;
    } @catch (NSException *problem) {
        return [@"unknown, " stringByAppendingString:problem.name];
    }
}
static void tell_the_scenes(void (^say)(NSString *line)) {
    UIApplication *app = UIApplication.sharedApplication;
    say([NSString stringWithFormat:@"THE APP is in state %ld and has %lu scenes", (long)app.applicationState, (unsigned long)app.connectedScenes.count]);
    for (UIScene *scene in app.connectedScenes) {
        say([NSString stringWithFormat:@"  a %@ 0x%lx, %@, id %@, state %ld, with %lu windows", scene.class, (unsigned long)(__bridge void *)scene, scene.session.role, scene.session.persistentIdentifier, (long)scene.activationState, (unsigned long)([scene isKindOfClass:UIWindowScene.class] ? ((UIWindowScene *)scene).windows.count : 0)]);
        id board = nil;
        @try { board = [scene valueForKey:@"_FBSScene"]; } @catch (NSException *_) {}
        for (NSString *key in @[ @"identifier", @"settings", @"clientSettings", @"layers" ]) say([NSString stringWithFormat:@"    its %@: %@", key, told_by(board, key)]);
    }
    SEL number = NSSelectorFromString(@"_contextId");
    for (UIWindow *window in windows())
        say([NSString stringWithFormat:@"  a %@ 0x%lx, level %.0f, key %d, hidden %d, alpha %.1f, %@, in the scene 0x%lx, drawn as %u, brightness %d", window.class, (unsigned long)(__bridge void *)window, window.windowLevel, window.isKeyWindow, window.hidden, window.alpha, NSStringFromCGRect(window.frame), (unsigned long)(__bridge void *)window.windowScene, [window respondsToSelector:number] ? ((unsigned (*)(id, SEL))objc_msgSend)(window, number) : 0, brightness_of(window)]);
}
void views_scenes(void (^say)(NSString *line)) {
    NSString *folder = NSProcessInfo.processInfo.environment[@"OUT"], *asked = [folder stringByAppendingPathComponent:@"scenes.txt"];
    NSTimer *timer = [NSTimer timerWithTimeInterval:0.2 repeats:YES block:^(NSTimer *_) {
      NSString *cure = [NSString stringWithContentsOfFile:asked encoding:NSUTF8StringEncoding error:nil];
      if (!cure.length) return;
      [NSFileManager.defaultManager removeItemAtPath:asked error:nil];
      UIWindow *own = app_window();
      UIWindowScene *its = own.windowScene;
      if ([cure isEqualToString:@"hide"]) {
          own.hidden = YES;
          [own makeKeyAndVisible];
      } else if ([cure isEqualToString:@"scene"]) {
          own.windowScene = nil;
          own.windowScene = its;
          [own makeKeyAndVisible];
      }
      say([@"asked for the scenes: " stringByAppendingString:cure]);
      tell_the_scenes(say);
      [cure writeToFile:[folder stringByAppendingPathComponent:@"scenes-told.txt"] atomically:YES encoding:NSUTF8StringEncoding error:nil];
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
}
void views_glass(NSString *order, void (^say)(NSString *line)) {
    Class class = NSClassFromString(@"UITextLoupeSession");
    say([NSString stringWithFormat:@"GLASS: the calls are made %@. UITextLoupeSession has +%@ and -%@", order, [names_of(object_getClass(class)) componentsJoinedByString:@", +"], [names_of(class) componentsJoinedByString:@", -"]]);
    for (NSString *name in @[ @"_UITextMagnifiedLoupeView", @"_UITextMagnifiedGlassLoupeView" ]) {
        Class one = NSClassFromString(name);
        if (!one) continue;
        say([NSString stringWithFormat:@"GLASS: a %@ is a %@ and has -%@", one, class_getSuperclass(one), [names_of(one) componentsJoinedByString:@", -"]]);
        listen_to_all(one, @"visible", say);
        listen_to_all(one, @"animat", say);
    }
    // With "own-…" the cursor's view stays UIKit's own and only draws nothing, by an empty mask, a clear color, no
    // opacity, or as one that is hidden.
    if ([order hasPrefix:@"own"]) {
        Method sets = class_getInstanceMethod(UITextSelectionDisplayInteraction.class, @selector(setCursorView:));
        void (*old_sets)(id, SEL, id) = (void (*)(id, SEL, id))method_getImplementation(sets);
        method_setImplementation(sets, imp_implementationWithBlock(^(UITextSelectionDisplayInteraction *self, UIView *view) {
          if (![NSStringFromClass(view.class) hasPrefix:@"Slint"]) return old_sets(self, @selector(setCursorView:), view);
          UIView *cursor = self.cursorView;
          if ([order isEqualToString:@"own-mask"]) cursor.layer.mask = [CALayer layer];
          if ([order isEqualToString:@"own-clear"]) cursor.tintColor = UIColor.clearColor;
          if ([order isEqualToString:@"own-alpha"]) cursor.alpha = 0;
          if ([order isEqualToString:@"own-hidden"]) cursor.hidden = YES;
          say([@"GLASS: the cursor's view stays " stringByAppendingString:said(cursor)]);
        }));
    }
    /// Has UIKit put its own cursor's view where the cursor is.
    void (^place_cursor)(UIView *) = ^(UIView *view) {
      if (![order hasPrefix:@"own"] || ![NSStringFromClass(view.class) hasPrefix:@"Slint"]) return;
      for (id one in view.interactions) {
          if (![one isKindOfClass:UITextSelectionDisplayInteraction.class]) continue;
          UITextSelectionDisplayInteraction *shows = one;
          [shows setNeedsSelectionUpdate];
          [shows layoutManagedSubviews];
          say([@"GLASS: the cursor's view is " stringByAppendingString:said(shows.cursorView)]);
      }
    };
    __block __weak UIView *last_view;
    SEL ends = @selector(invalidate);
    Method invalidates = class_getInstanceMethod(class, ends);
    void (*old_ends)(id, SEL) = (void (*)(id, SEL))method_getImplementation(invalidates);
    method_setImplementation(invalidates, imp_implementationWithBlock(^(id self) {
      if (last_view) place_cursor(last_view);
      old_ends(self, ends);
    }));
    listen_to_all(class, @"nvalidate", say);
    void (^look)(NSString *) = ^(NSString *when) {
      for (UIView *one in all_glasses()) {
          NSMutableArray *rows = [NSMutableArray array];
          tree(one.layer, 0, rows);
          say([NSString stringWithFormat:@"GLASS %@, in a %@ of %@: %@", when, one.superview.class, one.window.class, [rows componentsJoinedByString:@" / "]]);
      }
    };
    // A session has begun in this turn of the run loop.
    __block BOOL begins = NO;
    SEL begin = @selector(beginLoupeSessionAtPoint:fromSelectionWidgetView:inView:);
    Method method = class_getClassMethod(class, begin);
    id (*old_begin)(id, SEL, CGPoint, UIView *, UIView *) = (id (*)(id, SEL, CGPoint, UIView *, UIView *))method_getImplementation(method);
    method_setImplementation(method, imp_implementationWithBlock(^id(id self, CGPoint at, UIView *from, UIView *view) {
      say([NSString stringWithFormat:@"GLASS begins at %.1f,%.1f from %@ in %@%@", at.x, at.y, from ? said(from) : @"nothing", view.class, callers()]);
      begins = YES;
      last_view = view;
      place_cursor(view);
      // Our own cursor's view is nowhere, as it draws nothing.
      if ([order hasPrefix:@"placed"] && from && [from.superview isDescendantOfView:view] && from.bounds.size.width == 0 && [view conformsToProtocol:@protocol(UITextInput)]) {
          UIView<UITextInput> *text = (UIView<UITextInput> *)view;
          from.frame = [view convertRect:[text caretRectForPosition:text.selectedTextRange.start] toView:from.superview];
          say([@"GLASS begins from it at " stringByAppendingString:said(from)]);
      }
      dispatch_async(dispatch_get_main_queue(), ^{ begins = NO; });
      return old_begin(self, begin, at, [order isEqualToString:@"nowhere"] ? nil : from, view);
    }));
    SEL move = @selector(moveToPoint:withCaretRect:trackingCaret:);
    method = class_getInstanceMethod(class, move);
    void (*old_move)(id, SEL, CGPoint, CGRect, BOOL) = (void (*)(id, SEL, CGPoint, CGRect, BOOL))method_getImplementation(method);
    method_setImplementation(method, imp_implementationWithBlock(^(id self, CGPoint to, CGRect caret, BOOL tracks) {
      static int moves;
      say([NSString stringWithFormat:@"GLASS moves to %.1f,%.1f, the caret %@, which it %@%@%@", to.x, to.y, NSStringFromCGRect(caret), tracks ? @"tracks" : @"doesn't track", begins ? @", in the turn that it began in" : @"", moves++ < 6 ? callers() : @""]);
      void (^now)(void) = ^{ old_move(self, move, to, caret, tracks); };
      if (!begins) return now();
      if ([order hasSuffix:@"alone"]) return;
      if ([order isEqualToString:@"next"]) return dispatch_async(dispatch_get_main_queue(), now);
      if ([order isEqualToString:@"flush"]) [CATransaction flush];
      now();
      if ([order isEqualToString:@"twice"]) dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.3 * NSEC_PER_SEC), dispatch_get_main_queue(), now);
    }));
    __block BOOL was = NO;
    __block CFTimeInterval looks_until = 0;
    SEL sends = @selector(sendEvent:);
    method = class_getInstanceMethod(UIApplication.class, sends);
    void (*old_sends)(id, SEL, id) = (void (*)(id, SEL, id))method_getImplementation(method);
    method_setImplementation(method, imp_implementationWithBlock(^(UIApplication *self, UIEvent *event) {
      if (event.type == UIEventTypeTouches)
          for (UITouch *touch in event.allTouches)
              if (touch.phase == UITouchPhaseEnded) looks_until = CACurrentMediaTime() + 0.7;
      old_sends(self, sends, event);
    }));
    NSTimer *timer = [NSTimer timerWithTimeInterval:1. / 60 repeats:YES block:^(NSTimer *_) {
      BOOL is = all_glasses().count > 0;
      if (is != was) say(is ? @"GLASS there" : @"GLASS gone");
      if (is && !was)
          for (NSNumber *after in @[ @0, @60, @150, @400, @1000 ])
              dispatch_after(dispatch_time(DISPATCH_TIME_NOW, after.intValue * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ look([NSString stringWithFormat:@"after %@ ms", after]); });
      was = is;
      // How it goes, as long as it is still there.
      static int ticks;
      if (looks_until > CACurrentMediaTime() && ticks++ % 3 == 0) look([NSString stringWithFormat:@"going, %.0f ms after the lift", 1000 * (0.7 - (looks_until - CACurrentMediaTime()))]);
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
}

static void numbers_of(id thing, int deeper, NSMutableArray<NSString *> *into) {
    for (Class class = object_getClass(thing); class && class != NSObject.class && class != UIGestureRecognizer.class; class = class_getSuperclass(class)) {
        unsigned count = 0;
        Ivar *ivars = class_copyIvarList(class, &count);
        for (unsigned at = 0; at < count; at++) {
            const char *type = ivar_getTypeEncoding(ivars[at]), *name = ivar_getName(ivars[at]);
            if (!type || !name) continue;
            const char *place = (const char *)(__bridge const void *)thing + ivar_getOffset(ivars[at]);
            double number = 0;
            if (type[0] == 'd') {
                memcpy(&number, place, sizeof number);
            } else if (type[0] == 'f') {
                float is;
                memcpy(&is, place, sizeof is);
                number = is;
            } else if (type[0] == 'q' || type[0] == 'Q') {
                long long is;
                memcpy(&is, place, sizeof is);
                number = is;
            } else if (type[0] == 'i' || type[0] == 'I') {
                int is;
                memcpy(&is, place, sizeof is);
                number = is;
            } else {
                // The recognizer of a tap has another one inside that does the work.
                id part = type[0] == '@' && strstr(type, "Recognizer") && deeper > 0 ? object_getIvar(thing, ivars[at]) : nil;
                if (part) {
                    [into addObject:[NSString stringWithFormat:@"%s: %@ with", name, NSStringFromClass(object_getClass(part))]];
                    numbers_of(part, deeper - 1, into);
                }
                continue;
            }
            [into addObject:[NSString stringWithFormat:@"%s %g", name, number]];
        }
        free(ivars);
    }
}
void typing_tell_recognizers(UITouch *touch, void (^say)(NSString *)) {
    static NSMutableSet<NSString *> *told;
    if (!told) told = [NSMutableSet set];
    for (UIGestureRecognizer *one in touch.gestureRecognizers) {
        NSMutableArray<NSString *> *numbers = [NSMutableArray array];
        numbers_of(one, 1, numbers);
        NSString *line = [NSString stringWithFormat:@"a recognizer: %@ \"%@\" of a %@, %@", NSStringFromClass(object_getClass(one)), one.name, one.view.class, [numbers componentsJoinedByString:@", "]];
        if ([told containsObject:line]) continue;
        [told addObject:line];
        say(line);
    }
}
/// How often Slint's own display link ran. It has to rest while nothing moves. The class is there once Slint has made
/// its window, so this is asked again until then.
static int slint_ran, slint_links;
static void count_slints_link(void) {
    unsigned count = 0;
    Class *classes = objc_copyClassList(&count);
    SEL tick = NSSelectorFromString(@"tick:");
    for (unsigned at = 0; at < count; at++) {
        if (!strstr(class_getName(classes[at]), "apple_display_link")) continue;
        Method method = class_getInstanceMethod(classes[at], tick);
        if (!method) continue;
        void (*old)(id, SEL, id) = (void (*)(id, SEL, id))method_getImplementation(method);
        method_setImplementation(method, imp_implementationWithBlock(^(id self, id link) {
          slint_ran++;
          old(self, tick, link);
        }));
        slint_links++;
    }
    free(classes);
}
/// The app's own window, not one of the keyboard's.
static UIWindow *app_window(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes)
        if ([scene isKindOfClass:UIWindowScene.class])
            for (UIWindow *window in ((UIWindowScene *)scene).windows)
                if (window.windowLevel == UIWindowLevelNormal) return window;
    return nil;
}
/// What UIKit loads for its keyboard, and when. Each library is told once.
static void tell_the_libraries(void (^say)(NSString *line)) {
    static uint32_t told;
    uint32_t count = _dyld_image_count();
    if (count == told) return;
    NSMutableArray<NSString *> *names = [NSMutableArray array];
    for (uint32_t at = told; at < count; at++) {
        const char *path = _dyld_get_image_name(at);
        if (path && (strstr(path, "TextInput") || strstr(path, "Keyboard"))) [names addObject:@(path).lastPathComponent];
    }
    if (!told || names.count) say([NSString stringWithFormat:@"%u libraries are loaded, of the keyboard's %@", count, names.count ? [names componentsJoinedByString:@", "] : @"none"]);
    told = count;
}
/// A page over the whole app for three seconds, as the one that reads a QR code is. UIKit takes the app's own page out
/// of its window for that. The test asks for it by a file.
static void cover_the_app(void (^say)(NSString *line)) {
    UIViewController *presenter = app_window().rootViewController, *over = [UIViewController new];
    over.view.backgroundColor = UIColor.blackColor;
    over.modalPresentationStyle = UIModalPresentationFullScreen;
    say(@"a page comes over the whole app");
    [presenter presentViewController:over animated:YES completion:^{ say([NSString stringWithFormat:@"it covers the app, whose own page is in a window: %d", presenter.view.window != nil]); }];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 3 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      say(@"that page goes");
      [presenter dismissViewControllerAnimated:YES completion:^{ say([NSString stringWithFormat:@"it has gone, and the app's own page is in a window: %d", presenter.view.window != nil]); }];
    });
}
/// A view with one behind the keyboard, as our own code has it (KeyboardArea).
static UIView *laid_out_by_a_guide(UIView *in) {
    UIView *area = [[UIView alloc] initWithFrame:in.bounds], *covered = [UIView new];
    area.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    area.userInteractionEnabled = NO;
    covered.translatesAutoresizingMaskIntoConstraints = NO;
    [area addSubview:covered];
    [in addSubview:area];
    area.keyboardLayoutGuide.usesBottomSafeArea = NO;
    [NSLayoutConstraint activateConstraints:@[
        [covered.topAnchor constraintEqualToAnchor:area.keyboardLayoutGuide.topAnchor], [covered.bottomAnchor constraintEqualToAnchor:area.bottomAnchor],
        [covered.leadingAnchor constraintEqualToAnchor:area.leadingAnchor], [covered.trailingAnchor constraintEqualToAnchor:area.trailingAnchor]
    ]];
    return area;
}
static double place_of(UIView *area) {
    [area setNeedsLayout];
    [area layoutIfNeeded];
    return CGRectGetMinY(area.subviews.firstObject.frame);
}
static CGRect last_named;
/// Which ways lead to a guide that is right again after the window was moved. "kept" is only read, the next two are
/// mended each time, and the last two made anew.
static void tell_the_guides(void (^say)(NSString *line)) {
    static UIView *kept, *set, *back;
    UIWindow *own = app_window();
    UIView *host = own.rootViewController.view;
    if (!kept) {
        kept = laid_out_by_a_guide(host); set = laid_out_by_a_guide(host); back = laid_out_by_a_guide(host);
        say(@"GUIDES: three are made to be kept");
    }
    id<UICoordinateSpace> screen = own.screen.coordinateSpace;
    CGPoint corner = [own convertPoint:CGPointZero toCoordinateSpace:screen], scene = [own.windowScene.coordinateSpace convertPoint:CGPointZero toCoordinateSpace:screen];
    double named = CGRectGetMinY([own convertRect:last_named fromCoordinateSpace:screen]), is_kept = place_of(kept);
    [own setNeedsLayout];
    [own layoutIfNeeded];
    double after_a_layout = place_of(kept);
    set.keyboardLayoutGuide.usesBottomSafeArea = YES;
    set.keyboardLayoutGuide.usesBottomSafeArea = NO;
    double is_set = place_of(set);
    [back removeFromSuperview];
    [host addSubview:back];
    double is_back = place_of(back);
    UIView *fresh = laid_out_by_a_guide(host), *on_window = laid_out_by_a_guide(own);
    double is_fresh = place_of(fresh), is_on_window = place_of(on_window);
    [fresh removeFromSuperview];
    [on_window removeFromSuperview];
    say([NSString stringWithFormat:@"GUIDES: named %.1f | kept %.1f, after a layout %.1f, set again %.1f, put back %.1f, made now %.1f, on the window %.1f | %.0f high, the window's corner at %.0f,%.0f, the scene's at %.0f,%.0f",
        named, is_kept, after_a_layout, is_set, is_back, is_fresh, is_on_window, own.bounds.size.height, corner.x, corner.y, scene.x, scene.y]);
}
/// Where iOS shows its keyboard, at each frame. The view that holds it is UIKit's own and has no public name.
@interface TypingFrames : NSObject
@end
/// With LAYOUTS: each layout of the view that UIKit's guide is in, and whether the view behind the keyboard is animated by it.
static void listen_to_the_layouts(UIView *area, void (^say)(NSString *line)) {
    Method method = class_getInstanceMethod(area.class, @selector(layoutSubviews));
    IMP old = method_getImplementation(method);
    method_setImplementation(method, imp_implementationWithBlock(^(UIView *self) {
        UIView *behind = self.subviews.count > 1 ? self.subviews.lastObject : nil;
        CGRect was = behind.frame; NSUInteger had = behind.layer.animationKeys.count;
        ((void (*)(id, SEL))old)(self, @selector(layoutSubviews));
        say([NSString stringWithFormat:@"LAID OUT from %.1f to %.1f, %lu animations, then %lu, in a block of %.2f s, animations %d%@", was.origin.y, behind.frame.origin.y, had, behind.layer.animationKeys.count, UIView.inheritedAnimationDuration, UIView.areAnimationsEnabled, callers()]);
    }));
}
@implementation TypingFrames {
    NSString *_last;
    void (^_say)(NSString *line);
    CFTimeInterval _since;
    // What Slint's display link had counted as the measured second began. -1 before that, -2 behind it.
    int _ran;
}
- (instancetype)initWithSay:(void (^)(NSString *line))say {
    if ((self = [super init])) _say = say;
    return self;
}
static UIView *view_named(NSString *name, UIView *view) {
    if ([NSStringFromClass(view.class) containsString:name]) return view;
    for (UIView *one in view.subviews) {
        UIView *found = view_named(name, one);
        if (found) return found;
    }
    return nil;
}
/// Where the view is that UIKit lays out by its keyboard's guide, ours or Apple's page, and what shows of that.
- (void)tellTheGuide {
    static __weak UIView *placed, *reach;
    static NSString *told, *named;
    static int looked;
    BOOL ours = NSClassFromString(@"WinitUIView") != nil;
    if (!placed && looked++ % 20 == 0) {
        UIWindow *own = app_window();
        // In ours the first one goes by iOS's notices, the second by the guide. That comes with the first text.
        UIView *area = ours ? view_named(@"KeyboardArea", own) : nil;
        placed = !ours ? view_named(@"UIScrollView", own) : area.subviews.count > 1 ? area.subviews.lastObject : nil;
        static BOOL listens;
        if (area && !listens && NSProcessInfo.processInfo.environment[@"LAYOUTS"].length) { listens = YES; listen_to_the_layouts(area, _say); }
        reach = area.subviews.firstObject;
    }
    if (reach) {
        CALayer *is = reach.layer, *shows = is.presentationLayer ?: is;
        NSString *now = [NSString stringWithFormat:@"THE NOTICES name %.1f, %lu animations", is.position.y, is.animationKeys.count];
        if (![now isEqualToString:named]) { named = now; _say([now stringByAppendingFormat:@", and show %.1f", shows.position.y]); }
        // The view that holds both is as large as the window, so it is animated as that turns.
        static NSString *lies;
        CALayer *area = reach.superview.layer;
        now = [NSString stringWithFormat:@"THE AREA is %.0f x %.0f, %lu animations", area.bounds.size.width, area.bounds.size.height, area.animationKeys.count];
        if (![now isEqualToString:lies]) { lies = now; _say(now); }
    }
    UIView *view = placed;
    if (!view) return;
    if (NSProcessInfo.processInfo.environment[@"SHAPE"].length) {
        static NSString *framed;
        NSString *frame = NSStringFromCGRect(view.superview.keyboardLayoutGuide.layoutFrame);
        if (![frame isEqualToString:framed]) { framed = frame; _say([@"THE GUIDE'S FRAME is " stringByAppendingString:frame]); }
    }
    CGRect is = view.layer.frame, shows = (view.layer.presentationLayer ?: view.layer).frame;
    double at = ours ? CGRectGetMinY(is) : CGRectGetMaxY(is), shown = ours ? CGRectGetMinY(shows) : CGRectGetMaxY(shows);
    NSString *now = [NSString stringWithFormat:@"THE GUIDE is at %.1f, %lu animations", at, view.layer.animationKeys.count];
    if ([now isEqualToString:told]) return;
    told = now;
    _say([now stringByAppendingFormat:@", and shows at %.1f", shown]);
}
/// With SHAPE: how large the window and its screen are, and what iOS wants kept free at its edges, as it changes.
- (void)tellTheShape {
    static NSString *told;
    UIWindow *own = app_window();
    if (!own) return;
    UIScreen *screen = own.screen;
    CGSize window = own.bounds.size, whole = screen.bounds.size, first = UIScreen.mainScreen.bounds.size;
    CGPoint corner = [own convertPoint:CGPointZero toCoordinateSpace:screen.coordinateSpace], end = [own convertPoint:CGPointMake(window.width, window.height) toCoordinateSpace:screen.coordinateSpace];
    UIEdgeInsets kept = own.safeAreaInsets;
    UITraitCollection *traits = own.traitCollection;
    NSString *now = [NSString stringWithFormat:@"THE WINDOW is %.1f x %.1f, from %.1f,%.1f to %.1f,%.1f of a screen of %.1f x %.1f, the first screen has %.1f x %.1f, kept free: %.1f above, %.1f left, %.1f below, %.1f right, size classes %ld x %ld", window.width, window.height, corner.x, corner.y, end.x, end.y, whole.width, whole.height, first.width, first.height, kept.top, kept.left, kept.bottom, kept.right, (long)traits.horizontalSizeClass, (long)traits.verticalSizeClass];
    if (![now isEqualToString:told]) { told = now; _say(now); }
}
- (void)frame:(CADisplayLink *)link {
    tell_the_libraries(_say);
    [self tellTheGuide];
    if (NSProcessInfo.processInfo.environment[@"SHAPE"].length) [self tellTheShape];
    static int frames;
    if (!slint_links && frames % 30 == 29 && frames < 3000 && NSClassFromString(@"WinitUIView")) count_slints_link();
    NSString *cover = [NSProcessInfo.processInfo.environment[@"OUT"] stringByAppendingPathComponent:@"cover.txt"];
    if (++frames % 15 == 0 && [NSFileManager.defaultManager removeItemAtPath:cover error:nil]) cover_the_app(_say);
    NSString *guides = [NSProcessInfo.processInfo.environment[@"OUT"] stringByAppendingPathComponent:@"guides.txt"];
    if (frames % 15 == 7 && [NSFileManager.defaultManager removeItemAtPath:guides error:nil]) tell_the_guides(_say);
    NSMutableString *now = [NSMutableString string];
    if ([UIWindow respondsToSelector:@selector(allWindowsIncludingInternalWindows:onlyVisibleWindows:)])
        for (UIWindow *window in [UIWindow allWindowsIncludingInternalWindows:YES onlyVisibleWindows:YES]) {
            UIView *host = view_named(@"InputSetHostView", window);
            if (!host) continue;
            CALayer *layer = host.layer.presentationLayer ?: host.layer;
            CGRect at = [layer.superlayer convertRect:layer.frame toLayer:window.layer.presentationLayer ?: window.layer];
            CGPoint corner = [window convertPoint:CGPointZero toCoordinateSpace:window.screen.coordinateSpace];
            [now appendFormat:@" %.0f x %.1f at %.1f, alpha %.2f, in %@;", at.size.width, at.size.height, at.origin.y, layer.opacity, window.class];
            if (corner.x || corner.y || at.origin.x) [now appendFormat:@" its left at %.1f, that window's corner at %.0f,%.0f;", at.origin.x, corner.x, corner.y];
        }
    CFTimeInterval rests = CACurrentMediaTime() - _since;
    if ([now isEqualToString:_last]) {
        if (_ran == -2 && slint_links && rests < 1.5) _ran = -1;
        if (_ran == -1 && rests > 1.5) _ran = slint_ran;
        if (_ran >= 0 && rests > 2.5) {
            _say([NSString stringWithFormat:@"the keyboard rests, and in a second Slint's display link ran %d times", slint_ran - _ran]);
            _ran = -3;
        }
        return;
    }
    _last = [now copy];
    _since = CACurrentMediaTime();
    _ran = slint_links ? -1 : -2;
    _say([@"iOS shows its keyboard" stringByAppendingString:now.length ? now : @" nowhere"]);
}
@end
void views_frames(void (^say)(NSString *line)) {
    static TypingFrames *frames;
    frames = [[TypingFrames alloc] initWithSay:say];
    [[CADisplayLink displayLinkWithTarget:frames selector:@selector(frame:)] addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
    say([NSString stringWithFormat:@"reduced motion %d, cross-fades %d", UIAccessibilityIsReduceMotionEnabled(), UIAccessibilityPrefersCrossFadeTransitions()]);
}
/// A phone that is busy just as its keyboard comes. The test asks by a file for so many milliseconds of it.
static void be_busy(void (^say)(NSString *line)) {
    NSString *path = [NSProcessInfo.processInfo.environment[@"OUT"] stringByAppendingPathComponent:@"block.txt"];
    int asked = [NSString stringWithContentsOfFile:path encoding:NSUTF8StringEncoding error:nil].intValue;
    [NSFileManager.defaultManager removeItemAtPath:path error:nil];
    if (!asked) return;
    // Behind the frame in which the keyboard sets out.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
      say([NSString stringWithFormat:@"the app is busy for %d ms", asked]);
      usleep(asked * 1000);
    });
}
/// Who in the app's window has the keyboard.
static NSString *holder(UIView *view) {
    if (view.isFirstResponder) return NSStringFromClass(view.class);
    for (UIView *one in view.subviews) {
        NSString *found = holder(one);
        if (found) return found;
    }
    return nil;
}
void views_keyboard(void (^say)(NSString *line)) {
    [NSNotificationCenter.defaultCenter addObserverForName:UIKeyboardWillShowNotification object:nil queue:nil usingBlock:^(NSNotification *_) { be_busy(say); }];
    [NSNotificationCenter.defaultCenter addObserverForName:UIKeyboardWillChangeFrameNotification object:nil queue:nil usingBlock:^(NSNotification *note) {
      last_named = [note.userInfo[UIKeyboardFrameEndUserInfoKey] CGRectValue];
    }];
    for (NSNotificationName name in @[ UIKeyboardWillShowNotification, UIKeyboardDidShowNotification, UIKeyboardWillHideNotification, UIKeyboardDidHideNotification, UIKeyboardWillChangeFrameNotification ])
        [NSNotificationCenter.defaultCenter addObserverForName:name object:nil queue:nil usingBlock:^(NSNotification *note) {
          CGRect begin = [note.userInfo[UIKeyboardFrameBeginUserInfoKey] CGRectValue], end = [note.userInfo[UIKeyboardFrameEndUserInfoKey] CGRectValue];
          NSString *way = CGRectEqualToRect(begin, end) ? @"it stays" : [NSString stringWithFormat:@"FROM %@", NSStringFromCGRect(begin)];
          UIWindow *own = app_window();
          CGSize window = own.bounds.size, screen = UIScreen.mainScreen.bounds.size;
          CGPoint corner = [own convertPoint:CGPointZero toCoordinateSpace:own.screen.coordinateSpace];
          if (NSProcessInfo.processInfo.environment[@"SHAPE"].length && [note.object isKindOfClass:UIScreen.class]) {
              CGSize its = [(UIScreen *)note.object bounds].size;
              say([NSString stringWithFormat:@"THE NOTICE'S SCREEN has %.1f x %.1f, %@", its.width, its.height, note.object == own.screen ? @"the window's" : @"not the window's"]);
          }
          say([NSString stringWithFormat:@"%@, %@, %@, in %@ s, window %.0f x %.0f, screen %.0f x %.0f, the window's corner at %.0f,%.0f, curve %@, local %@, for %@", name, NSStringFromCGRect(end), way, note.userInfo[UIKeyboardAnimationDurationUserInfoKey], window.width, window.height, screen.width, screen.height, corner.x, corner.y, note.userInfo[UIKeyboardAnimationCurveUserInfoKey], note.userInfo[UIKeyboardIsLocalUserInfoKey] ?: @"missing", holder(own) ?: @"nobody"]);
          // Usually it is posted for the window's own screen.
          if (note.object != own.screen) {
              UIScreen *its = [note.object isKindOfClass:UIScreen.class] ? note.object : nil;
              say([NSString stringWithFormat:@"THAT NOTICE is not for the window's screen but for %@ 0x%lx, %.1f x %.1f, %@, of %lu screens", note.object ? NSStringFromClass([note.object class]) : @"nothing", (unsigned long)(__bridge void *)note.object, its.bounds.size.width, its.bounds.size.height, its && its == UIScreen.mainScreen ? @"the main one" : @"not the main one", (unsigned long)UIScreen.screens.count]);
              CGSize pixels = its.nativeBounds.size, ours = own.screen.nativeBounds.size;
              say([NSString stringWithFormat:@"THAT SCREEN has %.0f x %.0f pixels, the window's %.0f x %.0f: %@", pixels.width, pixels.height, ours.width, ours.height, note.object]);
          }
          // iOS can post it inside an animation of its own, whose time a view that is moved here would take over.
          NSTimeInterval around = UIView.inheritedAnimationDuration;
          if (around > 0) say([NSString stringWithFormat:@"THAT NOTICE came inside an animation of %.4g s", around]);
        }];
}
