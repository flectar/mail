// What iOS puts on the screen for a word that the keyboard corrected, and which view gets a finger there. A probe
// only, for the test apps: the names are iOS's private ones.
#import "Views.h"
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
