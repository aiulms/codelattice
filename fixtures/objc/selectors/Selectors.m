#import "Selectors.h"

@implementation Selectors
- (void)doIt {
    [self run];
}
+ (instancetype)make {
    return nil;
}
- (void)setValue:(int)value forKey:(NSString *)key {
}
- (void)run {
}
@end

@implementation Selectors (Extras)
- (void)extraWork {
}
@end

@implementation Other
- (void)doIt {
}
@end
