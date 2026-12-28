#include <stdio.h>
#include <stdint.h>

#define X2_N 131072

static uint64_t arr[X2_N] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("x2_in.bin", "rb");
    if (!f || fread(arr, sizeof arr, 1, f) != 1) return 1;
    fclose(f);
    for (uint64_t pass = 0; pass < 200; pass++) {
        for (uint64_t i = 0; i < (uint64_t)X2_N; i++) {
            uint64_t v = arr[i];
            v = (v + pass) ^ (i * 2654435761ULL);
            arr[i] = v;
        }
    }
    uint64_t sum = 0;
    for (uint64_t j = 0; j < (uint64_t)X2_N; j++) sum ^= arr[j] + j;
    printf("0x%016llx\n", (unsigned long long)sum);
    return 0;
}
