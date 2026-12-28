/* Preloaded into the bundled Yosys (see bundle-tools.sh): glibc's get_nprocs, which is behind
 * std::thread::hardware_concurrency, answering from memory after the first call. */
#define _GNU_SOURCE
#include <sched.h>
#include <stdatomic.h>

int get_nprocs(void)
{
	static atomic_int count;
	int n = atomic_load_explicit(&count, memory_order_relaxed);
	if (n == 0) {
		cpu_set_t set;
		n = sched_getaffinity(0, sizeof set, &set) == 0 ? CPU_COUNT(&set) : 1;
		atomic_store_explicit(&count, n, memory_order_relaxed);
	}
	return n;
}
