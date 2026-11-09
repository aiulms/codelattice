#import <Foundation/Foundation.h>

@protocol Runnable <NSObject>
- (void)run;
+ (instancetype)make;
@end

@interface Selectors : NSObject <Runnable>
@property (nonatomic, strong) NSString *name;
@property (getter=isEnabled, setter=setEnabled:) BOOL enabled;
- (void)doIt;
+ (instancetype)make;
- (void)setValue:(int)value forKey:(NSString *)key;
- (void)run;
- (void)run;
@end

@interface Selectors (Extras)
- (void)extraWork;
@end
