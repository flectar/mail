#import <UIKit/UIKit.h>
/// Logs iOS's own views for a corrected word as they come and go, and all that a finger lands on.
void views_watch(void (^say)(NSString *line));
/// Logs where the cursor, the handles and the magnifying glass stand, each time one of them has moved.
void views_follow(void (^say)(NSString *line));
/// Logs when the keyboard is told of a change, and when it is done with that: what it does to the text in between
/// happens before the change.
void views_listen(id delegate, void (^say)(NSString *line));
