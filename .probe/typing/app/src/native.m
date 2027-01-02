// Apple's own text fields, what any text field holds as UIKit sees it, and the same questions put to one of ours
// and one of Apple's.
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#import "../../Views.h"

extern void typing_set_text(const char *text);
extern void typing_focus(int field);
extern void typing_finish(const char *way);
extern void typing_main(void);

static NSString *env(NSString *name) { return NSProcessInfo.processInfo.environment[name] ?: @""; }
static BOOL is_native(void) { return [env(@"KIND") isEqualToString:@"native"]; }

/// Adds a line to a file of the folder that the test reads.
static void say(NSString *name, NSString *line) {
    NSString *path = [env(@"OUT") stringByAppendingPathComponent:[name stringByAppendingString:@".txt"]];
    if (![NSFileManager.defaultManager fileExistsAtPath:path])
        [NSFileManager.defaultManager createFileAtPath:path contents:nil attributes:@{NSFilePosixPermissions : @0666}];
    line = [[line stringByReplacingOccurrencesOfString:@"\n" withString:@"⏎"] stringByAppendingString:@"\n"];
    NSFileHandle *file = [NSFileHandle fileHandleForWritingAtPath:path];
    [file seekToEndOfFile];
    [file writeData:[line dataUsingEncoding:NSUTF8StringEncoding]];
    [file closeFile];
}
void typing_say(const char *name, const char *line) { say(@(name), @(line)); }

static UIView *responder_in(UIView *view) {
    if (view.isFirstResponder) return view;
    for (UIView *one in view.subviews) {
        UIView *found = responder_in(one);
        if (found) return found;
    }
    return nil;
}
static UIView *responder(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) continue;
        for (UIWindow *window in ((UIWindowScene *)scene).windows) {
            UIView *found = responder_in(window);
            if (found) return found;
        }
    }
    return nil;
}

static NSInteger place(id<UITextInput> input, UITextPosition *position) {
    return position ? [input offsetFromPosition:input.beginningOfDocument toPosition:position] : -1;
}

/// The text with [ and ] around what is marked, and | or { and } for the selection.
static NSString *shown(id<UITextInput> input) {
    NSMutableString *text = [NSMutableString string];
    UITextRange *all = [input textRangeFromPosition:input.beginningOfDocument toPosition:input.endOfDocument];
    [text appendString:[input textInRange:all] ?: @""];
    if ([(id)input respondsToSelector:@selector(isSecureTextEntry)] && ((id<UITextInputTraits>)input).isSecureTextEntry)
        text = [[@"" stringByPaddingToLength:text.length withString:@"*" startingAtIndex:0] mutableCopy];
    UITextRange *marked = input.markedTextRange, *selected = input.selectedTextRange;
    void (^put)(NSInteger, NSString *) = ^(NSInteger at, NSString *sign) {
      if (at >= 0 && at <= (NSInteger)text.length) [text insertString:sign atIndex:at];
    };
    NSMutableArray *signs = [NSMutableArray array];
    NSInteger from = selected ? place(input, selected.start) : -1, to = selected ? place(input, selected.end) : -1;
    if (marked) [signs addObject:@[ @(place(input, marked.start)), @0, @"[" ]];
    if (from == to) [signs addObject:@[ @(from), @1, @"|" ]];
    else [signs addObjectsFromArray:@[ @[ @(from), @1, @"{" ], @[ @(to), @2, @"}" ] ]];
    if (marked) [signs addObject:@[ @(place(input, marked.end)), @3, @"]" ]];
    [signs sortUsingComparator:^(NSArray *a, NSArray *b) {
      return [a[0] isEqual:b[0]] ? [b[1] compare:a[1]] : [b[0] compare:a[0]];
    }];
    for (NSArray *sign in signs) put([sign[0] integerValue], sign[2]);
    return text;
}

static void tell_text(NSString *now);
static void listen_while_typing(UIView *view);
static void listen_to_the_owner(UIView *view);
static void listen_to_the_menus(UIView *view);
static BOOL is_form(void) { return [env(@"PAGE") isEqualToString:@"form"]; }
static void watch(void) {
    __block NSString *last = nil;
    NSTimer *timer = [NSTimer timerWithTimeInterval:0.016 repeats:YES block:^(NSTimer *_) {
      UIView *view = responder();
      if (env(@"OWNER").length) listen_to_the_owner(view);
      if (is_form() && [view conformsToProtocol:@protocol(UITextInput)]) listen_to_the_menus(view);
      if (env(@"EDITS").length && ![env(@"PAGE") isEqualToString:@"menu"]) listen_while_typing(view);
      NSString *now = [view conformsToProtocol:@protocol(UITextInput)] ? shown((id<UITextInput>)view)
                      : view ? [@"a " stringByAppendingString:NSStringFromClass(view.class)] : @"nothing";
      if (![now isEqualToString:last]) {
          say(@"uikit", now);
          if ([env(@"PAGE") isEqualToString:@"menu"] || is_form() || env(@"MOVES").length) tell_text(now);
      }
      last = now;
    }];
    [NSRunLoop.mainRunLoop addTimer:timer forMode:NSRunLoopCommonModes];
}

// How the test brings up the keyboard it asks for. "own" is Apple's: a responder that says which one it wants,
// https://developer.apple.com/documentation/uikit/uiresponder/textinputmode . "only" makes it the only one there is
// and "prepare" also reads it in again, as WebKit's own tests do in Tools/WebKitTestRunner/ios/TestControllerIOS.mm .
// "set" chooses it as the key with the globe does.
@interface UIKeyboardInputMode : UITextInputMode
+ (UIKeyboardInputMode *)keyboardInputModeWithIdentifier:(NSString *)identifier;
@end
@interface UIKeyboardInputModeController : NSObject
+ (UIKeyboardInputModeController *)sharedInputModeController;
@property (nonatomic, strong) UIKeyboardInputMode *currentInputMode;
@end
@interface UIKeyboardImpl : UIView
+ (UIKeyboardImpl *)activeInstance;
+ (UIKeyboardImpl *)sharedInstance;
- (void)setCorrectionLearningAllowed:(BOOL)allowed;
- (void)prepareKeyboardInputModeFromPreferences:(UIKeyboardInputMode *)mode;
@end
static id one_mode;
static id current_mode(id self, SEL _cmd) { return one_mode; }
static NSArray *all_modes(id self, SEL _cmd) { return @[ one_mode ]; }
static NSString *identifier_of(id mode) { return mode ? [mode valueForKey:@"identifier"] : @"none"; }
static UITextInputMode *mode_of(NSString *identifier) {
    for (UITextInputMode *mode in UITextInputMode.activeInputModes)
        if ([identifier_of(mode) isEqualToString:identifier]) return mode;
    NSString *language = [identifier componentsSeparatedByString:@"@"].firstObject;
    for (UITextInputMode *mode in UITextInputMode.activeInputModes)
        if ([[identifier_of(mode) componentsSeparatedByString:@"@"].firstObject isEqualToString:language]) return mode;
    return nil;
}
static NSString *wanted;
static id wanted_mode(id self, SEL _cmd) { return mode_of(wanted); }
static BOOL is_way(NSString *way) {
    NSString *chosen = env(@"WAY").length ? env(@"WAY") : @"own";
    return [chosen isEqualToString:way];
}
static id board(void) {
    Class class = NSClassFromString(@"UIKeyboardImpl");
    return [class activeInstance] ?: [class sharedInstance];
}
static void use_keyboard(NSString *identifier) {
    wanted = identifier;
    say(@"modes", [NSString stringWithFormat:@"wanted %@ by \"%@\", among the active ones: %@", identifier, env(@"WAY"), mode_of(identifier) ? @"yes" : @"NO"]);
    if (is_way(@"own")) {
        for (NSString *name in @[ @"UIResponder", @"UITextField", @"UITextView" ])
            class_replaceMethod(NSClassFromString(name), @selector(textInputMode), (IMP)wanted_mode, "@@:");
        return;
    }
    if (is_way(@"set")) return;
    one_mode = [NSClassFromString(@"UIKeyboardInputMode") keyboardInputModeWithIdentifier:identifier];
    Class controller = NSClassFromString(@"UIKeyboardInputModeController");
    say(@"modes", [NSString stringWithFormat:@"got %@ of %@", one_mode, controller]);
    if (!one_mode) return;
    for (NSString *name in @[ @"currentInputMode", @"currentInputModeInPreference", @"activeInputModes" ]) {
        Method method = class_getInstanceMethod(controller, NSSelectorFromString(name));
        if (method) method_setImplementation(method, [name isEqual:@"activeInputModes"] ? (IMP)all_modes : (IMP)current_mode);
        else say(@"modes", [@"there is no " stringByAppendingString:name]);
    }
    if (is_way(@"prepare")) {
        if ([board() respondsToSelector:@selector(prepareKeyboardInputModeFromPreferences:)]) [board() prepareKeyboardInputModeFromPreferences:nil];
        else say(@"modes", [NSString stringWithFormat:@"%@ prepares nothing", board()]);
    }
}
/// Once a keyboard is there: the mode that the text field says, and the one that is in use.
static void after_the_keyboard(void) {
    [NSNotificationCenter.defaultCenter addObserverForName:UIKeyboardDidShowNotification object:nil queue:nil usingBlock:^(NSNotification *_) {
      UIKeyboardInputModeController *controller = [NSClassFromString(@"UIKeyboardInputModeController") sharedInputModeController];
      if (is_way(@"set") && wanted && mode_of(wanted)) controller.currentInputMode = (UIKeyboardInputMode *)mode_of(wanted);
      dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.4 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
        UIView *view = responder();
        say(@"modes", [NSString stringWithFormat:@"the keyboard is there: a %@ says %@, in use is %@", view.class, identifier_of(view.textInputMode), identifier_of(controller.currentInputMode)]);
      });
    }];
}
/// What is typed in one run doesn't change what the keyboard corrects in the next one.
static void learn_nothing(void) {
    [NSNotificationCenter.defaultCenter addObserverForName:UIKeyboardWillShowNotification object:nil queue:nil usingBlock:^(NSNotification *_) {
      id board = [NSClassFromString(@"UIKeyboardImpl") activeInstance];
      if ([board respondsToSelector:@selector(setCorrectionLearningAllowed:)]) [board setCorrectionLearningAllowed:NO];
      else say(@"modes", [NSString stringWithFormat:@"%@ always learns", board]);
    }];
}

