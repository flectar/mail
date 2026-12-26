// hand click X Y | hand scroll X Y NOTCHES
#include <ApplicationServices/ApplicationServices.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
static void mouse(CGEventType type, CGPoint at) {
    CGEventRef e = CGEventCreateMouseEvent(NULL, type, at, kCGMouseButtonLeft);
    CGEventPost(kCGHIDEventTap, e); CFRelease(e); usleep(60000);
}
int main(int n, char **w) {
    CGPoint at = CGPointMake(atof(w[2]), atof(w[3]));
    mouse(kCGEventMouseMoved, at);
    if (!strcmp(w[1], "click")) { mouse(kCGEventLeftMouseDown, at); mouse(kCGEventLeftMouseUp, at); return 0; }
    for (int i = 0; i < atoi(w[4]); i++) {
        CGEventRef e = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 1, -60);
        CGEventPost(kCGHIDEventTap, e); CFRelease(e); usleep(100000);
    }
    return 0;
}
