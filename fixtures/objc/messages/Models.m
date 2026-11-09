#import "Models.h"

@interface Widget ()
@property (nonatomic, strong) Widget *sibling;
@end

@implementation Base
- (void)baseWork {
}
- (void)shared {
}
+ (void)classShared {
}
@end

@implementation Widget {
    Widget *_backref;
}

- (void)work {
}
+ (void)classWork {
    [self classHelper];
    [super classShared];
}
+ (void)classHelper {
}
- (void)multi:(int)a other:(int)b {
}
- (void)shared {
    [super shared];
}
- (void)messaging {
    [self work];
    [self multi:1 other:2];
    [super shared];
    [Widget classWork];
    [self baseWork];
    [[Widget alloc] init];
    Widget *typed = nil;
    [typed work];
    [_backref work];
    [self.sibling work];
    id dynamic = nil;
    [dynamic work];
    [unknownThing doSomething];
    [NSArray array];
    [self missingSel];
}
- (void)ambiguousOwner {
    Unrelated *unrelated = nil;
    [unrelated work];
    DupBase *dup = nil;
    [dup dupMethod];
}
@end

@implementation DupBase
- (void)dupMethod {
}
@end

@implementation DupBase (Duplicated)
- (void)dupMethod {
}
@end