// For the menu: what fingers do, and what comes of it, each with the time since the last finger.
static CFAbsoluteTime last_finger;
static NSString *field_name = @"?";
static void tell(NSString *what) {
    say(@"log", [NSString stringWithFormat:@"  %5d ms  %@", (int)((CFAbsoluteTimeGetCurrent() - last_finger) * 1000), what]);
}
/// The lines of a library that was built with a trace.
void typing_tell(const char *line) { tell(@(line)); }
/// Keeps the app busy after what a finger does, as a slow phone is while its keyboard comes. The test writes for how
/// many ms, after each of the next landings and lifts.
static void be_busy_after(UIEvent *event) {
    static NSMutableArray<NSString *> *left;
    if (event.type != UIEventTypeTouches) return;
    for (UITouch *touch in event.allTouches) {
        if (touch.phase != UITouchPhaseBegan && touch.phase != UITouchPhaseEnded) continue;
        NSString *path = [env(@"OUT") stringByAppendingPathComponent:@"busy.txt"];
        NSString *all = [NSString stringWithContentsOfFile:path encoding:NSUTF8StringEncoding error:nil];
        if (all.length) {
            [NSFileManager.defaultManager removeItemAtPath:path error:nil];
            left = [[all componentsSeparatedByString:@" "] mutableCopy];
        }
        if (!left.count) return;
        // With a "w" the app does nothing once it has done all there was to do and would wait, which is when UIKit
        // lays out its views. What it does next is then for its timers to say, and only then for the fingers.
        NSString *next = left.firstObject;
        [left removeObjectAtIndex:0];
        BOOL later = [next hasPrefix:@"w"];
        int ms = (later ? [next substringFromIndex:1] : next).intValue;
        if (!ms) continue;
        void (^stand_still)(void) = ^{
          [NSThread sleepForTimeInterval:ms / 1000.];
          tell([NSString stringWithFormat:@"the app was busy for %d ms", ms]);
        };
        if (!later) {
            stand_still();
            continue;
        }
        CFRunLoopObserverRef observer = CFRunLoopObserverCreateWithHandler(NULL, kCFRunLoopBeforeWaiting, false, LONG_MAX, ^(CFRunLoopObserverRef _, CFRunLoopActivity __) { stand_still(); });
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, kCFRunLoopCommonModes);
        CFRelease(observer);
    }
}
@implementation UIApplication (Typing)
- (void)typing_sendEvent:(UIEvent *)event {
    if (event.type == UIEventTypeTouches)
        for (UITouch *touch in event.allTouches) {
            static CGPoint moved;
            CGPoint now = [touch locationInView:nil];
            if (touch.phase == UITouchPhaseMoved && env(@"MOVES").length && fabs(now.x - moved.x) + fabs(now.y - moved.y) >= 1) {
                moved = now;
                tell([NSString stringWithFormat:@"a finger moves to %d,%d", (int)round(now.x), (int)round(now.y)]);
            }
            NSString *does = touch.phase == UITouchPhaseBegan ? @"comes down" : touch.phase == UITouchPhaseEnded ? @"lifts" : touch.phase == UITouchPhaseCancelled ? @"is taken away" : nil;
            if (!does) continue;
            CGPoint at = [touch locationInView:nil];
            last_finger = CFAbsoluteTimeGetCurrent();
            tell([NSString stringWithFormat:@"a finger %@ at %d,%d, tap %lu, in a %@", does, (int)at.x, (int)at.y, (unsigned long)touch.tapCount, touch.view.class]);
            static NSTimeInterval landed;
            if (!env(@"OWN").length || touch.phase != UITouchPhaseBegan) continue;
            tell([NSString stringWithFormat:@"it really came %d ms after the one before", (int)round((touch.timestamp - landed) * 1000)]);
            landed = touch.timestamp;
        }
    // An experiment: iOS hears that the selection will change before our text field does anything with the finger.
    BOOL counts = NO;
    if (env(@"BEFORE").length && event.type == UIEventTypeTouches)
        for (UITouch *touch in event.allTouches) counts |= touch.phase == UITouchPhaseBegan || touch.phase == UITouchPhaseEnded;
    UIView<UITextInput> *view = counts ? (UIView<UITextInput> *)responder() : nil;
    if (![view conformsToProtocol:@protocol(UITextInput)]) view = nil;
    if (view) {
        tell([NSString stringWithFormat:@"told before: %@", view.inputDelegate.class]);
        [view.inputDelegate selectionWillChange:view];
    }
    [self typing_sendEvent:event];
    if (view) [view.inputDelegate selectionDidChange:view];
    be_busy_after(event);
}
@end
static NSString *titles(NSArray<UIMenuElement *> *elements) {
    NSMutableArray *said = [NSMutableArray array];
    for (UIMenuElement *one in elements)
        [said addObject:[one isKindOfClass:UIMenu.class] ? [NSString stringWithFormat:@"%@(%@)", one.title, titles(((UIMenu *)one).children)] : [NSString stringWithFormat:@"\"%@\"", one.title]];
    return [said componentsJoinedByString:@" "];
}
/// Puts a line into the log before what a method of our view does.
static void listen(Class class, NSString *name, void (^before)(NSArray *)) {
    SEL selector = NSSelectorFromString(name);
    Method method = class_getInstanceMethod(class, selector);
    if (!method) return tell([@"NO " stringByAppendingString:name]);
    IMP old = method_getImplementation(method);
    if ([name componentsSeparatedByString:@":"].count == 2)
        method_setImplementation(method, imp_implementationWithBlock(^(id self, id a) {
          before(@[ a ?: NSNull.null ]);
          ((void (*)(id, SEL, id))old)(self, selector, a);
          tell([name stringByAppendingString:@" is done"]);
        }));
    else
        method_setImplementation(method, imp_implementationWithBlock(^(id self, id a, id b, id c) {
          before(@[ a, b, c ]);
          ((void (*)(id, SEL, id, id, id))old)(self, selector, a, b, c);
        }));
}
static void listen_to_lines(UIView<UITextInput> *view);
static void listen_to(Class class) {
    listen(class, @"editMenuInteraction:willPresentMenuForConfiguration:animator:", ^(NSArray *all) {
      tell([field_name stringByAppendingString:@": THE MENU COMES"]);
      [(id<UIEditMenuInteractionAnimating>)all[2] addCompletion:^{ tell(@"the menu is there"); }];
    });
    listen(class, @"editMenuInteraction:willDismissMenuForConfiguration:animator:", ^(NSArray *all) {
      tell([field_name stringByAppendingString:@": THE MENU GOES"]);
      [(id<UIEditMenuInteractionAnimating>)all[2] addCompletion:^{ tell(@"the menu is gone"); }];
    });
    for (NSString *action in @[ @"cut:", @"copy:", @"paste:", @"pasteAndMatchStyle:", @"select:", @"selectAll:" ])
        listen(class, action, ^(NSArray *_) { tell([@"UIKit asks for " stringByAppendingString:action]); });
    SEL asks = @selector(editMenuInteraction:menuForConfiguration:suggestedActions:);
    Method method = class_getInstanceMethod(class, asks);
    if (!method) return tell(@"NO menu of our own");
    UIMenu *(*old)(id, SEL, id, id, id) = (UIMenu *(*)(id, SEL, id, id, id))method_getImplementation(method);
    method_setImplementation(method, imp_implementationWithBlock(^UIMenu *(id self, id menu, id configuration, NSArray *actions) {
      tell([NSString stringWithFormat:@"%@: a menu: %@", field_name, titles(actions)]);
      UIMenu *ours = old(self, asks, menu, configuration, actions);
      if (ours) tell([NSString stringWithFormat:@"%@: ours instead: %@", field_name, titles(ours.children)]);
      return ours;
    }));
}
static CGRect moved(CGRect rect, CGRect whole) {
    NSString *way = env(@"RECT");
    if ([way isEqualToString:@"inset"]) return CGRectIntersection(rect, CGRectInset(whole, 20, 0));
    if ([way isEqualToString:@"more"]) return CGRectIntersection(rect, CGRectInset(whole, 40, 0));
    if ([way isEqualToString:@"middle"]) return CGRectMake(CGRectGetMidX(rect) - 100, rect.origin.y, 200, rect.size.height);
    if ([way isEqualToString:@"left"]) return CGRectMake(rect.origin.x, rect.origin.y, 110, rect.size.height);
    if ([way isEqualToString:@"line"]) return CGRectMake(rect.origin.x, CGRectGetMaxY(rect) - 20, rect.size.width, 20);
    return rect;
}
/// Writes where the menu points, and with POINT or RECT points it elsewhere.
static void listen_to_places(Class class) {
    Method method = class_getInstanceMethod(class, @selector(editMenuInteraction:targetRectForConfiguration:));
    if (!method) return tell(@"NO target");
    CGRect (*old)(id, SEL, id, id) = (CGRect (*)(id, SEL, id, id))method_getImplementation(method);
    __block NSString *last = nil;
    method_setImplementation(method, imp_implementationWithBlock(^CGRect(UIView *self, id menu, UIEditMenuConfiguration *configuration) {
      CGRect whole = self.bounds, was = old(self, @selector(editMenuInteraction:targetRectForConfiguration:), menu, configuration), rect = moved(was, whole);
      NSString *now = [NSString stringWithFormat:@"the target is %@, given as %@, from %@, in a view of %@", NSStringFromCGRect(was), NSStringFromCGRect(rect), NSStringFromCGPoint(configuration.sourcePoint), NSStringFromCGRect([self convertRect:whole toView:nil])];
      if (![now isEqualToString:last]) tell(last = now);
      return rect;
    }));
    Method shows = class_getInstanceMethod(UIEditMenuInteraction.class, @selector(presentEditMenuWithConfiguration:));
    void (*present)(id, SEL, id) = (void (*)(id, SEL, id))method_getImplementation(shows);
    method_setImplementation(shows, imp_implementationWithBlock(^(UIEditMenuInteraction *self, UIEditMenuConfiguration *configuration) {
      NSString *way = env(@"POINT");
      CGRect rect = [(id<UIEditMenuInteractionDelegate>)self.view editMenuInteraction:self targetRectForConfiguration:configuration];
      CGPoint point = configuration.sourcePoint;
      if ([way isEqualToString:@"zero"]) point = CGPointZero;
      if ([way isEqualToString:@"origin"]) point = rect.origin;
      if ([way isEqualToString:@"above"]) point = CGPointMake(CGRectGetMidX(rect), CGRectGetMinY(rect));
      if ([way isEqualToString:@"below"]) point = CGPointMake(CGRectGetMidX(rect), CGRectGetMaxY(rect));
      present(self, @selector(presentEditMenuWithConfiguration:), [UIEditMenuConfiguration configurationWithIdentifier:configuration.identifier sourcePoint:point]);
    }));
}
/// Who calls: the names of the methods on the way here, without the app's own.
static NSString *callers_up_to(NSUInteger most);
static NSString *callers(void) { return callers_up_to(MAX(9, env(@"CALLERS").integerValue)); }
static NSString *callers_up_to(NSUInteger most) {
    NSMutableArray *names = [NSMutableArray array];
    for (NSString *frame in NSThread.callStackSymbols) {
        NSArray *words = [[frame componentsSeparatedByCharactersInSet:NSCharacterSet.whitespaceCharacterSet] filteredArrayUsingPredicate:[NSPredicate predicateWithFormat:@"length > 0"]];
        if (words.count < 5 || [words[1] isEqualToString:@"typing"]) continue;
        NSString *name = [[words subarrayWithRange:NSMakeRange(3, words.count - 5)] componentsJoinedByString:@" "];
        if ([name hasPrefix:@"_dispatch"] || [name hasPrefix:@"__CF"] || [name hasPrefix:@"CFRunLoop"] || [name hasPrefix:@"GS"]) continue;
        [names addObject:name];
        if (names.count == most) break;
    }
    return [names componentsJoinedByString:@" < "];
}
/// Puts every change that iOS makes to our text into the log, with who asks for it.
static void listen_to_edits(Class class) {
    void (^wrap)(SEL, id (^)(IMP)) = ^(SEL selector, id (^with)(IMP)) {
      Method method = class_getInstanceMethod(class, selector);
      if (!method) return tell([@"NO " stringByAppendingString:NSStringFromSelector(selector)]);
      IMP new = imp_implementationWithBlock(with(method_getImplementation(method)));
      if (!class_addMethod(class, selector, new, method_getTypeEncoding(method))) method_setImplementation(method, new);
    };
    NSString *(^range)(id<UITextInput>, UITextRange *) = ^(id<UITextInput> view, UITextRange *r) {
      return r ? [NSString stringWithFormat:@"%ld to %ld", (long)place(view, r.start), (long)place(view, r.end)] : @"nothing";
    };
    wrap(@selector(setSelectedTextRange:), ^id(IMP old) {
      return ^(id<UITextInput> self, UITextRange *r) {
        tell([NSString stringWithFormat:@"iOS SELECTS %@, by %@", range(self, r), callers()]);
        ((void (*)(id, SEL, id))old)(self, @selector(setSelectedTextRange:), r);
      };
    });
    wrap(@selector(replaceRange:withText:), ^id(IMP old) {
      return ^(id<UITextInput> self, UITextRange *r, NSString *text) {
        tell([NSString stringWithFormat:@"iOS REPLACES %@ with \"%@\", by %@", range(self, r), text, callers_up_to(30)]);
        // As Apple's own field does it, inside the replacement itself.
        BOOL at_once = [env(@"TOLD") isEqualToString:@"now"], as_theirs = [env(@"TOLD") isEqualToString:@"apple"];
        if (at_once) [self.inputDelegate textWillChange:self];
        if (as_theirs) { [self.inputDelegate selectionWillChange:self]; [self.inputDelegate selectionDidChange:self]; }
        CFAbsoluteTime began = CFAbsoluteTimeGetCurrent();
        ((void (*)(id, SEL, id, id))old)(self, @selector(replaceRange:withText:), r, text);
        tell([NSString stringWithFormat:@"the replacement took our field %.1f ms", (CFAbsoluteTimeGetCurrent() - began) * 1000]);
        if (at_once || as_theirs) [self.inputDelegate textDidChange:self];
        if (at_once || as_theirs || !env(@"TOLD").length) return;
        // Whether iOS's empty bubble goes when the keyboard is told of a change once more.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
          BOOL of_text = [env(@"TOLD") isEqualToString:@"text"];
          tell(@"the keyboard is told once more");
          if (of_text) [self.inputDelegate textWillChange:self]; else [self.inputDelegate selectionWillChange:self];
          if (of_text) [self.inputDelegate textDidChange:self]; else [self.inputDelegate selectionDidChange:self];
        });
      };
    });
    wrap(@selector(insertText:), ^id(IMP old) {
      return ^(id self, NSString *text) {
        tell([NSString stringWithFormat:@"iOS INSERTS \"%@\", by %@", text, callers_up_to([text isEqualToString:@" "] ? 30 : 9)]);
        ((void (*)(id, SEL, id))old)(self, @selector(insertText:), text);
      };
    });
    for (NSString *name in @[ @"deleteBackward", @"unmarkText" ]) {
        SEL selector = NSSelectorFromString(name);
        wrap(selector, ^id(IMP old) {
          return ^(id self) {
            tell([NSString stringWithFormat:@"iOS CALLS %@, by %@", name, callers()]);
            ((void (*)(id, SEL))old)(self, selector);
          };
        });
    }
    for (NSString *name in @[ @"setMarkedText:selectedRange:", @"setAttributedMarkedText:selectedRange:" ]) {
        SEL selector = NSSelectorFromString(name);
        if (!class_getInstanceMethod(class, selector)) continue;
        wrap(selector, ^id(IMP old) {
          return ^(id self, id text, NSRange r) {
            tell([NSString stringWithFormat:@"iOS MARKS \"%@\" %@, by %@", text, NSStringFromRange(r), callers()]);
            ((void (*)(id, SEL, id, NSRange))old)(self, selector, text, r);
          };
        });
    }
}
/// NEXT=winit gives our text view UIKit's own next responder back, which is winit's view. With NEXT=refuse that one
/// doesn't take the keyboard. Either way the log says when it is offered that.
static void change_the_chain(UIView *view) {
    if (![NSStringFromClass(view.class) hasPrefix:@"Slint"] || !env(@"NEXT")) return;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
      Class winit = view.superview.class;
      if (env(@"NEXT").length) {
          Method usual = class_getInstanceMethod(UIView.class, @selector(nextResponder));
          class_replaceMethod(view.class, @selector(nextResponder), method_getImplementation(usual), method_getTypeEncoding(usual));
      }
      if ([env(@"NEXT") isEqualToString:@"refuse"])
          method_setImplementation(class_getInstanceMethod(winit, @selector(canBecomeFirstResponder)), imp_implementationWithBlock(^BOOL(id _) { return NO; }));
      BOOL (*usual)(id, SEL) = (BOOL (*)(id, SEL))class_getMethodImplementation(winit, @selector(becomeFirstResponder));
      class_replaceMethod(winit, @selector(becomeFirstResponder), imp_implementationWithBlock(^BOOL(id me) {
        tell([@"WINIT'S VIEW IS OFFERED THE KEYBOARD, by " stringByAppendingString:callers()]);
        return usual(me, @selector(becomeFirstResponder));
      }), "B@:");
      tell([NSString stringWithFormat:@"THE NEXT RESPONDER IS %@", view.nextResponder.class]);
    });
}

