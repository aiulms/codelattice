// Review5 R5 反例：import 的 missing/Types.h 不存在；项目里只有
// unrelated/Types.h。basename 相同不构成路径命中证据。
#import "missing/Types.h"

int appMain(void) {
    return 0;
}
