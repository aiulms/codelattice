#import "Calls.h"

int main(void) {
    int (*fp)(int) = 0;
    int result = 0;
    result += helper(2);
    result += declared_in_header(3);
    result += header_only(4);
    result += ambiguous_fn(5);
    result += missing_fn(6);
    result += fp(7);
    result += (*fp)(8);
    return result;
}