/// On the page for typing: which text view has the keyboard, and what iOS does to its text.
static void listen_while_typing(UIView *view) {
    static __weak UIView *last;
    static BOOL had;
    static NSMutableSet *known;
    if (!known) known = [NSMutableSet set];
    // A view that is gone can't be compared any more.
    if (view == last && had == (view != nil)) return;
    last = view;
    had = view != nil;
    change_the_chain(view);
    tell(view ? [NSString stringWithFormat:@"THE KEYBOARD IS AT %@ %p", view.class, view] : @"THE KEYBOARD IS AT NOTHING");
    if (![view conformsToProtocol:@protocol(UITextInput)]) return;
    if (![known containsObject:view.class]) listen_to_edits(view.class);
    [known addObject:view.class];
    id delegate = ((id<UITextInput>)view).inputDelegate;
    if (!delegate) return tell(@"NO delegate of the keyboard");
    if (![known containsObject:[delegate class]]) views_listen(delegate, ^(NSString *line) { tell(line); });
    [known addObject:[delegate class]];
}
/// With OWNER: who has our text view take the keyboard and give it back, and what is left of the view when nobody
/// has the keyboard any more.
@interface UIWindow (Typing)
+ (NSArray<UIWindow *> *)allWindowsIncludingInternalWindows:(BOOL)internal onlyVisibleWindows:(BOOL)visible;
@end
static NSString *all_about(UIView *view) {
    if (!view) return @"no view";
    return [NSString stringWithFormat:@"%@ %p has it %d, in %@, window %@, key %d, hidden %d, alpha %.1f, acts %d", view.class, view, view.isFirstResponder,
            view.superview.class, view.window.class, view.window.isKeyWindow, view.hidden, view.alpha, view.userInteractionEnabled];
}
static void listen_to_the_owner(UIView *view) {
    static __weak UIView *last;
    static BOOL had;
    if (view == last && had == (view != nil)) return;
    if (view) tell([@"THE KEYBOARD IS AT " stringByAppendingString:all_about(view)]);
    else if (had) {
        tell([@"THE KEYBOARD IS AT NOTHING, and the last one: " stringByAppendingString:all_about(last)]);
        if ([UIWindow respondsToSelector:@selector(allWindowsIncludingInternalWindows:onlyVisibleWindows:)])
            for (UIWindow *window in [UIWindow allWindowsIncludingInternalWindows:YES onlyVisibleWindows:NO])
                tell([NSString stringWithFormat:@"  a %@, key %d, hidden %d, state %ld: %@", window.class, window.isKeyWindow, window.hidden,
                      (long)window.windowScene.activationState, all_about(responder_in(window))]);
    }
    last = view;
    had = view != nil;
    if (![NSStringFromClass(view.class) hasPrefix:@"Slint"]) return;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
      for (NSString *name in @[ @"becomeFirstResponder", @"resignFirstResponder", @"removeFromSuperview" ]) {
          SEL selector = NSSelectorFromString(name);
          Method method = class_getInstanceMethod(view.class, selector);
          IMP usual = method_getImplementation(method);
          BOOL answers = ![name isEqualToString:@"removeFromSuperview"];
          id with = answers ? (id)^BOOL(UIView *me) {
            BOOL done = ((BOOL (*)(id, SEL))usual)(me, selector);
            tell([NSString stringWithFormat:@"%@ of %p: %d, by %@", name, me, done, callers_up_to(24)]);
            return done;
          } : (id)^(UIView *me) {
            tell([NSString stringWithFormat:@"%@ of %p, which has the keyboard %d, by %@", name, me, me.isFirstResponder, callers_up_to(24)]);
            ((void (*)(id, SEL))usual)(me, selector);
          };
          class_replaceMethod(view.class, selector, imp_implementationWithBlock(with), method_getTypeEncoding(method));
      }
    });
}
/// What the windows and the app say of themselves.
static void listen_to_the_windows(void) {
    for (NSNotificationName name in @[ UIWindowDidBecomeKeyNotification, UIWindowDidResignKeyNotification, UIWindowDidBecomeVisibleNotification, UIWindowDidBecomeHiddenNotification, UIApplicationDidBecomeActiveNotification, UIApplicationWillResignActiveNotification, UISceneDidActivateNotification, UISceneWillDeactivateNotification ])
        [NSNotificationCenter.defaultCenter addObserverForName:name object:nil queue:nil usingBlock:^(NSNotification *note) {
          tell([NSString stringWithFormat:@"%@ of a %@ %p", name, [note.object class], note.object]);
        }];
}
static void listen_to_the_menus(UIView *view) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
      listen_to(view.class);
      listen_to_places(view.class);
    });
}
void typing_focused(const char *name) {
    field_name = @(name);
    tell([field_name stringByAppendingString:@": has the cursor"]);
}

