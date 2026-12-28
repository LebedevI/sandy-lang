#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include <emmintrin.h>

static uint8_t buf[176] __attribute__((aligned(64)));

static inline __m128i load128(const uint8_t *p) {
    __m128i v;
    memcpy(&v, p, 16);
    return v;
}

__attribute__((noinline))
static int64_t x8_abi(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f,
                      __m128i v0, __m128i v1, __m128i v2, __m128i v3,
                      __m128i v4, __m128i v5, __m128i v6, __m128i v7) {
    __m128i accv = _mm_xor_si128(v0, v1);
    accv = _mm_add_epi32(accv, v2);
    accv = _mm_xor_si128(accv, v3);
    accv = _mm_add_epi32(accv, v4);
    accv = _mm_xor_si128(accv, v5);
    accv = _mm_add_epi32(accv, v6);
    accv = _mm_xor_si128(accv, v7);
    uint64_t vm = (uint64_t)(unsigned)_mm_movemask_epi8(accv);
    uint64_t r = (uint64_t)a ^ ((uint64_t)b * 3ULL);
    r += (uint64_t)c * 5ULL;
    r ^= (uint64_t)d * 7ULL;
    r += (uint64_t)e * 11ULL;
    r ^= (uint64_t)f * 13ULL;
    r ^= vm;
    return (int64_t)r;
}

int main(void) {
    FILE *f = fopen("x8_in.bin", "rb");
    if (!f || fread(buf, sizeof buf, 1, f) != 1) return 1;
    fclose(f);
    int64_t a, b, c, d, e, ge;
    memcpy(&a, buf + 0, 8);
    memcpy(&b, buf + 8, 8);
    memcpy(&c, buf + 16, 8);
    memcpy(&d, buf + 24, 8);
    memcpy(&e, buf + 32, 8);
    memcpy(&ge, buf + 40, 8);
    __m128i v0 = load128(buf + 48);
    __m128i v1 = load128(buf + 64);
    __m128i v2 = load128(buf + 80);
    __m128i v3 = load128(buf + 96);
    __m128i v4 = load128(buf + 112);
    __m128i v5 = load128(buf + 128);
    __m128i v6 = load128(buf + 144);
    __m128i v7 = load128(buf + 160);
    __m128i vstep = _mm_set1_epi32(305419896);
    uint64_t total = 0;
    for (int64_t i = 0; i < 6000000; i++) {
        a += 1;
        b += 3;
        c += 5;
        d += 7;
        e += 11;
        ge += 13;
        v0 = _mm_add_epi32(v0, vstep);
        v1 = _mm_add_epi32(v1, vstep);
        v2 = _mm_add_epi32(v2, vstep);
        v3 = _mm_add_epi32(v3, vstep);
        v4 = _mm_add_epi32(v4, vstep);
        v5 = _mm_add_epi32(v5, vstep);
        v6 = _mm_add_epi32(v6, vstep);
        v7 = _mm_add_epi32(v7, vstep);
        total ^= (uint64_t)x8_abi(a, b, c, d, e, ge, v0, v1, v2, v3, v4, v5, v6, v7);
    }
    printf("0x%016llx\n", (unsigned long long)total);
    return 0;
}
