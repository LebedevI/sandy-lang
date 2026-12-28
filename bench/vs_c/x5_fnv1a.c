#include <stdio.h>
#include <stdint.h>

#define X5_N 65536

static uint8_t buf[X5_N] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("x5_in.bin", "rb");
    if (!f || fread(buf, sizeof buf, 1, f) != 1) return 1;
    fclose(f);
    uint64_t h = 14695981039346656037ULL;
    for (int pass = 0; pass < 500; pass++) {
        for (uint64_t i = 0; i < (uint64_t)X5_N; i++) {
            h ^= (uint64_t)buf[i];
            h *= 1099511628211ULL;
        }
    }
    printf("0x%016llx\n", (unsigned long long)h);
    return 0;
}
