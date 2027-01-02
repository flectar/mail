#import "Fingers.h"
#import <UIKit/UIKit.h>
@interface NSObject (Records)
- (id)initForTouchAtPoint:(CGPoint)point offset:(double)offset;
- (void)moveToPoint:(CGPoint)point atOffset:(double)offset;
- (void)liftUpAtOffset:(double)offset;
- (id)initWithName:(id)name interfaceOrientation:(long long)orientation;
- (void)addPointerEventPath:(id)path;
- (_Bool)synthesizeWithError:(NSError **)error;
@end
BOOL fingers(NSArray<NSArray *> *steps, NSError **error) {
    id record = [[NSClassFromString(@"XCSynthesizedEventRecord") alloc] initWithName:@"fingers" interfaceOrientation:1];
    id path = nil;
    for (NSArray *step in steps) {
        NSString *kind = step[0];
        double at = [step[1] doubleValue];
        if ([kind isEqual:@"up"]) { [path liftUpAtOffset:at]; continue; }
        CGPoint point = CGPointMake([step[2] doubleValue], [step[3] doubleValue]);
        if ([kind isEqual:@"move"]) { [path moveToPoint:point atOffset:at]; continue; }
        if (path) [record addPointerEventPath:path];
        path = [[NSClassFromString(@"XCPointerEventPath") alloc] initForTouchAtPoint:point offset:at];
    }
    [record addPointerEventPath:path];
    return record != nil && [record synthesizeWithError:error];
}
