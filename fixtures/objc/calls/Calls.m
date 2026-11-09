#import "Calls.h"

static int helper(int value) {
    return value;
}

int declared_in_header(int value) {
    return helper(value);
}

int ambiguous_fn(int value) {
    return value;
}
