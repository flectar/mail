#import <Foundation/Foundation.h>
/// Touches with exact times, by the records XCTest itself makes of them. Each step is ["down", seconds, x, y],
/// ["move", seconds, x, y] or ["up", seconds]. For throwaway tests only.
BOOL fingers(NSArray<NSArray *> *steps, NSError **error);
