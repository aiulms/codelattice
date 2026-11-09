// 两个文件各有同名 static hidden：各自调用必须命中本文件定义。
static int hidden(int value) {
    return value;
}

int callA(void) {
    return hidden(1);
}
