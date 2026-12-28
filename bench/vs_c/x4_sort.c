#include <stdio.h>
#include <stdint.h>

#define X4_N 32768

static int64_t orig[X4_N] __attribute__((aligned(64)));
static int64_t work[X4_N] __attribute__((aligned(64)));

static void x4_sift(int64_t *arr, int64_t start, int64_t end) {
    int64_t root = start;
    int go = 1;
    while (go) {
        int64_t left = root * 2 + 1;
        if (left >= end) {
            go = 0;
        } else {
            int64_t best = left;
            int64_t right = left + 1;
            if (right < end) {
                if (arr[right] > arr[best]) best = right;
            }
            int64_t vr = arr[root];
            int64_t vb = arr[best];
            if (vb > vr) {
                arr[root] = vb;
                arr[best] = vr;
                root = best;
            } else {
                go = 0;
            }
        }
    }
}

static void x4_heapsort(int64_t *arr, int64_t n) {
    if (n > 1) {
        for (int64_t s = n / 2 - 1; s >= 0; s--) x4_sift(arr, s, n);
    }
    for (int64_t e = n - 1; e > 0; e--) {
        int64_t tmp = arr[0];
        int64_t last = arr[e];
        arr[0] = last;
        arr[e] = tmp;
        x4_sift(arr, 0, e);
    }
}

int main(void) {
    FILE *f = fopen("x4_in.bin", "rb");
    if (!f || fread(orig, sizeof orig, 1, f) != 1) return 1;
    fclose(f);
    uint64_t checksum = 0;
    for (int64_t rep = 0; rep < 30; rep++) {
        for (int64_t i = 0; i < X4_N; i++) work[i] = orig[i] + rep;
        x4_heapsort(work, X4_N);
        for (int64_t j = 0; j < X4_N; j++) {
            uint64_t w = (uint64_t)work[j];
            checksum ^= (uint64_t)j + w;
        }
    }
    printf("0x%016llx\n", (unsigned long long)checksum);
    return 0;
}
