// Review5 R3 身份碰撞反例：同一行声明/定义 +ping 与 -ping。
@interface Twin : NSObject
+ (void)ping; - (void)ping;
@end

@implementation Twin
+ (void)ping {} - (void)ping {}
@end
