// A.m 的 hidden 是 static（内部链接）：B.m 的 extern 调用不得连到这里。
static int hidden(int value) {
    return value;
}
