@interface Foo
+ (void)ping;
- (void)ping;
@end
@implementation Foo
+ (void)ping {}
- (void)ping {}
@end

void bare(void) { id Foo; Foo = 0; [Foo ping]; }
void initialized(void) { id Foo = 0; [Foo ping]; }
void multipleBare(void) { id other, Foo; Foo = 0; [Foo ping]; }
void multipleInitialized(void) { id other = 0, Foo = 0; [Foo ping]; }
void mixed(void) { id other = 0, Foo; Foo = 0; [Foo ping]; }
void pointerBare(void) { Foo *value; value = 0; [value ping]; }
void pointerInitialized(void) { Foo *value = 0; [value ping]; }
void pointersBare(void) { Foo *first, *value; value = 0; [value ping]; }
void pointersInitialized(void) { Foo *first = 0, *value = 0; [value ping]; }
void trueClass(void) { [Foo ping]; }
