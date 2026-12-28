#include <stdio.h>
#include <stdint.h>

int main(void) {
    uint64_t hdr[2] = {0, 0};
    FILE *f = fopen("x1_in.bin", "rb");
    if (!f || fread(hdr, sizeof hdr, 1, f) != 1) return 1;
    fclose(f);
    uint64_t n = hdr[0];
    uint64_t state = hdr[1];
    uint64_t acc = 0;
    for (uint64_t i = 0; i < n; i++) {
        uint64_t b = state & 1023ULL;
        if (b < 512ULL)
            state = (state * 6364136223846793005ULL) ^ 1442695040888963407ULL;
        else
            state = (state >> 3) + 2862933555777941757ULL;
        uint64_t t;
        if ((state & 1ULL) != 0)
            t = state + 3202034522624059733ULL;
        else
            t = state ^ 3935559000370003845ULL;
        acc ^= t;
    }
    printf("0x%016llx\n", (unsigned long long)acc);
    return 0;
}
