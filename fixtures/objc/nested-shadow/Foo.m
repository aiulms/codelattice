// Review6 S1 反例：参数 Foo*Foo 与内层块 id Foo 同时遮蔽类名 Foo。
// clang -x objective-c -fsyntax-only 通过；旧实现把 [Foo ping] 当类消息连到 +ping。
@interface Foo
+ (void)ping;
- (void)ping;
@end

@implementation Foo
+ (void)ping {}
- (void)ping {}
@end

void invoke(Foo *Foo) {
    { id Foo = 0; [Foo ping]; }
}
