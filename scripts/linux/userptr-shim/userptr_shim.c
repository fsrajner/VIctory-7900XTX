// LD_PRELOAD shim: lets amdgpu take memfd/shmem (MAP_SHARED) memory as a userptr buffer.
//
// libdrm's amdgpu_create_bo_from_user_mem always asks DRM_AMDGPU_GEM_USERPTR with
// AMDGPU_GEM_USERPTR_ANONONLY, and the kernel then refuses every mapping of a file with
// EPERM. Wine keeps sections (and so the title's physical pages, every alias of them) in
// memfds, so vkd3d-proton's VK_EXT_external_memory_host import of a view fails, and vkd3d
// gives the heap memory of its own without a word: the card reads zeros there. Without the
// flag the kernel pins and mirrors the shmem pages like anonymous ones (HMM, MMU notifiers),
// and every view of the section sees what the card writes. Only that one command of that
// one ioctl is changed; everything else goes through untouched.
//
// Build: cc -O2 -shared -fPIC -o libvictory_userptr_shim.so userptr_shim.c
// Use:   LD_PRELOAD=/path/libvictory_userptr_shim.so (port-linux.sh: VICTORY_LINUX_USERPTR_SHIM=1)
#define _GNU_SOURCE
#include <asm/ioctl.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <time.h>

#ifndef MADV_COLLAPSE
#define MADV_COLLAPSE 25
#endif

#define DRM_IOCTL_BASE 'd'
#define DRM_COMMAND_BASE 0x40
#define DRM_AMDGPU_GEM_USERPTR 0x11
#define AMDGPU_GEM_USERPTR_ANONONLY (1u << 1)
#define AMDGPU_GEM_USERPTR_REGISTER (1u << 3)

struct userptr { uint64_t addr, size; uint32_t flags, handle; };

// Where the shim's lines go: VICTORY_USERPTR_SHIM_LOG_FILE, or stderr.
static FILE *log_out(void) {
    static FILE *out;
    if (!out) {
        const char *f = getenv("VICTORY_USERPTR_SHIM_LOG_FILE");
        out = f ? fopen(f, "a") : NULL;
        if (!out) out = stderr;
        setvbuf(out, NULL, _IOLBF, 0);
    }
    return out;
}

// With VICTORY_USERPTR_SHIM_THP=1: the range is made of 2 MiB pages where it can be
// (MADV_HUGEPAGE, then MADV_COLLAPSE for what is already there). The kernel walks every page
// of a userptr buffer again at every submission that lists it (hmm_range_fault); measured
// on 186 MB: 2.4 ms in 4 KiB pages, 0.9 ms in 2 MiB pages, for anonymous and shmem memory
// alike. The bytes stay as they are. Where the kernel refuses (not aligned, a uffd-wp'd
// range, no memory) nothing changes.
static void huge(uint64_t at, uint64_t len) {
    static int on = -1;
    if (on < 0) {
        const char *v = getenv("VICTORY_USERPTR_SHIM_THP");
        on = v && v[0] == '1';
    }
    if (!on) return;
    uint64_t lo = (at + (2u << 20) - 1) & ~((uint64_t)(2u << 20) - 1), hi = (at + len) & ~((uint64_t)(2u << 20) - 1);
    if (hi <= lo) return;
    struct timespec t0, t1;
    clock_gettime(CLOCK_MONOTONIC, &t0);
    int a = madvise((void *)lo, hi - lo, MADV_HUGEPAGE);
    int b = madvise((void *)lo, hi - lo, MADV_COLLAPSE);
    int err = errno;
    clock_gettime(CLOCK_MONOTONIC, &t1);
    if (getenv("VICTORY_USERPTR_SHIM_LOG"))
        fprintf(log_out(), "victory userptr shim: 2 MiB pages for %#llx+%#llx: hugepage %d, collapse %d (errno %d), %.1f ms\n",
                (unsigned long long)lo, (unsigned long long)(hi - lo), a, b, b ? err : 0,
                (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6);
}

// libdrm's own drmCommandWriteRead, done here: the drivers are opened with RTLD_LOCAL, so
// dlsym(RTLD_NEXT) cannot find libdrm's from a preloaded library, and every command failed.
int drmCommandWriteRead(int fd, unsigned long index, void *data, unsigned long size) {
    static int told, every = -1;
    if (every < 0) {
        const char *v = getenv("VICTORY_USERPTR_SHIM_LOG");
        every = v && v[0] == '2';
    }
    int userptr = 0;
    uint64_t at = 0, len = 0;
    if (index == DRM_AMDGPU_GEM_USERPTR && size == sizeof(struct userptr)) {
        userptr = 1;
        struct userptr *u = data;
        at = u->addr, len = u->size;
        huge(at, len);
        // Only libdrm's userptr shape (REGISTER set): another driver's command 0x11 differs.
        if ((u->flags & AMDGPU_GEM_USERPTR_REGISTER) && (u->flags & AMDGPU_GEM_USERPTR_ANONONLY)) {
            u->flags &= ~AMDGPU_GEM_USERPTR_ANONONLY;
            if (!told && getenv("VICTORY_USERPTR_SHIM_LOG")) {
                told = 1;
                fprintf(stderr, "victory userptr shim: ANONONLY cleared (first at %#llx+%#llx)\n",
                        (unsigned long long)u->addr, (unsigned long long)u->size);
            }
        }
    }
    unsigned long request = _IOC(_IOC_READ | _IOC_WRITE, DRM_IOCTL_BASE, DRM_COMMAND_BASE + index, size);
    int ret;
    do {
        ret = ioctl(fd, request, data);
    } while (ret == -1 && (errno == EINTR || errno == EAGAIN));
    int result = ret ? -errno : 0;
    if (userptr && every)
        fprintf(log_out(), "victory userptr shim: %#llx+%#llx -> %d\n", (unsigned long long)at, (unsigned long long)len, result);
    return result;
}