/// Where the cursor would be at each place of a text, for the tests to hit a letter. A slow simulator takes a while
/// to bring the cursor there.
static void write_places(int field);
static void write_places_of(int field, int tries) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.1 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      NSString *name = @[ @"empty", @"line", @"secret", @"area", @"long" ][field];
      UIView<UITextInput> *view = (UIView<UITextInput> *)responder();
      BOOL is_text = [view conformsToProtocol:@protocol(UITextInput)];
      // A few more turns after it has come, for the keyboard.
      if (tries > 3 && [field_name isEqualToString:name] && is_text) return write_places_of(field, 3);
      if (tries > 0) return write_places_of(field, tries - 1);
      if (is_text && [field_name isEqualToString:name]) {
          static dispatch_once_t once;
          dispatch_once(&once, ^{
            listen_to(view.class);
            listen_to_places(view.class);
            if (env(@"EDITS").length) {
                listen_to_edits(view.class);
                if ([NSStringFromClass(view.class) hasPrefix:@"Slint"]) listen_to_lines(view);
                if (view.inputDelegate) views_listen(view.inputDelegate, ^(NSString *line) { tell(line); });
                else tell(@"NO delegate of the keyboard");
            }
          });
          NSInteger length = MIN(place(view, view.endOfDocument), 240);
          for (NSInteger n = 0; n <= length; n++) {
              CGRect caret = [view convertRect:[view caretRectForPosition:[view positionFromPosition:view.beginningOfDocument offset:n]] toView:nil];
              say([@"places-" stringByAppendingString:name], [NSString stringWithFormat:@"%.2f %.2f", CGRectGetMidX(caret), CGRectGetMidY(caret)]);
          }
      } else say(@"log", [NSString stringWithFormat:@"NO text view for %@: %@ of %@", name, view, field_name]);
      write_places(field + 1);
    });
}
static void write_places(int field) {
    if (field > 4) {
        typing_focus(5);
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 1.5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ say(@"ready", @"yes"); });
        return;
    }
    typing_focus(field);
    write_places_of(field, 100);
}

static void tell_text(NSString *now) { tell([NSString stringWithFormat:@"%@: %@", field_name, now.length > 90 ? [now substringToIndex:90] : now]); }

static NSString *name_of(NSInteger granularity) { return @[ @"character", @"word", @"sentence", @"paragraph", @"line", @"document" ][granularity]; }

/// What a text field answers to everything that UIKit may ask about its text.
static NSDictionary<NSString *, NSString *> *answers(id<UITextInput> input) {
    NSMutableDictionary *said = [NSMutableDictionary dictionary];
    NSString *(^range)(UITextRange *) = ^(UITextRange *r) {
      return r ? [NSString stringWithFormat:@"%ld to %ld", (long)place(input, r.start), (long)place(input, r.end)] : @"nil";
    };
    NSString *(^at)(UITextPosition *) = ^(UITextPosition *p) { return p ? @(place(input, p)).stringValue : @"nil"; };
    NSInteger length = place(input, input.endOfDocument);
    said[@"length"] = @(length).stringValue;
    said[@"has text"] = @(input.hasText).stringValue;
    said[@"selection"] = range(input.selectedTextRange);
    said[@"marked"] = range(input.markedTextRange);
    CGPoint below = CGPointMake(40, CGRectGetMaxY([input caretRectForPosition:input.endOfDocument]) + 15);
    said[@"letter below the text"] = range([input characterRangeAtPoint:below]);
    id<UITextInputTokenizer> tokenizer = input.tokenizer;
    for (NSInteger n = 0; n <= length; n++) {
        UITextPosition *here = [input positionFromPosition:input.beginningOfDocument offset:n];
        NSString *at_n = [NSString stringWithFormat:@"%02ld ", (long)n];
        said[[at_n stringByAppendingString:@"itself"]] = at(here);
        if (!here) continue;
        for (NSInteger by = -2; by <= 2; by++)
            said[[at_n stringByAppendingFormat:@"offset %ld", (long)by]] = at([input positionFromPosition:here offset:by]);
        UITextPosition *next = n < length ? [input positionFromPosition:here offset:1] : nil;
        CGRect one = [input caretRectForPosition:here], other = next ? [input caretRectForPosition:next] : one;
        CGFloat from = CGRectGetMidX(one), width = CGRectGetMidX(other) - from;
        if (fabs(width) > 2 && fabs(CGRectGetMidY(other) - CGRectGetMidY(one)) < 2)
            for (NSNumber *part in @[ @0.25, @0.75 ]) {
                CGPoint point = CGPointMake(from + width * part.doubleValue, CGRectGetMidY(one));
                said[[at_n stringByAppendingFormat:@"letter at %@ of it", part]] = range([input characterRangeAtPoint:point]);
                said[[at_n stringByAppendingFormat:@"place at %@ of it", part]] = at([input closestPositionToPoint:point]);
            }
        said[[at_n stringByAppendingString:@"letter far to the right"]] = range([input characterRangeAtPoint:CGPointMake(((UIView *)input).bounds.size.width - 6, CGRectGetMidY(one))]);
        said[[at_n stringByAppendingString:@"letter far to the left"]] = range([input characterRangeAtPoint:CGPointMake(1, CGRectGetMidY(one))]);
        for (NSNumber *direction in @[ @(UITextLayoutDirectionRight), @(UITextLayoutDirectionLeft) ]) {
            NSString *way = direction.integerValue == UITextLayoutDirectionRight ? @"right" : @"left";
            for (NSInteger by = 1; by <= 2; by++)
                said[[at_n stringByAppendingFormat:@"%@ %ld", way, (long)by]] = at([input positionFromPosition:here inDirection:direction.integerValue offset:by]);
        }
        for (NSInteger unit = UITextGranularityCharacter; unit <= UITextGranularityDocument; unit++)
            for (NSInteger way = 0; way < 4; way++) {
                NSString *what = [at_n stringByAppendingFormat:@"%@ %@ ", name_of(unit), @[ @"forward", @"backward", @"right", @"left" ][way]];
                said[[what stringByAppendingString:@"is at"]] = @([tokenizer isPosition:here atBoundary:unit inDirection:way]).stringValue;
                said[[what stringByAppendingString:@"is within"]] = @([tokenizer isPosition:here withinTextUnit:unit inDirection:way]).stringValue;
                said[[what stringByAppendingString:@"to"]] = at([tokenizer positionFromPosition:here toBoundary:unit inDirection:way]);
                said[[what stringByAppendingString:@"range"]] = range([tokenizer rangeEnclosingPosition:here withGranularity:unit inDirection:way]);
            }
    }
    return said;
}

