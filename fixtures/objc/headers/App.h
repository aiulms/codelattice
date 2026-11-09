#import <Foundation/Foundation.h>

int app_helper(int value);

@interface App : NSObject
- (void)start;
+ (instancetype)sharedApp;
@end
