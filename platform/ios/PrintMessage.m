// The system's print window for a message that Rust wrote as a PDF
// (src/platform/ios/print.rs).

#import <UIKit/UIKit.h>

// Prefers the paper that the pages were written for.
@interface FlectarPrintDelegate : NSObject <UIPrintInteractionControllerDelegate>
@property(nonatomic) CGSize size;
@end

// Held while the window is open, as the controller doesn't hold it.
static FlectarPrintDelegate *current;

@implementation FlectarPrintDelegate
- (UIPrintPaper *)printInteractionController:(UIPrintInteractionController *)controller
                                 choosePaper:(NSArray<UIPrintPaper *> *)papers {
    (void)controller;
    return [UIPrintPaper bestPaperForPageSize:self.size withPapersFromArray:papers];
}
@end

// US Letter where people print on it (CLDR, paperSize in the territory
// information), and A4 elsewhere, in points.
void flectar_paper_size(double *width, double *height) {
    NSSet<NSString *> *letter = [NSSet setWithObjects:@"BZ", @"CA", @"CL", @"CO", @"CR", @"GT", @"MX",
                                                      @"NI", @"PA", @"PH", @"PR", @"SV", @"US", @"VE", nil];
    NSString *region = NSLocale.currentLocale.countryCode;
    BOOL isLetter = region && [letter containsObject:region];
    *width = isLetter ? 612 : 595.28;
    *height = isLetter ? 792 : 841.89;
}

void flectar_print_pdf(const char *title, const void *bytes, size_t length, double width, double height) {
    NSString *name = [NSString stringWithUTF8String:title];
    NSData *pdf = [NSData dataWithBytes:bytes length:length];
    dispatch_async(dispatch_get_main_queue(), ^{
        // Presenting again would close the window that is open.
        if (current) return;
        UIWindow *window = nil;
        for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
            if (![scene isKindOfClass:UIWindowScene.class]) continue;
            for (UIWindow *candidate in ((UIWindowScene *)scene).windows) {
                if (candidate.isKeyWindow) window = candidate;
            }
        }
        UIView *view = window.rootViewController.view;
        if (!view) {
            NSLog(@"Flectar Mail: there is no window to print from");
            return;
        }
        FlectarPrintDelegate *delegate = [FlectarPrintDelegate new];
        delegate.size = CGSizeMake(width, height);
        UIPrintInfo *info = [UIPrintInfo printInfo];
        info.outputType = UIPrintInfoOutputGeneral;
        info.jobName = name ?: @"";
        UIPrintInteractionController *controller = UIPrintInteractionController.sharedPrintController;
        controller.printInfo = info;
        controller.printingItem = pdf;
        controller.delegate = delegate;
        current = delegate;
        UIPrintInteractionCompletionHandler done =
            ^(UIPrintInteractionController *ended, BOOL completed, NSError *error) {
                (void)completed;
                if (error) NSLog(@"Flectar Mail: a message could not be printed: %@", error);
                // The PDF needn't stay in memory.
                ended.printingItem = nil;
                if (current == delegate) current = nil;
            };
        BOOL opens;
        if (UIDevice.currentDevice.userInterfaceIdiom == UIUserInterfaceIdiomPad) {
            CGRect middle = CGRectMake(CGRectGetMidX(view.bounds), CGRectGetMidY(view.bounds), 1, 1);
            opens = [controller presentFromRect:middle inView:view animated:YES completionHandler:done];
        } else {
            opens = [controller presentAnimated:YES completionHandler:done];
        }
        if (!opens) {
            NSLog(@"Flectar Mail: the print window did not open");
            controller.printingItem = nil;
            if (current == delegate) current = nil;
        }
    });
}
