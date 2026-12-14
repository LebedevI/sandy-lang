#include <stdio.h>

/* x — 131072 f32 по смещению 0, y — по смещению 131072 (в float) */
static float buf[262144] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("b5_in.bin", "rb");
    if (!f) return 1;
    if (fread(buf, sizeof(float), 262144, f) != 262144) return 1;
    fclose(f);
    const float *x = buf;
    float *y = buf + 131072;
    const float a = 0.5f;
    for (long pass = 0; pass < 3000; pass++) {
        /* b зависит от pass: иначе gcc -O3 выносит неизменный цикл из pass */
        const float b = -0.25f - (float)(pass & 3);
        for (long i = 0; i < 131072; i++) {
            y[i] = a * x[i] + b;
        }
    }
    double sum = 0.0;
    for (long i = 0; i < 131072; i++) sum += (double)y[i];
    printf("%.15f\n", sum);
    return 0;
}
