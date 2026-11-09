#import "Foo.h"

@implementation Foo
+ (void)ping {}
- (void)ping {}
@end

// Review5 R4 词法遮蔽反例：Foo 是形参名（类型 id），不是类接收者。
// [Foo ping] 不得解析到 +ping（confidence=0.85 的旧错误目标）。
void invoke(id Foo) {
    [Foo ping];
}
