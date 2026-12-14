#include <stdio.h>

/* x — 65536 f64 по смещению 0, y — по смещению 65536 (в double) */
static double buf[131072] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("b4_in.bin", "rb");
    if (!f) return 1;
    if (fread(buf, sizeof(double), 131072, f) != 131072) return 1;
    fclose(f);
    const double *x = buf;
    double *y = buf + 65536;
    const double alpha = 0.5;
    for (long pass = 0; pass < 3000; pass++) {
        for (long i = 0; i < 65536; i++) {
            y[i] = alpha * x[i] + y[i];
        }
    }
    double sum = 0.0;
    for (long i = 0; i < 65536; i++) sum += y[i];
    printf("%.15f\n", sum);
    return 0;
}
