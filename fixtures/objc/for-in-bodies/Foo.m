@interface Foo
+ (void)ping;
- (void)ping;
@end
@implementation Foo
+ (void)ping {}
- (void)ping {}
@end

void singleDynamic(id xs) { for (id Foo in xs) [Foo ping]; [Foo ping]; }
void blockDynamic(id xs) { for (id Foo in xs) { [Foo ping]; } [Foo ping]; }
void nestedDynamic(id xs) { for (id Foo in xs) if (xs) [Foo ping]; [Foo ping]; }
void singleTyped(id xs) { for (Foo *value in xs) [value ping]; [Foo ping]; }
void blockTyped(id xs) { for (Foo *value in xs) { [value ping]; } [Foo ping]; }
