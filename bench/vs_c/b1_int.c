#include <stdio.h>
#include <stdint.h>

int main(void) {
    int64_t n = 0;
    FILE *f = fopen("b1_in.bin", "rb");
    if (!f || fread(&n, sizeof n, 1, f) != 1) return 1;
    fclose(f);
    int64_t total = 0;
    for (int64_t k = 0; k < 2000; k++) {
        int64_t acc = 0;
        for (int64_t i = 0; i < n; i++) acc += i * i;
        total += acc;
    }
    printf("%lld\n", (long long)total);
    return 0;
}
