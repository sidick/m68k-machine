/* What scripts/warpos-programs.sh has vbcc compile, by a vbcc that is a PowerPC program itself:
 * sorting, floating point and the C library, with the results as text. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
static unsigned crc(const unsigned char *p, int n) {
    unsigned c = ~0u; int k;
    while (n--) { c ^= *p++; for (k = 0; k < 8; k++) c = c & 1 ? c >> 1 ^ 0xEDB88320u : c >> 1; }
    return ~c;
}
static int by(const void *a, const void *b) { return *(const int *)a - *(const int *)b; }
int main(int argc, char **argv) {
    int i, x, y, n, in = 0; unsigned r = 1; double s = 0; char line[80];
    int *v = malloc(50000 * sizeof(int));
    for (i = 0; i < 50000; i++) { r = r * 1103515245u + 12345u; v[i] = r >> 4 & 0xFFFFFF; }
    qsort(v, 50000, sizeof(int), by);
    printf("%d arguments, crc of sorted: %08x\n", argc - 1, crc((unsigned char *)v, 200000));
    for (y = 0; y < 24; y++) {
        for (x = 0; x < 72; x++) {
            double a = x / 24.0 - 2.1, b = y / 10.0 - 1.15, p = 0, q = 0, t;
            for (n = 0; n < 2000 && p * p + q * q < 4; n++) { t = p * p - q * q + a; q = 2 * p * q + b; p = t; }
            line[x] = n >= 2000 ? '#' : " .:-=+*%"[n & 7]; in += n;
        }
        line[x] = 0; puts(line);
    }
    for (i = 1; i < 2000; i++) s += sin(i) * sqrt(i) / exp(i / 500.0) + atan2(i, 3) - log(i) * pow(i, 0.25);
    printf("steps %d, sum %.12f %g %e\n", in, s, 1 / 3.0, 1e100 / 7);
    return 7;
}