/// One edit as a keyboard makes it.
static void edit(UIView<UITextInput> *view, NSArray *step) {
    UITextPosition *(^at)(NSNumber *) = ^(NSNumber *n) { return [view positionFromPosition:view.beginningOfDocument offset:n.integerValue]; };
    NSString *what = step[0];
    if ([what isEqualToString:@"insert"]) [view insertText:step[1]];
    else if ([what isEqualToString:@"mark"]) [view setMarkedText:step[1] selectedRange:NSMakeRange([step[2] integerValue], [step[3] integerValue])];
    else if ([what isEqualToString:@"unmark"]) [view unmarkText];
    else if ([what isEqualToString:@"delete"]) [view deleteBackward];
    else if ([what isEqualToString:@"select"]) view.selectedTextRange = [view textRangeFromPosition:at(step[1]) toPosition:at(step[2])];
    else if ([what isEqualToString:@"replace"]) [view replaceRange:[view textRangeFromPosition:at(step[1]) toPosition:at(step[2])] withText:step[3]];
}

/// The same edits in one of our fields and in one of Apple's. Each row starts with the text that is there at first.
static void edit_both(NSArray<NSArray *> *rows) {
    if (rows.count == 0) return say(@"asked", @"done");
    NSString *text = rows.firstObject.firstObject;
    typing_set_text(text.UTF8String);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      UIView<UITextInput> *ours = (UIView<UITextInput> *)responder();
      if (![ours conformsToProtocol:@protocol(UITextInput)]) return say(@"edits", @"NO text view");
      UITextView *theirs = [[UITextView alloc] initWithFrame:CGRectMake(20, 270, ours.bounds.size.width - 40, 100)];
      theirs.font = [UIFont systemFontOfSize:17];
      theirs.text = text;
      [ours.window insertSubview:theirs atIndex:0];
      theirs.selectedRange = NSMakeRange(text.length, 0);
      say(@"edits", [NSString stringWithFormat:@"== \"%@\"", text]);
      for (NSArray *step in [rows.firstObject subarrayWithRange:NSMakeRange(1, rows.firstObject.count - 1)]) {
          edit(ours, step);
          edit(theirs, step);
          NSString *a = shown(ours), *b = shown(theirs), *what = [step componentsJoinedByString:@" "];
          if ([a isEqualToString:b]) say(@"edits", [NSString stringWithFormat:@"   %@: %@", what, a]);
          else say(@"edits", [NSString stringWithFormat:@"NO %@: ours %@, UIKit's %@", what, a, b]);
      }
      [theirs removeFromSuperview];
      edit_both([rows subarrayWithRange:NSMakeRange(1, rows.count - 1)]);
    });
}

static NSArray<NSArray *> *edits(void) {
    return @[
        @[ @"", @[ @"mark", @"か", @1, @0 ], @[ @"mark", @"かな", @2, @0 ], @[ @"mark", @"かなた", @3, @0 ], @[ @"mark", @"彼方", @0, @2 ], @[ @"mark", @"彼方", @2, @0 ], @[ @"insert", @"彼方" ], @[ @"mark", @"は", @1, @0 ], @[ @"unmark" ], @[ @"delete" ] ],
        @[ @"abc ", @[ @"mark", @"n", @1, @0 ], @[ @"mark", @"ni", @2, @0 ], @[ @"mark", @"ni h", @4, @0 ], @[ @"mark", @"ni hao", @6, @0 ], @[ @"insert", @"你好" ], @[ @"mark", @"w", @1, @0 ], @[ @"mark", @"", @0, @0 ], @[ @"insert", @"x" ] ],
        @[ @"", @[ @"insert", @"ㅎ" ], @[ @"delete" ], @[ @"insert", @"하" ], @[ @"delete" ], @[ @"insert", @"한" ], @[ @"replace", @0, @1, @"핚" ], @[ @"mark", @"그", @1, @0 ], @[ @"mark", @"글", @1, @0 ], @[ @"insert", @" " ] ],
        @[ @"one two three", @[ @"select", @4, @7 ], @[ @"mark", @"か", @1, @0 ], @[ @"insert", @"木" ], @[ @"select", @0, @3 ], @[ @"insert", @"X" ], @[ @"select", @1, @2 ], @[ @"delete" ], @[ @"delete" ] ],
        @[ @"one two three", @[ @"replace", @0, @3, @"eins" ], @[ @"replace", @5, @8, @"" ], @[ @"select", @2, @2 ], @[ @"replace", @0, @1, @"E" ], @[ @"replace", @4, @6, @"😀" ], @[ @"delete" ] ],
        @[ @"one two", @[ @"mark", @"かな", @2, @0 ], @[ @"select", @1, @1 ], @[ @"insert", @"x" ] ],
        @[ @"one two", @[ @"mark", @"かな", @2, @0 ], @[ @"select", @8, @8 ], @[ @"mark", @"かたな", @1, @1 ], @[ @"unmark" ] ],
        @[ @"one two", @[ @"mark", @"かな", @2, @0 ], @[ @"replace", @0, @3, @"eins" ], @[ @"unmark" ] ],
        @[ @"", @[ @"mark", @"ni hao", @6, @0 ], @[ @"delete" ], @[ @"delete" ], @[ @"insert", @"a" ] ],
        @[ @"", @[ @"mark", @"か", @1, @0 ], @[ @"insert", @"\n" ], @[ @"insert", @"あ" ] ],
        @[ @"", @[ @"insert", @"👨‍👩‍👧" ], @[ @"insert", @"e\u0301" ], @[ @"insert", @"🇩🇪" ], @[ @"delete" ], @[ @"delete" ], @[ @"delete" ] ],
        @[ @"", @[ @"insert", @"a\nb\tc" ], @[ @"delete" ], @[ @"delete" ], @[ @"delete" ], @[ @"delete" ] ],
        @[ @"abc ", @[ @"insert", @"שלום" ], @[ @"mark", @"ע", @1, @0 ], @[ @"unmark" ], @[ @"delete" ], @[ @"delete" ] ],
        @[ @"สวัส", @[ @"delete" ], @[ @"delete" ], @[ @"insert", @"\u0E31" ], @[ @"insert", @"น" ], @[ @"insert", @"\u0E35" ], @[ @"insert", @"\u0E49" ], @[ @"delete" ], @[ @"delete" ], @[ @"delete" ] ],
        @[ @"one two", @[ @"select", @4, @7 ], @[ @"insert", @"" ], @[ @"mark", @"", @0, @0 ] ],
    ];
}

