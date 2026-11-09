@interface Foo
+ (void)ping;
- (void)ping;
@end

@implementation Foo
+ (void)ping {}
- (void)ping {}
@end

void invoke(void) { id other = 0, Foo = 0; [Foo ping]; }
