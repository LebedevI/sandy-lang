#include <stdio.h>
#include <stdint.h>

#define X3_N 262144

static uint64_t nxt[X3_N] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("x3_in.bin", "rb");
    if (!f || fread(nxt, sizeof nxt, 1, f) != 1) return 1;
    fclose(f);
    uint64_t idx = nxt[0];
    uint64_t acc = 0;
    for (uint64_t step = 0; step < 8000000ULL; step++) {
        idx = nxt[idx];
        acc ^= idx;
    }
    printf("0x%016llx\n", (unsigned long long)acc);
    return 0;
}