// How UIKit goes from line to line in a text of the app's own, as it does to underline a word that it has corrected.
// It asks the text's tokenizer, and an answer that doesn't bring it on lets it ask forever.
@interface UIResponder (Walk)
- (id)_underlineRectsByDocumentLineForSelectionRange:(UITextRange *)range;
@end
static NSString *const rules[] = { @"as it is", @"nothing at the text's ends", @"nothing beyond a hard break", @"a line with its break" };
static int walk_rule = 0;
static BOOL walks, walk_is_endless;
static NSInteger walk_depth, walk_asked;
static NSMutableArray<NSString *> *walk_steps;
static UIView<UITextInput> *walked;
/// Notes a question, and ends a walk that doesn't end by itself. Never while Rust is on the way to UIKit and back.
static void note_step(NSString * (^what)(void)) {
    if (!walks || walk_depth) return;
    walk_asked++;
    walk_depth++;
    if (walk_steps.count < 30) [walk_steps addObject:what()];
    walk_depth--;
    if (walk_asked > 90) {
        walk_is_endless = YES;
        @throw [NSException exceptionWithName:@"Endless" reason:@"UIKit asks forever" userInfo:nil];
    }
}
static NSString *numbers(UITextRange *r) { return r ? [NSString stringWithFormat:@"%ld..%ld", (long)place(walked, r.start), (long)place(walked, r.end)] : @"nil"; }
static NSString *number(UITextPosition *p) { return p ? @(place(walked, p)).stringValue : @"nil"; }
/// The line with a place in it by one of the rules, from what our tokenizer says.
static UITextRange *line_by_rule(UITextRange *said, UITextPosition *position, UITextDirection direction) {
    if (walk_rule == 0 || !said) return said;
    NSInteger at = place(walked, position), end = place(walked, walked.endOfDocument), from = place(walked, said.start), to = place(walked, said.end);
    NSString *text = [walked textInRange:[walked textRangeFromPosition:walked.beginningOfDocument toPosition:walked.endOfDocument]];
    BOOL forward = direction == UITextStorageDirectionForward || direction == UITextLayoutDirectionRight;
    BOOL breaks_after = at == end || [text characterAtIndex:at] == '\n', breaks_before = at == 0 || [text characterAtIndex:at - 1] == '\n';
    if (walk_rule == 1) return (forward ? at == end : at == 0) ? nil : said;
    if (walk_rule == 2) return (forward ? breaks_after : breaks_before) ? nil : said;
    // A line has the break behind it, the place before that is in the line and the one after it in the next.
    if (forward && at == end) return nil;
    if (!forward && at == 0) return nil;
    if (!forward && breaks_before) {
        NSRange before = [text rangeOfString:@"\n" options:NSBackwardsSearch range:NSMakeRange(0, at - 1)];
        from = before.location == NSNotFound ? 0 : NSMaxRange(before);
        return [walked textRangeFromPosition:[walked positionFromPosition:walked.beginningOfDocument offset:from] toPosition:position];
    }
    if (to < end && [text characterAtIndex:to] == '\n') to++;
    return [walked textRangeFromPosition:said.start toPosition:[walked positionFromPosition:walked.beginningOfDocument offset:to]];
}
static void listen_to_lines(UIView<UITextInput> *view) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
      Class tokens = [(NSObject *)view.tokenizer class], class = view.class;
      Method (^own)(Class, SEL) = ^(Class of, SEL selector) {
        Method method = class_getInstanceMethod(of, selector);
        class_addMethod(of, selector, method_getImplementation(method), method_getTypeEncoding(method));
        return class_getInstanceMethod(of, selector);
      };
      SEL encloses = @selector(rangeEnclosingPosition:withGranularity:inDirection:);
      Method method = own(tokens, encloses);
      id (*enclosing)(id, SEL, id, NSInteger, NSInteger) = (id (*)(id, SEL, id, NSInteger, NSInteger))method_getImplementation(method);
      method_setImplementation(method, imp_implementationWithBlock(^id(id self, UITextPosition *p, NSInteger unit, NSInteger way) {
        walk_depth++;
        UITextRange *said = enclosing(self, encloses, p, unit, way);
        if (walks && unit == UITextGranularityLine) said = line_by_rule(said, p, way);
        walk_depth--;
        note_step(^{ return [NSString stringWithFormat:@"%@ around %@ %ld: %@", name_of(unit), number(p), (long)way, numbers(said)]; });
        return said;
      }));
      SEL goes = @selector(positionFromPosition:toBoundary:inDirection:);
      method = own(tokens, goes);
      id (*to)(id, SEL, id, NSInteger, NSInteger) = (id (*)(id, SEL, id, NSInteger, NSInteger))method_getImplementation(method);
      method_setImplementation(method, imp_implementationWithBlock(^id(id self, UITextPosition *p, NSInteger unit, NSInteger way) {
        walk_depth++;
        UITextPosition *said = to(self, goes, p, unit, way);
        walk_depth--;
        note_step(^{ return [NSString stringWithFormat:@"%@'s end from %@ %ld: %@", name_of(unit), number(p), (long)way, number(said)]; });
        return said;
      }));
      for (NSString *name in @[ @"isPosition:atBoundary:inDirection:", @"isPosition:withinTextUnit:inDirection:" ]) {
          SEL selector = NSSelectorFromString(name);
          Method asks = own(tokens, selector);
          BOOL (*old)(id, SEL, id, NSInteger, NSInteger) = (BOOL (*)(id, SEL, id, NSInteger, NSInteger))method_getImplementation(asks);
          method_setImplementation(asks, imp_implementationWithBlock(^BOOL(id self, UITextPosition *p, NSInteger unit, NSInteger way) {
            walk_depth++;
            BOOL said = old(self, selector, p, unit, way);
            walk_depth--;
            note_step(^{ return [NSString stringWithFormat:@"%@ %@ %@ %ld: %d", number(p), [name containsString:@"within"] ? @"within" : @"at the end of", name_of(unit), (long)way, said]; });
            return said;
          }));
      }
      for (NSString *name in @[ @"comparePosition:toPosition:", @"offsetFromPosition:toPosition:" ]) {
          SEL selector = NSSelectorFromString(name);
          Method asks = own(class, selector);
          NSInteger (*old)(id, SEL, id, id) = (NSInteger (*)(id, SEL, id, id))method_getImplementation(asks);
          method_setImplementation(asks, imp_implementationWithBlock(^NSInteger(id self, UITextPosition *a, UITextPosition *b) {
            NSInteger said = old(self, selector, a, b);
            note_step(^{ return [NSString stringWithFormat:@"%@ to %@ %@: %ld", number(a), number(b), [name hasPrefix:@"c"] ? @"compared" : @"offset", (long)said]; });
            return said;
          }));
      }
      SEL moves = @selector(positionFromPosition:offset:);
      method = own(class, moves);
      id (*moved_by)(id, SEL, id, NSInteger) = (id (*)(id, SEL, id, NSInteger))method_getImplementation(method);
      method_setImplementation(method, imp_implementationWithBlock(^id(id self, UITextPosition *p, NSInteger by) {
        UITextPosition *said = moved_by(self, moves, p, by);
        note_step(^{ return [NSString stringWithFormat:@"%@ by %ld: %@", number(p), (long)by, number(said)]; });
        return said;
      }));
      SEL makes = @selector(textRangeFromPosition:toPosition:);
      method = own(class, makes);
      id (*range)(id, SEL, id, id) = (id (*)(id, SEL, id, id))method_getImplementation(method);
      method_setImplementation(method, imp_implementationWithBlock(^id(id self, UITextPosition *a, UITextPosition *b) {
        UITextRange *said = range(self, makes, a, b);
        note_step(^{ return [NSString stringWithFormat:@"range %@", numbers(said)]; });
        return said;
      }));
      SEL first = @selector(firstRectForRange:);
      method = own(class, first);
      CGRect (*rect)(id, SEL, id) = (CGRect (*)(id, SEL, id))method_getImplementation(method);
      method_setImplementation(method, imp_implementationWithBlock(^CGRect(id self, UITextRange *r) {
        CGRect said = rect(self, first, r);
        note_step(^{ return [NSString stringWithFormat:@"first rect of %@: %@", numbers(r), NSStringFromCGRect(said)]; });
        return said;
      }));
      SEL selector = @selector(_underlineRectsByDocumentLineForSelectionRange:);
      Method lines = class_getInstanceMethod(UIResponder.class, selector);
      if (!lines) return say(@"walk", @"NO underlines by lines here");
      say(@"walk", [NSString stringWithFormat:@"%s, UITextView has %@, UITextField has %@, ours has %@", method_getTypeEncoding(lines),
                       class_getInstanceMethod(UITextView.class, selector) == lines ? @"the same" : @"its own",
                       class_getInstanceMethod(UITextField.class, selector) == lines ? @"the same" : @"its own",
                       class_getInstanceMethod(class, selector) == lines ? @"the same" : @"its own"]);
      id (*underlines)(id, SEL, id) = (id (*)(id, SEL, id))method_getImplementation(lines);
      method_setImplementation(lines, imp_implementationWithBlock(^id(id self, UITextRange *r) {
        if (walks || [self class] != class) return underlines(self, selector, r);
        walked = self;
        walk_steps = [NSMutableArray arrayWithObject:[@"UIKit underlines " stringByAppendingString:numbers(r)]];
        walk_asked = walk_depth = 0;
        walk_is_endless = NO;
        walks = YES;
        id rects = @[];
        @try {
            rects = underlines(self, selector, r);
        } @catch (NSException *_) {
        }
        walks = NO;
        if (env(@"EDITS").length) tell([NSString stringWithFormat:@"%@%@ -> %@", walk_is_endless ? @"ENDLESS: " : @"", [walk_steps componentsJoinedByString:@"; "], [[rects description] stringByReplacingOccurrencesOfString:@"\n" withString:@""]]);
        return rects;
      }));
    });
}
/// Every range of a text, by each of the rules.
static void walk_all(NSArray<NSString *> *texts) {
    if (texts.count == 0) return say(@"asked", @"done");
    typing_set_text(texts.firstObject.UTF8String);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      UIView<UITextInput> *ours = (UIView<UITextInput> *)responder();
      if (![ours conformsToProtocol:@protocol(UITextInput)]) return say(@"walk", @"NO text view");
      listen_to_lines(ours);
      if (![ours respondsToSelector:@selector(_underlineRectsByDocumentLineForSelectionRange:)]) return say(@"asked", @"done");
      UITextView *theirs = [[UITextView alloc] initWithFrame:CGRectMake(20, 270, ours.bounds.size.width - 40, 100)];
      theirs.font = [UIFont systemFontOfSize:17];
      theirs.textContainerInset = UIEdgeInsetsZero;
      theirs.textContainer.lineFragmentPadding = 0;
      theirs.text = texts.firstObject;
      [ours.window insertSubview:theirs atIndex:0];
      [theirs layoutIfNeeded];
      NSInteger length = place(ours, ours.endOfDocument), step = MAX(1, length / 24);
      UITextRange *(^between)(id<UITextInput>, NSInteger, NSInteger) = ^(id<UITextInput> view, NSInteger a, NSInteger b) {
        return [view textRangeFromPosition:[view positionFromPosition:view.beginningOfDocument offset:a] toPosition:[view positionFromPosition:view.beginningOfDocument offset:b]];
      };
      NSString *(^flat)(id) = ^(id some) { return [[some description] stringByReplacingOccurrencesOfString:@"\n" withString:@""]; };
      say(@"walk", [NSString stringWithFormat:@"== \"%@\"", texts.firstObject]);
      for (walk_rule = 0; walk_rule < 4; walk_rule++) {
          NSMutableArray *endless = [NSMutableArray array];
          NSInteger all = 0, most = 0;
          for (NSInteger a = 0; a <= length; a += step)
              for (NSInteger b = a; b <= length; b += step) {
                  id rects = [ours _underlineRectsByDocumentLineForSelectionRange:between(ours, a, b)];
                  all++;
                  if (walk_is_endless) [endless addObject:[NSString stringWithFormat:@"%ld..%ld", (long)a, (long)b]];
                  else most = MAX(most, walk_asked);
                  // A few of them with everything that UIKit asks, at both ends of the text and over a break.
                  if ((a == 0 || b == length || a == 4 * step) && (b - a == 3 * step || b == length)) {
                      say(@"walk", [NSString stringWithFormat:@"   %@: %@%@ -> %@", rules[walk_rule], walk_is_endless ? @"ENDLESS " : @"", [walk_steps componentsJoinedByString:@"; "], flat(rects)]);
                      if (walk_rule == 0) say(@"walk", [NSString stringWithFormat:@"   UITextView underlines %ld..%ld -> %@", (long)a, (long)b, flat([theirs _underlineRectsByDocumentLineForSelectionRange:between(theirs, a, b)])]);
                  }
              }
          say(@"walk", [NSString stringWithFormat:@"%@: %lu of %ld ranges are endless, the others take up to %ld questions: %@", rules[walk_rule], (unsigned long)endless.count, (long)all, (long)most, [endless componentsJoinedByString:@" "]]);
      }
      walk_rule = 0;
      [theirs removeFromSuperview];
      walk_all([texts subarrayWithRange:NSMakeRange(1, texts.count - 1)]);
    });
}

