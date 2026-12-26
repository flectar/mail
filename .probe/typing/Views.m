// What iOS puts on the screen for a word that the keyboard corrected, and which view gets a finger there. A probe
// only, for the test apps: the names are iOS's private ones.
#import "Views.h"
#import <QuartzCore/QuartzCore.h>
#import <objc/runtime.h>

@interface UIWindow (Internal)
+ (NSArray<UIWindow *> *)allWindowsIncludingInternalWindows:(BOOL)internal onlyVisibleWindows:(BOOL)visible;
@end

static NSString *said(UIView *view) {
    CGRect at = [view convertRect:view.bounds toView:nil];
    NSMutableString *line = [NSMutableString stringWithFormat:@"%@ %d,%d %dx%d", view.class, (int)at.origin.x, (int)at.origin.y, (int)at.size.width, (int)at.size.height];
    if (view.hidden) [line appendString:@" hidden"];
    if (view.alpha < 1) [line appendFormat:@" alpha %.2f", view.alpha];
    if (!view.userInteractionEnabled) [line appendString:@" untouchable"];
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
          for (UIView *view in window.subviews) find(view, @[ @"Lollipop", @"TextCursorView", @"Loupe", @"Magnif" ], NO, found);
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
