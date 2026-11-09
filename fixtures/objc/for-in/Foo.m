@interface Foo
+ (void)ping;
- (void)ping;
@end

@implementation Foo
+ (void)ping {}
- (void)ping {}
@end

void invoke(id xs) { for (id Foo in xs) { [Foo ping]; } }
