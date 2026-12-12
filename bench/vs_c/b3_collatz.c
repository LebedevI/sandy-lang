#include <stdio.h>
#include <stdint.h>

static int64_t steps(int64_t n) {
    int64_t c = 0;
    while (n > 1) {
        n = (n & 1) ? 3 * n + 1 : n >> 1;
        c++;
    }
    return c;
}

int main(void) {
    int64_t total = 0;
    for (int64_t n = 1; n <= 1000000; n++) total += steps(n);
    printf("%lld\n", (long long)total);
    return 0;
}
