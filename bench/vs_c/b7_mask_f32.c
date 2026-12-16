#include <stdio.h>

/* x — 131072 f32 по смещению 0, y — по смещению 131072 (в float) */
static float buf[262144] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("b7_in.bin", "rb");
    if (!f) return 1;
    if (fread(buf, sizeof(float), 262144, f) != 262144) return 1;
    fclose(f);
    const float *x = buf;
    float *y = buf + 131072;
    const float scale = 0.5f;
    const float zero = 0.0f;
    for (long pass = 0; pass < 3000; pass++) {
        const float lim = 60.0f - (float)(pass & 3);
        for (long i = 0; i < 131072; i++) {
            const float v = x[i];
            y[i] = (v > zero && v < lim) ? v * scale : zero;
        }
    }
    double sum = 0.0;
    for (long i = 0; i < 131072; i++) sum += (double)y[i];
    printf("%.15f\n", sum);
    return 0;
}