static void ask_next(NSArray<NSString *> *texts) {
    if (texts.count == 0) return edit_both(edits());
    typing_set_text(texts.firstObject.UTF8String);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      UIView *view = responder();
      say(@"asked", [NSString stringWithFormat:@"== \"%@\" in a %@", texts.firstObject, view.class]);
      if ([view conformsToProtocol:@protocol(UITextInput)]) {
          UIView<UITextInput> *ours = (UIView<UITextInput> *)view;
          UITextView *theirs = [[UITextView alloc] initWithFrame:CGRectMake(20, 270, view.bounds.size.width - 40, 100)];
          theirs.font = [UIFont systemFontOfSize:17];
          theirs.text = texts.firstObject;
          [view.window insertSubview:theirs atIndex:0];
          [theirs layoutIfNeeded];
          NSDictionary *a = answers(ours), *b = answers(theirs);
          NSUInteger same = 0;
          for (NSString *question in [b.allKeys sortedArrayUsingSelector:@selector(compare:)]) {
              if ([a[question] isEqual:b[question]]) same++;
              else say(@"asked", [NSString stringWithFormat:@"%@: ours %@, UIKit's %@", question, a[question], b[question]]);
          }
          say(@"asked", [NSString stringWithFormat:@"%lu answers are the same", (unsigned long)same]);
          for (NSInteger n = 0; n <= place(ours, ours.endOfDocument); n++) {
              UITextPosition *here = [ours positionFromPosition:ours.beginningOfDocument offset:n];
              CGRect caret = [ours caretRectForPosition:here], other = [theirs caretRectForPosition:[theirs positionFromPosition:theirs.beginningOfDocument offset:n]];
              NSInteger back = place(ours, [ours closestPositionToPoint:CGPointMake(CGRectGetMidX(caret), CGRectGetMidY(caret))]);
              NSInteger up = place(ours, [ours positionFromPosition:here inDirection:UITextLayoutDirectionUp offset:1]);
              NSInteger down = place(ours, [ours positionFromPosition:here inDirection:UITextLayoutDirectionDown offset:1]);
              say(@"asked", [NSString stringWithFormat:@"%02ld caret %@, found again %ld, up %ld, down %ld, UIKit's %@", (long)n, NSStringFromCGRect(caret), (long)back, (long)up, (long)down, NSStringFromCGRect(CGRectOffset(other, 20, 270))]);
          }
          [theirs removeFromSuperview];
      }
      ask_next([texts subarrayWithRange:NSMakeRange(1, texts.count - 1)]);
    });
}

/// Has the keyboard finish what is being composed, by one of several public ways, while the text keeps the cursor.
@interface TypingFinish : UIButton
@end
@implementation TypingFinish
- (void)finish {
    UIView<UITextInput> *first = (UIView<UITextInput> *)responder();
    NSString *way = env(@"FINISH");
    if (![first conformsToProtocol:@protocol(UITextInput)]) return tell(@"NO text view to finish");
    tell([NSString stringWithFormat:@"FINISH by %@ at %@: %@", way, first.class, shown(first)]);
    // Our app does it itself.
    if ([@[ @"word", @"hide", @"leave", @"close" ] containsObject:way]) {
        typing_finish(way.UTF8String);
        UIView<UITextInput> *next = (UIView<UITextInput> *)responder();
        BOOL is_text = [next conformsToProtocol:@protocol(UITextInput)];
        return tell([NSString stringWithFormat:@"FINISHED, %@: %@", next == first ? @"the same view" : NSStringFromClass(next.class), is_text ? shown(next) : @"-"]);
    }
    if ([way isEqualToString:@"reload"]) [first reloadInputViews];
    if ([way isEqualToString:@"again"]) {
        [first resignFirstResponder];
        tell([@"in between: " stringByAppendingString:shown(first)]);
        [first becomeFirstResponder];
    }
    if ([way isEqualToString:@"other"]) {
        UITextField *other = [UITextField new];
        [first.window addSubview:other];
        BOOL has = [other becomeFirstResponder];
        tell([NSString stringWithFormat:@"in between, %d: %@", has, shown(first)]);
        [first becomeFirstResponder];
        [other removeFromSuperview];
    }
    tell([NSString stringWithFormat:@"FINISHED, %d: %@", first.isFirstResponder, shown(first)]);
}
@end
static void add_finish(void) {
    UIWindow *window = responder().window;
    if (!window) return dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ add_finish(); });
    TypingFinish *button = [TypingFinish buttonWithType:UIButtonTypeSystem];
    button.frame = CGRectMake(300, 400, 80, 40);
    [button setTitle:@"finish" forState:UIControlStateNormal];
    [button addTarget:button action:@selector(finish) forControlEvents:UIControlEventTouchUpInside];
    [window addSubview:button];
}
/// Who has the keyboard while something of iOS's lies over the app, and once that has gone.
static void tell_who(NSString *when, double after) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, after * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ tell([NSString stringWithFormat:@"%@, the keyboard is at %@", when, all_about(responder())]); });
}
/// A question, as src/look/apple/alerts/uikit.rs asks it, which is in a window of its own.
static void open_own_question(UIWindow *behind) {
    UIWindow *window = [[UIWindow alloc] initWithWindowScene:behind.windowScene];
    window.rootViewController = [UIViewController new];
    window.windowLevel = UIWindowLevelAlert;
    UIAlertController *question = [UIAlertController alertControllerWithTitle:@"A question" message:nil preferredStyle:UIAlertControllerStyleAlert];
    for (NSString *title in @[ @"Stay", @"Cancel" ])
        [question addAction:[UIAlertAction actionWithTitle:title style:[title isEqualToString:@"Cancel"] ? UIAlertActionStyleCancel : UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
          window.hidden = YES;
          window.windowScene = nil;
          tell([@"answered: " stringByAppendingString:title]);
          tell_who(@"a second after the answer", 1);
        }]];
    [window makeKeyAndVisible];
    [window.rootViewController presentViewController:question animated:YES completion:nil];
    tell_who(@"a second after the question came", 1);
}
/// A file picker, as platform/ios/Documents.m shows it. It goes by itself, as nobody can choose a file here.
static void open_own_picker(UIWindow *window) {
    UIDocumentPickerViewController *picker = [[UIDocumentPickerViewController alloc] initWithDocumentTypes:@[ @"public.data", @"public.content" ] inMode:UIDocumentPickerModeImport];
    [window.rootViewController presentViewController:picker animated:YES completion:nil];
    tell_who(@"two seconds after the picker came", 2);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      tell(@"the picker goes");
      [picker dismissViewControllerAnimated:YES completion:nil];
      tell_who(@"two seconds after the picker went", 2);
    });
}
static void add_own_button(UIWindow *window, NSString *title, CGFloat x, void (^pressed)(void)) {
    UIButton *button = [UIButton buttonWithType:UIButtonTypeSystem];
    button.frame = CGRectMake(x, 400, 110, 40);
    [button setTitle:title forState:UIControlStateNormal];
    [button addAction:[UIAction actionWithHandler:^(UIAction *_) { pressed(); }] forControlEvents:UIControlEventTouchUpInside];
    [window addSubview:button];
}
/// With OWNMENU: a button that opens a menu, as the app's selects do in the look of Apple's systems.
static void open_own_menu(UIWindow *window, CGRect frame);
static void add_own_menu(void) {
    UIWindow *window = responder().window;
    if (!window) return dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ add_own_menu(); });
    // As src/look/apple/menus/uikit.rs does it. The app draws what is pressed, and then presses a clear button of
    // UIKit's in its place.
    UIButton *drawn = [UIButton buttonWithType:UIButtonTypeSystem];
    drawn.frame = CGRectMake(300, 400, 80, 40);
    [drawn setTitle:@"own menu" forState:UIControlStateNormal];
    [window addSubview:drawn];
    [drawn addAction:[UIAction actionWithHandler:^(UIAction *_) { dispatch_async(dispatch_get_main_queue(), ^{ open_own_menu(window, drawn.frame); }); }] forControlEvents:UIControlEventTouchUpInside];
    add_own_button(window, @"own question", 20, ^{ open_own_question(window); });
    add_own_button(window, @"own picker", 140, ^{ open_own_picker(window); });
}
static void open_own_menu(UIWindow *window, CGRect frame) {
    static UIButton *button;
    [button removeFromSuperview];
    button = [[UIButton alloc] initWithFrame:frame];
    button.userInteractionEnabled = YES;
    NSMutableArray<UIMenuElement *> *entries = [NSMutableArray array];
    for (NSString *title in @[ @"First", @"Second" ])
        [entries addObject:[UIAction actionWithTitle:title image:nil identifier:nil handler:^(UIAction *action) { tell([@"chosen: " stringByAppendingString:title]); }]];
    button.menu = [UIMenu menuWithChildren:entries];
    button.showsMenuAsPrimaryAction = YES;
    [window addSubview:button];
    if (@available(iOS 17.4, *)) [button performPrimaryAction];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.5 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{ tell([@"half a second after the menu was asked for, the keyboard is at " stringByAppendingString:all_about(responder())]); });
}

