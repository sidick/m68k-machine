/* Programs for examples/bench.rs. The table at the start of the image has a
 * branch to each: a function of a number of rounds, which returns something to
 * compare. The caller has set r1 and LR; there is nothing else here. */
#include "coremark.h"

#ifdef __PPC__ /* the 68k has crates/m68k-vp/bench/start.c instead */
__asm__(".section .text.start,\"ax\"\n"
        "b bench_coremark\n"
        "b bench_sort\n"
        "b bench_matrix\n"
        "b bench_mandelbrot\n"
        "b bench_vertices\n"
        ".text\n");
#endif

typedef unsigned int u32;

void *memset(void *to, int value, unsigned long size)
{
    volatile char *p = to; /* or it is made a call of itself */
    while (size--)
        *p++ = (char)value;
    return to;
}

void *memcpy(void *to, const void *from, unsigned long size)
{
    volatile char *p = to;
    const char *q = from;
    while (size--)
        *p++ = *q++;
    return to;
}

static u32 state = 1;

static u32 number(void)
{
    return state = state * 1103515245u + 12345u;
}

/* CoreMark. It checks its own results; "validated" is all it is asked for. The
 * time is the caller's affair, so it is told that it took long enough. */
volatile ee_s32 seed1_volatile = 0, seed2_volatile = 0, seed3_volatile = 0x66;
volatile ee_s32 seed4_volatile, seed5_volatile;
ee_u32 default_num_contexts = 1;
static int validated;

void start_time(void) {}
void stop_time(void) {}
CORE_TICKS get_time(void) { return 10; }
secs_ret time_in_secs(CORE_TICKS ticks) { return ticks; }
void portable_init(core_portable *p, int *argc, char *argv[])
{
    (void)argc, (void)argv;
    p->portable_id = 1;
}
void portable_fini(core_portable *p) { p->portable_id = 0; }

int ee_printf(const char *format, ...)
{
    /* "Correct operation validated. ..." */
    if (format[0] == 'C' && format[1] == 'o' && format[2] == 'r' && format[3] == 'r')
        validated = 1;
    return 0;
}

int coremark_main(void);

u32 bench_coremark(u32 rounds)
{
    seed4_volatile = (ee_s32)rounds;
    validated = 0;
    coremark_main();
    return (u32)validated;
}

/* Heap sort by a comparison that is called through a pointer. */
static int less(const u32 *a, const u32 *b) { return *a < *b; }
static int (*volatile compare)(const u32 *, const u32 *) = less;

u32 bench_sort(u32 rounds)
{
    enum { N = 2000 };
    static u32 heap[N];
    int (*lower)(const u32 *, const u32 *) = compare;
    u32 sum = 0;
    while (rounds--) {
        for (u32 i = 0; i < N; i++)
            heap[i] = number();
        u32 start = N / 2, end = N;
        while (end > 1) {
            if (start) {
                start--;
            } else {
                u32 top = heap[--end];
                heap[end] = heap[0];
                heap[0] = top;
            }
            u32 root = start;
            for (;;) {
                u32 child = 2 * root + 1;
                if (child >= end)
                    break;
                if (child + 1 < end && lower(&heap[child], &heap[child + 1]))
                    child++;
                if (!lower(&heap[root], &heap[child]))
                    break;
                u32 other = heap[root];
                heap[root] = heap[child];
                heap[child] = other;
                root = child;
            }
        }
        for (u32 i = 1; i < N; i++)
            sum = sum * 31 + (heap[i - 1] <= heap[i]) + (heap[i] >> 7);
    }
    return sum;
}

/* Double precision: products of matrices. */
u32 bench_matrix(u32 rounds)
{
    enum { N = 32 };
    static double a[N][N], b[N][N], c[N][N];
    for (int i = 0; i < N; i++)
        for (int j = 0; j < N; j++) {
            a[i][j] = (double)(int)(number() >> 8) / 3e7;
            b[i][j] = (double)(int)(number() >> 8) / 3e7;
        }
    while (rounds--) {
        for (int i = 0; i < N; i++)
            for (int j = 0; j < N; j++) {
                double sum = 0;
                for (int k = 0; k < N; k++)
                    sum += a[i][k] * b[k][j];
                c[i][j] = sum;
            }
        for (int i = 0; i < N; i++)
            a[i][i] = c[i][i] / N + 0.1;
    }
    u32 sum = 0;
    for (int i = 0; i < N; i++)
        for (int j = 0; j < N; j++)
            sum = sum * 31 + (u32)(int)(c[i][j] * 1000.0);
    return sum;
}

/* Double precision with a comparison each time. */
u32 bench_mandelbrot(u32 rounds)
{
    u32 sum = 0;
    while (rounds--)
        for (int y = 0; y < 48; y++)
            for (int x = 0; x < 64; x++) {
                double cr = x / 24.0 - 2.0, ci = y / 20.0 - 1.2, r = 0, i = 0;
                int n = 0;
                while (n < 100 && r * r + i * i < 4.0) {
                    double t = r * r - i * i + cr;
                    i = 2 * r * i + ci;
                    r = t;
                    n++;
                }
                sum = sum * 31 + (u32)n;
            }
    return sum;
}

/* What a 3D game does: single precision, a division, conversions to integers. */
u32 bench_vertices(u32 rounds)
{
    enum { N = 256 };
    static float in[N][3];
    static int out[N][2];
    static float m[3][4] = {
        { 0.8f, -0.6f, 0.1f, 3.0f }, { 0.55f, 0.75f, 0.3f, -2.0f }, { 0.2f, 0.1f, 0.95f, 40.0f }
    };
    for (int i = 0; i < N; i++)
        for (int j = 0; j < 3; j++)
            in[i][j] = (float)((int)(number() >> 16) - 32768) / 3000.0f;
    u32 sum = 0;
    while (rounds--) {
        for (int i = 0; i < N; i++) {
            float x = in[i][0], y = in[i][1], z = in[i][2];
            float tx = m[0][0] * x + m[0][1] * y + m[0][2] * z + m[0][3];
            float ty = m[1][0] * x + m[1][1] * y + m[1][2] * z + m[1][3];
            float tz = m[2][0] * x + m[2][1] * y + m[2][2] * z + m[2][3];
            float w = 256.0f / tz;
            out[i][0] = (int)(tx * w) + 160;
            out[i][1] = (int)(ty * w) + 100;
        }
        m[0][3] += 0.01f;
        sum = sum * 31 + (u32)out[rounds % N][0] + (u32)out[rounds % N][1];
    }
    return sum;
}
