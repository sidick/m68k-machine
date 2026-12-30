/* Where examples/bench.rs comes in: first in the image, with the number of a
 * program and of its rounds on the stack. The programs are the PowerPC's
 * (crates/ppc-vp/bench/bench.c). */
typedef unsigned int u32;
u32 bench_coremark(u32), bench_sort(u32), bench_matrix(u32);

u32 start(u32 which, u32 rounds)
{
    return which == 0   ? bench_coremark(rounds)
           : which == 1 ? bench_sort(rounds)
                        : bench_matrix(rounds);
}
