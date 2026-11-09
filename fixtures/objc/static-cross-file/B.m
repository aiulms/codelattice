// extern 声明指向项目外部的实现（A.m 的 static 定义对 B.m 不可见）。
extern int hidden(int value);

int caller(void) {
    return hidden(1);
}
