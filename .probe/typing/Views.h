#import <UIKit/UIKit.h>
/// Logs iOS's own views for a corrected word as they come and go, and all that a finger lands on.
void views_watch(void (^say)(NSString *line));
/// Logs where the cursor, the handles and the magnifying glass stand, each time one of them has moved.
void views_follow(void (^say)(NSString *line));
/// Logs when the keyboard is told of a change, and when it is done with that: what it does to the text in between
/// happens before the change.
void views_listen(id delegate, void (^say)(NSString *line));
/// Writes the app's number to a file four times a second, so that a script sees when the main thread stands still.
void views_beat(NSString *path);
/// Logs what is asked of the magnifying glass, and what is in it for a second after it has come and as it goes. ORDER
/// makes the calls in another way: "alone" leaves out a move in the same turn as its beginning, "next" makes that a
/// turn later, "flush" has what the beginning changed committed before it, "twice" repeats it after 0.3 s, "nowhere"
/// begins without a view, and "placed" puts our cursor's view at the cursor first, also as "placed-alone". "own-mask",
/// "own-clear", "own-alpha" and "own-hidden" keep UIKit's own view for that, which draws nothing in this way.
void views_glass(NSString *order, void (^say)(NSString *line));
/// The numbers in each gesture recognizer that a finger goes to, such as how far apart two taps may be. Each kind once.
void typing_tell_recognizers(UITouch *touch, void (^say)(NSString *));
/// Logs where iOS shows its keyboard, at each frame.
void views_frames(void (^say)(NSString *line));
/// Logs what iOS has of this app's scenes and windows each time that a test writes the file scenes.txt. A word in it names a
/// cure to try first: "hide" hides the app's window and shows it again, "scene" takes it out of its scene and puts it back.
void views_scenes(void (^say)(NSString *line));
/// Logs what iOS tells of its keyboard.
void views_keyboard(void (^say)(NSString *line));
