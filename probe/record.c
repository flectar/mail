// record.c : notes the first call of every function of the app's library, for a test on an emulator. It takes the library's name in the
// installed app and needs the real one, so it is loaded right after that and before Java calls anything in it. With a table of
// functions in DIR it puts a breakpoint at the start of each. The first call stops there, and the handler puts the byte back.
#define _GNU_SOURCE
#include <android/log.h>
#include <fcntl.h>
#include <link.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

#define DIR "/data/local/tmp/record/"
#define SAY(...) __android_log_print(ANDROID_LOG_INFO, "flectar-record", __VA_ARGS__)
#define TRAP 0xCC

// What the file holds: this, then the numbers of the functions in the order of their first calls, then the times of those.
struct head {
    uint64_t loaded_ns;
    uint32_t functions;
    _Atomic uint32_t called;
};
static struct head *head;
static uint32_t *order;
static uint64_t *times;
static const uint32_t *starts;  // from the library's own zero, sorted
static uint32_t functions;
static uint8_t *bytes;
static _Atomic uint8_t *seen;
static uint8_t *base;
static struct sigaction before;

static uint64_t now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000ull + t.tv_nsec;
}

// Takes no lock and no memory: arrays made beforehand, and a counter.
static void trapped(int number, siginfo_t *info, void *context) {
    greg_t *rip = &((ucontext_t *)context)->uc_mcontext.gregs[REG_RIP];
    uintptr_t at = (uintptr_t)*rip - 1 - (uintptr_t)base;
    uint32_t low = 0, high = functions;
    while (low < high) {
        uint32_t middle = low + (high - low) / 2;
        if (starts[middle] < at) low = middle + 1; else high = middle;
    }
    if (low == functions || starts[low] != at) {  // not one of ours
        sigaction(number, &before, NULL);
        return;
    }
    // Another thread may have stopped here as well. The one that comes second notes nothing and goes on.
    if (!atomic_exchange_explicit(&seen[low], 1, memory_order_acq_rel)) {
        uint64_t time = now();
        uint32_t turn = atomic_fetch_add_explicit(&head->called, 1, memory_order_relaxed);
        order[turn] = low;
        times[turn] = time;
    }
    *(volatile uint8_t *)(base + at) = bytes[low];
    *rip -= 1;
}

static int find(struct dl_phdr_info *info, size_t size, void *data) {
    if (info->dlpi_name == NULL || strstr(info->dlpi_name, "libflectar_real.so") == NULL) return 0;
    *(struct dl_phdr_info *)data = *info;
    return 1;
}

__attribute__((constructor)) static void start(void) {
    uint64_t loaded = now();
    SAY("the library is loaded at %llu ns", (unsigned long long)loaded);
    int table = open(DIR "functions", O_RDONLY | O_CLOEXEC);
    struct stat info;
    if (table < 0 || fstat(table, &info) != 0) return;
    struct dl_phdr_info library;
    if (!dl_iterate_phdr(find, &library)) { SAY("STOP: no library"); return; }
    base = (uint8_t *)library.dlpi_addr;
    functions = info.st_size / sizeof *starts;
    starts = mmap(NULL, info.st_size, PROT_READ, MAP_PRIVATE | MAP_POPULATE, table, 0);
    char name[64];
    snprintf(name, sizeof name, DIR "%d.calls", getpid());
    size_t size = sizeof *head + functions * (sizeof *order + sizeof *times) + 8;
    int file = open(name, O_RDWR | O_CREAT | O_TRUNC | O_CLOEXEC, 0666);
    if (file < 0 || ftruncate(file, size) != 0) { SAY("STOP: no file %s", name); return; }
    head = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    bytes = mmap(NULL, functions * 2, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (starts == MAP_FAILED || head == MAP_FAILED || bytes == MAP_FAILED) { SAY("STOP: no memory"); return; }
    seen = (_Atomic uint8_t *)bytes + functions;
    times = (uint64_t *)(head + 1);
    order = (uint32_t *)(times + functions);
    head->loaded_ns = loaded;
    head->functions = functions;
    for (int i = 0; i < library.dlpi_phnum; i++) {
        const ElfW(Phdr) *part = &library.dlpi_phdr[i];
        if (part->p_type != PT_LOAD || !(part->p_flags & PF_X)) continue;
        uintptr_t page = getpagesize(), from = (uintptr_t)base + part->p_vaddr, to = from + part->p_memsz;
        from &= -page;
        if (mprotect((void *)from, to - from, PROT_READ | PROT_WRITE | PROT_EXEC) != 0) { SAY("STOP: the code stays read-only: %m"); return; }
    }
    struct sigaction action = {.sa_sigaction = trapped, .sa_flags = SA_SIGINFO | SA_ONSTACK | SA_RESTART | SA_NODEFER};
    sigaction(SIGTRAP, &action, &before);
    for (uint32_t i = 0; i < functions; i++) {
        bytes[i] = base[starts[i]];
        *(volatile uint8_t *)(base + starts[i]) = TRAP;
    }
    SAY("%u functions wait for their first call, after %llu ms", functions, (unsigned long long)(now() - loaded) / 1000000);
}