// Each layout of winit's own view tells the app that its window has another size.
// The class is only made with the first window, so this looks for it until then.
static void count_layouts(void) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 0.05 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      Class view = NSClassFromString(@"WinitUIView");
      if (!view) return count_layouts();
      Method method = class_getInstanceMethod(view, @selector(layoutSubviews));
      tell(@"winit's view is there");
      void (*old)(id, SEL) = (void (*)(id, SEL))method_getImplementation(method);
      method_setImplementation(method, imp_implementationWithBlock(^(UIView *self) {
        tell([NSString stringWithFormat:@"winit's view is laid out, %.0f x %.0f", self.bounds.size.width, self.bounds.size.height]);
        old(self, @selector(layoutSubviews));
      }));
    });
}
void typing_prepare(void) {
    last_finger = CFAbsoluteTimeGetCurrent();
    learn_nothing();
    after_the_keyboard();
    if (env(@"KEYBOARD").length) use_keyboard(env(@"KEYBOARD"));
    watch();
    BOOL menu = [env(@"PAGE") isEqualToString:@"menu"] || is_form();
    if (menu) {
        if ([env(@"PASTE") isEqualToString:@"0"]) UIPasteboard.generalPasteboard.items = @[];
        else if (env(@"RICH").length) UIPasteboard.generalPasteboard.items = @[ @{@"public.html" : [@"<b>bold</b> <a href=\"https://example.com\">link</a>" dataUsingEncoding:NSUTF8StringEncoding], @"public.utf8-plain-text" : @"bold link"} ];
        else UIPasteboard.generalPasteboard.string = @"copied";
        // Before the fingers' own lines, so that these stand first.
        views_beat([env(@"OUT") stringByAppendingPathComponent:@"beat"]);
        if (env(@"ASKS").length) views_scenes(^(NSString *line) { tell(line); });
        if (env(@"CHOICE").length) views_watch(^(NSString *line) { tell(line); });
        if (env(@"MOVES").length) views_follow(^(NSString *line) { tell(line); });
        if (env(@"GLASS").length) views_glass(env(@"GLASS"), ^(NSString *line) { tell(line); });
    }
    if (menu || env(@"EDITS").length)
        method_exchangeImplementations(class_getInstanceMethod(UIApplication.class, @selector(sendEvent:)), class_getInstanceMethod(UIApplication.class, @selector(typing_sendEvent:)));
    if ((!menu && env(@"EDITS").length) || env(@"OWNER").length) views_keyboard(^(NSString *line) { tell(line); });
    if (env(@"OWNER").length) listen_to_the_windows();
    if (is_form()) views_frames(^(NSString *line) { tell(line); });
    if (is_form()) count_layouts();
    if (env(@"FINISH").length) add_finish();
    if (env(@"OWNMENU").length) add_own_menu();
    if (!menu && env(@"MOVES").length) views_follow(^(NSString *line) { tell(line); });
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC), dispatch_get_main_queue(), ^{
      if (menu) return env(@"UNTOUCHED").length || is_form() ? say(@"ready", @"yes") : write_places(0);
      for (UITextInputMode *mode in UITextInputMode.activeInputModes)
          say(@"modes", [NSString stringWithFormat:@"%@ %@", mode.primaryLanguage, [mode valueForKey:@"identifier"]]);
      if (env(@"WALK").length)
          return walk_all(@[ @"one two\nsix\n\nend", @"one\n", @"", @"seven", @"The first line of this text is so long that it goes on in the next one, and in one more than that." ]);
      if (env(@"ASK").length)
          ask_next(@[ @"one two. Three four\nfive", @"", @"a", @"😀 e\u0301 👨‍👩‍👧 z", @"שלום עולם", @"abc אבג def", @"今日は良い天気です。", @"one\n\n two\n", @"สวัสดีครับ" ]);
    });
}

@interface TypingFields : UIViewController
@end
@implementation TypingFields {
    NSMutableArray<UIView *> *_fields;
}
- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.whiteColor;
    _fields = [NSMutableArray array];
    for (int n = 0; n < 5; n++) {
        UITextField *field = [UITextField new];
        field.font = [UIFont systemFontOfSize:17];
        field.inlinePredictionType = UITextInlinePredictionTypeNo;
        if (n == 1) field.secureTextEntry = env(@"SECRET").length > 0;
        if (n == 2) field.keyboardType = UIKeyboardTypeASCIICapableNumberPad;
        if (n == 4) field.keyboardType = UIKeyboardTypeNumbersAndPunctuation;
        if (n >= 1) {
            field.autocapitalizationType = UITextAutocapitalizationTypeNone;
            field.autocorrectionType = UITextAutocorrectionTypeNo;
            field.spellCheckingType = UITextSpellCheckingTypeNo;
            field.smartQuotesType = UITextSmartQuotesTypeNo;
            field.smartDashesType = UITextSmartDashesTypeNo;
            field.smartInsertDeleteType = UITextSmartInsertDeleteTypeNo;
        }
        [_fields addObject:field];
    }
    UITextView *area = [UITextView new];
    area.font = [UIFont systemFontOfSize:17];
    area.textContainerInset = UIEdgeInsetsZero;
    area.inlinePredictionType = UITextInlinePredictionTypeNo;
    [_fields addObject:area];
    for (UIView *field in _fields) {
        field.backgroundColor = [UIColor colorWithRed:0.91 green:0.93 blue:0.97 alpha:1];
        [self.view addSubview:field];
    }
}
- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    for (NSUInteger n = 0; n < _fields.count; n++)
        _fields[n].frame = CGRectMake(20, 70 + 40 * n, self.view.bounds.size.width - 40, n == 5 ? 100 : 34);
}
@end

/// The manifest names it for both kinds. Slint only needs the class to be there.
@interface TypingSceneDelegate : UIResponder <UIWindowSceneDelegate>
@end
@implementation TypingSceneDelegate {
    UIWindow *_native;
}
- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
    if (!is_native()) return;
    _native = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
    _native.rootViewController = [TypingFields new];
    [_native makeKeyAndVisible];
}
@end

@interface TypingDelegate : UIResponder <UIApplicationDelegate>
@end
@implementation TypingDelegate
@end

void typing_native(void) {
    @autoreleasepool {
        UIApplicationMain(0, NULL, nil, NSStringFromClass(TypingDelegate.class));
    }
}

int main(void) {
    typing_main();
    return 0;
}
