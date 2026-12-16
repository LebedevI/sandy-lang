#include <stdio.h>

/* x — 65536 f64 по смещению 0, y — по смещению 65536 (в double) */
static double buf[131072] __attribute__((aligned(64)));

int main(void) {
    FILE *f = fopen("b6_in.bin", "rb");
    if (!f) return 1;
    if (fread(buf, sizeof(double), 131072, f) != 131072) return 1;
    fclose(f);
    const double *x = buf;
    const double *y = buf + 65536;
    double total = 0.0;
    for (long pass = 0; pass < 3000; pass++) {
        const double bias = (double)(pass & 3) * 0.125;
        double acc = 0.0;
        for (long i = 0; i < 65536; i++) {
            acc += (x[i] + bias) * y[i];
        }
        total += acc;
    }
    printf("%.15f\n", total);
    return 0;
}
