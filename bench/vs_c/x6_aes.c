#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include <wmmintrin.h>

#define X6_TOTAL 524480
#define X6_PASSES 300

static uint8_t buf[X6_TOTAL] __attribute__((aligned(64)));
static uint8_t tmp[64] __attribute__((aligned(64)));

static inline __m128i load128(const uint8_t *p) {
    __m128i v;
    memcpy(&v, p, 16);
    return v;
}

static inline __m128i aes_block(const uint8_t *blk, const uint8_t *keys) {
    __m128i st = _mm_xor_si128(load128(blk), load128(keys));
    st = _mm_aesenc_si128(st, load128(keys + 16));
    st = _mm_aesenc_si128(st, load128(keys + 32));
    st = _mm_aesenc_si128(st, load128(keys + 48));
    st = _mm_aesenc_si128(st, load128(keys + 64));
    st = _mm_aesenc_si128(st, load128(keys + 80));
    st = _mm_aesenc_si128(st, load128(keys + 96));
    st = _mm_aesenc_si128(st, load128(keys + 112));
    st = _mm_aesenc_si128(st, load128(keys + 128));
    st = _mm_aesenc_si128(st, load128(keys + 144));
    st = _mm_aesenclast_si128(st, load128(keys + 160));
    return st;
}

int main(void) {
    FILE *f = fopen("x6_in.bin", "rb");
    if (!f || fread(buf, sizeof buf, 1, f) != 1) return 1;
    fclose(f);
    const uint8_t *keys = buf + 16;

    __m128i kst = aes_block(buf, keys);
    memcpy(tmp, &kst, 16);
    uint64_t kw0, kw1;
    memcpy(&kw0, tmp, 8);
    memcpy(&kw1, tmp + 8, 8);
    if (kw0 == 3460026112562742377ULL && kw1 == 6540832429114379736ULL)
        printf("aes_kat=ok\n");
    else
        printf("aes_kat=FAIL\n");

    __m128i accv = _mm_setzero_si128();
    for (int pass = 0; pass < X6_PASSES; pass++) {
        for (int off = 192; off < X6_TOTAL; off += 16) {
            __m128i st = aes_block(buf + off, keys);
            accv = _mm_add_epi32(accv, st);
        }
    }
    memcpy(tmp, &accv, 16);
    uint64_t w0, w1;
    memcpy(&w0, tmp, 8);
    memcpy(&w1, tmp + 8, 8);
    printf("0x%016llx\n", (unsigned long long)w0);
    printf("0x%016llx\n", (unsigned long long)w1);
    return 0;
}
