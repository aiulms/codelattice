#import <Foundation/Foundation.h>

@interface Base : NSObject
- (void)baseWork;
- (void)shared;
+ (void)classShared;
@end

@interface Widget : Base
- (void)work;
+ (void)classWork;
+ (void)classHelper;
- (void)shared;
@end

@interface Unrelated : NSObject
- (void)work;
@end

@interface DupBase : NSObject
- (void)dupMethod;
@end
