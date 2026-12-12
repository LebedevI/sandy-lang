#include <stdio.h>
#include <immintrin.h>

/* a — 65536 f32 по смещению 0, b — по смещению 65536 (в float) */
static float buf[131072] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("b2_in.bin", "rb");
    if (!f) return 1;
    if (fread(buf, sizeof(float), 131072, f) != 131072) return 1;
    fclose(f);
    const float *a = buf;
    const float *b = buf + 65536;
    double total = 0.0;
    for (long pass = 0; pass < 8000; pass++) {
        const float *p = a;
        const float *q = b;
        for (long j = 0; j < 65536; j += 64) {
            __m256 acc0 = _mm256_setzero_ps();
            __m256 acc1 = _mm256_setzero_ps();
            acc0 = _mm256_add_ps(acc0, _mm256_mul_ps(_mm256_load_ps(p + 0),  _mm256_load_ps(q + 0)));
            acc0 = _mm256_add_ps(acc0, _mm256_mul_ps(_mm256_load_ps(p + 8),  _mm256_load_ps(q + 8)));
            acc0 = _mm256_add_ps(acc0, _mm256_mul_ps(_mm256_load_ps(p + 16), _mm256_load_ps(q + 16)));
            acc0 = _mm256_add_ps(acc0, _mm256_mul_ps(_mm256_load_ps(p + 24), _mm256_load_ps(q + 24)));
            acc1 = _mm256_add_ps(acc1, _mm256_mul_ps(_mm256_load_ps(p + 32), _mm256_load_ps(q + 32)));
            acc1 = _mm256_add_ps(acc1, _mm256_mul_ps(_mm256_load_ps(p + 40), _mm256_load_ps(q + 40)));
            acc1 = _mm256_add_ps(acc1, _mm256_mul_ps(_mm256_load_ps(p + 48), _mm256_load_ps(q + 48)));
            acc1 = _mm256_add_ps(acc1, _mm256_mul_ps(_mm256_load_ps(p + 56), _mm256_load_ps(q + 56)));
            __m256 s8 = _mm256_add_ps(acc0, acc1);
            __m128 lo = _mm256_castps256_ps128(s8);
            __m128 hi = _mm256_extractf128_ps(s8, 1);
            __m128 s4 = _mm_add_ps(lo, hi);
            s4 = _mm_hadd_ps(s4, s4);
            total += (double)_mm_cvtss_f32(s4);
            p += 64;
            q += 64;
        }
    }
    printf("%.15f\n", total);
    return 0;
}
