#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include <nmmintrin.h>

#define X7_TOTAL 65552
#define X7_PASSES 8000

static uint8_t buf[X7_TOTAL] __attribute__((aligned(64)));

static inline uint64_t load64(const uint8_t *p) {
    uint64_t v;
    memcpy(&v, p, 8);
    return v;
}

int main(void) {
    FILE *f = fopen("x7_in.bin", "rb");
    if (!f || fread(buf, sizeof buf, 1, f) != 1) return 1;
    fclose(f);

    uint64_t acc = 0xFFFFFFFFULL;
    acc = _mm_crc32_u64(acc, load64(buf));
    acc = _mm_crc32_u64(acc, load64(buf + 8));
    uint64_t kat = (acc ^ 0xFFFFFFFFULL) & 0xFFFFFFFFULL;
    if (kat == 733958873ULL)
        printf("crc_kat=ok\n");
    else
        printf("crc_kat=FAIL\n");

    uint64_t h = 0xFFFFFFFFULL;
    for (int pass = 0; pass < X7_PASSES; pass++) {
        for (int off = 16; off < X7_TOTAL; off += 8) {
            h = _mm_crc32_u64(h, load64(buf + off));
        }
    }
    uint64_t res = (h ^ 0xFFFFFFFFULL) & 0xFFFFFFFFULL;
    printf("0x%016llx\n", (unsigned long long)res);
    return 0;
}
