// Minimal user-space sampling profiler: samples every thread of <pid> via perf_event_open
// (CPU clock, user only), prints "tid ip" lines (with SAMPLER_TIME=1 "tid ip second"). Usage: sampler <pid> <seconds> [hz=499] > out.txt
#define _GNU_SOURCE
#include <dirent.h>
#include <linux/perf_event.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define MAXT 4096
#define PAGES 8
static struct { int tid, fd; void *mm; } T[MAXT];
static int nt;
static long psz;
static int hz = 499;

static int have(int tid) { for (int i = 0; i < nt; i++) if (T[i].tid == tid) return 1; return 0; }

static void attach(int pid) {
    char p[64]; snprintf(p, sizeof p, "/proc/%d/task", pid);
    DIR *d = opendir(p); if (!d) return;
    struct dirent *e;
    while ((e = readdir(d))) {
        int tid = atoi(e->d_name); if (tid <= 0 || have(tid) || nt >= MAXT) continue;
        struct perf_event_attr a; memset(&a, 0, sizeof a);
        a.size = sizeof a; a.type = PERF_TYPE_SOFTWARE; a.config = PERF_COUNT_SW_TASK_CLOCK;
        a.freq = 0; a.sample_period = 1000000000L / hz; a.sample_type = PERF_SAMPLE_IP | PERF_SAMPLE_TID;
        a.exclude_kernel = 1; a.exclude_hv = 1; a.disabled = 0;
        int fd = syscall(SYS_perf_event_open, &a, tid, -1, -1, 0);
        if (fd < 0) { T[nt].tid = tid; T[nt].fd = -1; T[nt].mm = 0; nt++; continue; }
        void *mm = mmap(0, (PAGES + 1) * psz, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (mm == MAP_FAILED) { perror("mmap"); close(fd); T[nt].tid = tid; T[nt].fd = -1; T[nt].mm = 0; nt++; continue; }
        T[nt].tid = tid; T[nt].fd = fd; T[nt].mm = mm; nt++;
    }
    closedir(d);
}

// SAMPLER_TIME=1: a third field, the wall clock's second (Unix time) when the sample was
// read (the rings are read every few milliseconds), to tie samples to the runtime's lines.
static int with_time = -1;

static long drain(void) {
    long n = 0;
    if (with_time < 0) { const char *v = getenv("SAMPLER_TIME"); with_time = v && v[0] == '1'; }
    long now = with_time ? (long)time(NULL) : 0;
    for (int i = 0; i < nt; i++) {
        if (!T[i].mm) continue;
        struct perf_event_mmap_page *h = T[i].mm;
        char *data = (char *)T[i].mm + psz; uint64_t size = PAGES * psz;
        uint64_t head = __atomic_load_n(&h->data_head, __ATOMIC_ACQUIRE), tail = h->data_tail;
        while (tail < head) {
            struct perf_event_header eh; char buf[256];
            for (size_t k = 0; k < sizeof eh; k++) ((char *)&eh)[k] = data[(tail + k) % size];
            if (eh.size == 0 || eh.size > sizeof buf) { tail = head; break; }
            for (size_t k = 0; k < eh.size; k++) buf[k] = data[(tail + k) % size];
            if (eh.type == PERF_RECORD_SAMPLE) {
                uint64_t ip = *(uint64_t *)(buf + 8); uint32_t tid = *(uint32_t *)(buf + 20);
                if (with_time) printf("%u %lx %ld\n", tid, (unsigned long)ip, now);
                else printf("%u %lx\n", tid, (unsigned long)ip);
                n++;
            }
            tail += eh.size;
        }
        __atomic_store_n(&h->data_tail, tail, __ATOMIC_RELEASE);
    }
    return n;
}

int main(int argc, char **argv) {
    if (argc < 3) { fprintf(stderr, "usage: sampler pid seconds [hz]\n"); return 2; }
    int pid = atoi(argv[1]); double secs = atof(argv[2]); if (argc > 3) hz = atoi(argv[3]);
    psz = sysconf(_SC_PAGESIZE);
    struct timespec t0, t; clock_gettime(CLOCK_MONOTONIC, &t0);
    long total = 0; int rescan = 0;
    for (;;) {
        if (rescan-- <= 0) { attach(pid); rescan = 20; }
        total += drain();
        clock_gettime(CLOCK_MONOTONIC, &t);
        if ((t.tv_sec - t0.tv_sec) + (t.tv_nsec - t0.tv_nsec) / 1e9 >= secs) break;
        usleep(50000);
    }
    total += drain();
    int ok = 0; for (int i = 0; i < nt; i++) ok += T[i].mm != 0;
    fprintf(stderr, "sampler: %d/%d threads attached, %ld samples\n", ok, nt, total);
    return 0;
}
