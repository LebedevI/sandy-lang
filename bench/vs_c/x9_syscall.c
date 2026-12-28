#include <stdio.h>
#include <stdint.h>
#include <string.h>

static uint8_t buf[64] __attribute__((aligned(64)));

static inline long raw_syscall3(long nr, long a0, long a1, long a2) {
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(nr), "D"(a0), "S"(a1), "d"(a2)
                     : "rcx", "r11", "memory");
    return ret;
}

static inline uint64_t load64(const uint8_t *p) {
    uint64_t v;
    memcpy(&v, p, 8);
    return v;
}

int main(void) {
    uint64_t acc = 0;
    for (int i = 0; i < 50000; i++) {
        long fd = raw_syscall3(2, (long)"x9_in.bin", 0, 0); /* open */
        long got = raw_syscall3(0, fd, (long)buf, 16);      /* read */
        long closed = raw_syscall3(3, fd, 0, 0);            /* close */
        (void)closed;
        acc ^= load64(buf);
        acc += load64(buf + 8);
        acc += (uint64_t)got;
    }
    printf("0x%016llx\n", (unsigned long long)acc);
    return 0;
}
