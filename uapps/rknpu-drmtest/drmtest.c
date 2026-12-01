/*
 * drmtest.c — RK3588 NPU userspace-ABI acceptance test.
 *
 *     ~ # /bin/drmtest
 *
 * What it proves: the DRM-shaped surface the vendor runtime talks to is
 * complete and behaves — the node is discoverable the way `librknnrt`
 * discovers it, the DRM core subset answers, and the whole buffer path works
 * end to end (dma-heap -> dma-buf -> PRIME -> handle -> synthetic mmap offset
 * -> mmap).
 *
 * What it does NOT prove: that a job computes the right answer. `MEM_*` and
 * `PRIME` never touch the NPU — they wrap dma-bufs — so every one of them is
 * exercisable on a machine with no NPU at all. Only SUBMIT needs silicon, and
 * on QEMU the correct result is a refusal.
 *
 * The node is found by scanning, not by assuming `card0`: the card index comes
 * from a pool shared with display cards, and a machine with a virtual GPU puts
 * the NPU at `card1`. This is also what `librknnrt` does — it opens
 * `/dev/dri/card0` through `card15` and identifies each by driver name.
 *
 * The structs and ioctl numbers below are written out by hand because
 * userspace cannot include the kernel headers. _IOC encodes sizeof into the
 * request code, so a wrong struct size is not a misaligned argument — it is a
 * *different ioctl number*, and the kernel answers with a loud error instead
 * of reading the wrong bytes. The static assertions below are what keep this
 * copy and `drivers/devices/rknpu/src/abi.rs` in step.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

/* ── DRM core, the subset the runtime uses ─────────────────────────────── */
struct drm_version {
    int32_t version_major, version_minor, version_patchlevel;
    size_t name_len;
    char *name;
    size_t date_len;
    char *date;
    size_t desc_len;
    char *desc;
};
struct drm_gem_flink {
    uint32_t handle;
    uint32_t name;
};
struct drm_prime_handle {
    uint32_t handle;
    uint32_t flags;
    int32_t fd;
};
struct drm_set_version {
    int32_t drm_di_major, drm_di_minor;
    int32_t drm_dd_major, drm_dd_minor;
};

#define DRM_IOCTL_VERSION            _IOWR('d', 0x00, struct drm_version)
#define DRM_IOCTL_GET_MAGIC          _IOR('d', 0x02, uint32_t)
#define DRM_IOCTL_SET_MASTER         _IO('d', 0x1e)
#define DRM_IOCTL_DROP_MASTER        _IO('d', 0x1f)
#define DRM_IOCTL_AGP_ACQUIRE        _IO('d', 0x30)
#define DRM_IOCTL_GEM_FLINK          _IOWR('d', 0x0a, struct drm_gem_flink)
#define DRM_IOCTL_PRIME_HANDLE_TO_FD _IOWR('d', 0x2d, struct drm_prime_handle)
#define DRM_IOCTL_PRIME_FD_TO_HANDLE _IOWR('d', 0x2e, struct drm_prime_handle)
#define DRM_IOCTL_SET_VERSION        _IOWR('d', 0x07, struct drm_set_version)

/* DRM prime export flags. */
#define DRM_CLOEXEC 02000000u
#define DRM_RDWR    2u

_Static_assert(sizeof(struct drm_version) == 64, "drm_version must be 64 bytes");
_Static_assert(sizeof(struct drm_prime_handle) == 12, "prime_handle must be 12");
_Static_assert(sizeof(struct drm_set_version) == 16, "drm_set_version must be 16");
_Static_assert(DRM_IOCTL_VERSION == 0xc0406400U, "not the measured request code");
_Static_assert(DRM_IOCTL_PRIME_FD_TO_HANDLE == 0xc00c642eU, "not the measured code");

/* ── The six the NPU driver owns ───────────────────────────────────────── */
struct rknpu_subcore_task {
    uint32_t task_start, task_number;
};
struct rknpu_submit {
    uint32_t flags, timeout, task_start, task_number, task_counter;
    int32_t priority;
    uint64_t task_obj_addr;
    uint32_t iommu_domain_id, reserved;
    uint64_t task_base_addr;
    int64_t hw_elapse_time;
    uint32_t core_mask;
    int32_t fence_fd;
    struct rknpu_subcore_task subcore_task[5];
};
struct rknpu_mem_create {
    uint32_t handle, flags;
    uint64_t size, obj_addr, dma_addr, sram_size;
    int32_t iommu_domain_id;
    uint32_t core_mask;
};
struct rknpu_mem_map {
    uint32_t handle, reserved;
    uint64_t offset;
};
struct rknpu_mem_destroy {
    uint32_t handle, reserved;
    uint64_t obj_addr;
};
struct rknpu_mem_sync {
    uint32_t flags, reserved;
    uint64_t obj_addr, offset, size;
};
struct rknpu_action {
    uint32_t flags, value;
};

#define RKNPU_ACTION      0x00
#define RKNPU_SUBMIT      0x01
#define RKNPU_MEM_CREATE  0x02
#define RKNPU_MEM_MAP     0x03
#define RKNPU_MEM_DESTROY 0x04
#define RKNPU_MEM_SYNC    0x05

#define DRM_IOCTL_RKNPU_ACTION \
    _IOWR('d', 0x40 + RKNPU_ACTION, struct rknpu_action)
#define DRM_IOCTL_RKNPU_SUBMIT \
    _IOWR('d', 0x40 + RKNPU_SUBMIT, struct rknpu_submit)
#define DRM_IOCTL_RKNPU_MEM_CREATE \
    _IOWR('d', 0x40 + RKNPU_MEM_CREATE, struct rknpu_mem_create)
#define DRM_IOCTL_RKNPU_MEM_MAP \
    _IOWR('d', 0x40 + RKNPU_MEM_MAP, struct rknpu_mem_map)
#define DRM_IOCTL_RKNPU_MEM_DESTROY \
    _IOWR('d', 0x40 + RKNPU_MEM_DESTROY, struct rknpu_mem_destroy)
#define DRM_IOCTL_RKNPU_MEM_SYNC \
    _IOWR('d', 0x40 + RKNPU_MEM_SYNC, struct rknpu_mem_sync)

_Static_assert(sizeof(struct rknpu_submit) == 104, "submit must be 104 bytes");
_Static_assert(sizeof(struct rknpu_mem_create) == 48, "mem_create must be 48");
_Static_assert(sizeof(struct rknpu_mem_sync) == 32, "mem_sync must be 32");
_Static_assert(DRM_IOCTL_RKNPU_SUBMIT == 0xc0686441U, "not the measured code");
_Static_assert(DRM_IOCTL_RKNPU_MEM_CREATE == 0xc0306442U, "not the measured code");

#define RKNPU_GET_IOMMU_EN         18
#define RKNPU_MEM_NON_CONTIGUOUS   (1U << 0)
#define RKNPU_MEM_SYNC_TO_DEVICE   (1U << 0)
#define RKNPU_MEM_SYNC_FROM_DEVICE (1U << 1)

/* ── dma-heap ──────────────────────────────────────────────────────────── */
struct dma_heap_allocation_data {
    uint64_t len;
    uint32_t fd;
    uint32_t fd_flags;
    uint64_t heap_flags;
};
#define DMA_HEAP_IOCTL_ALLOC _IOWR('H', 0, struct dma_heap_allocation_data)

/* ── Results ───────────────────────────────────────────────────────────── */
static int g_pass, g_fail;

static void ok(const char *what)
{
    printf("  [ok]   %s\n", what);
    g_pass++;
}

static void bad(const char *what, const char *why)
{
    printf("  [FAIL] %s -- %s\n", what, why);
    g_fail++;
}

/* The driver name `librknnrt` matches on, and therefore the one this test
 * matches on too. A card that answers anything else is not an NPU. */
#define RKNPU_DRIVER_NAME "rknpu"

/*
 * Find the NPU card by opening each `/dev/dri/cardN` and asking its name.
 *
 * Returns the fd, or -1 with `errno` left from the last attempt.
 */
static int open_npu_card(void)
{
    for (int i = 0; i < 16; i++) {
        char path[32];
        snprintf(path, sizeof(path), "/dev/dri/card%d", i);
        int fd = open(path, O_RDWR);
        if (fd < 0)
            continue;

        char name[64] = { 0 };
        struct drm_version v;
        memset(&v, 0, sizeof(v));
        v.name = name;
        v.name_len = sizeof(name);
        if (ioctl(fd, DRM_IOCTL_VERSION, &v) == 0 &&
            strcmp(name, RKNPU_DRIVER_NAME) == 0) {
            printf("found the NPU at %s (fd=%d)\n", path, fd);
            return fd;
        }
        /* Some other card -- a display, most likely. */
        close(fd);
    }
    return -1;
}

int main(void)
{
    printf("=== rknpu drmtest: userspace ABI ===\n\n");

    int drm = open_npu_card();
    if (drm < 0) {
        printf("[FAIL] no /dev/dri/cardN reports driver name \"%s\"\n",
               RKNPU_DRIVER_NAME);
        printf("       (scanned card0..card15; last errno: %s)\n",
               strerror(errno));
        return 1;
    }
    ok("a card node reports the driver name the runtime matches on");

    /* ── DRM core ──────────────────────────────────────────────────────── */
    printf("\n-- DRM core --\n");
    {
        /* Two-phase: this call also proves the query phase, because the
         * buffers above are non-null. A caller that got zero length here
         * would hand a null buffer to strstr. */
        char name[64] = { 0 }, date[64] = { 0 }, desc[128] = { 0 };
        struct drm_version v;
        memset(&v, 0, sizeof(v));
        v.name = name;
        v.name_len = sizeof(name);
        v.date = date;
        v.date_len = sizeof(date);
        v.desc = desc;
        v.desc_len = sizeof(desc);
        if (ioctl(drm, DRM_IOCTL_VERSION, &v) == 0) {
            printf("  driver: %s %d.%d.%d (%s, %s)\n", name, v.version_major,
                   v.version_minor, v.version_patchlevel, date, desc);
            /* Linux reports strlen, not strlen+1; the zeroed tail is a
             * userspace buffer, so this only catches the length contract. */
            if (v.name_len == strlen(RKNPU_DRIVER_NAME))
                ok("VERSION reports strlen(name), without the NUL");
            else
                bad("VERSION name_len", "not strlen(name)");
        } else {
            bad("DRM_IOCTL_VERSION", strerror(errno));
        }

        /* Query phase and short-buffer behaviour: a buffer of exactly
         * strlen bytes is legal; the kernel must truncate and report the
         * full length, not fail with EINVAL. */
        memset(&v, 0, sizeof(v));
        v.name = NULL;
        v.name_len = 0;
        if (ioctl(drm, DRM_IOCTL_VERSION, &v) == 0 &&
            v.name_len == strlen(RKNPU_DRIVER_NAME))
            ok("VERSION query phase reports strlen(name)");
        else
            bad("VERSION query phase", "wrong length");

        char short_name[5];
        memset(short_name, 0x7f, sizeof(short_name));
        memset(&v, 0, sizeof(v));
        v.name = short_name;
        v.name_len = sizeof(short_name);
        if (ioctl(drm, DRM_IOCTL_VERSION, &v) == 0 &&
            v.name_len == strlen(RKNPU_DRIVER_NAME) &&
            memcmp(short_name, RKNPU_DRIVER_NAME, sizeof(short_name)) == 0)
            ok("VERSION truncates into a strlen-sized buffer");
        else
            bad("VERSION short buffer", "not the Linux truncation contract");

        struct drm_set_version sv;
        memset(&sv, 0, sizeof(sv));
        sv.drm_di_major = 1;
        sv.drm_di_minor = 0;
        if (ioctl(drm, DRM_IOCTL_SET_VERSION, &sv) == 0 &&
            sv.drm_di_major == 1 && sv.drm_di_minor == 4 &&
            sv.drm_dd_major == 1 && sv.drm_dd_minor == 0)
            ok("SET_VERSION reports interface 1.4 for a 1.0 request");
        else
            bad("SET_VERSION valid", "wrong interface/driver version");

        memset(&sv, 0, sizeof(sv));
        sv.drm_di_major = 1;
        sv.drm_di_minor = 5;
        if (ioctl(drm, DRM_IOCTL_SET_VERSION, &sv) < 0 && errno == EINVAL)
            ok("SET_VERSION rejects an out-of-range interface");
        else
            bad("SET_VERSION invalid", "should have been -EINVAL");

        memset(&sv, 0, sizeof(sv));
        sv.drm_di_major = -1;
        if (ioctl(drm, DRM_IOCTL_SET_VERSION, &sv) == 0 &&
            sv.drm_di_major == 1 && sv.drm_di_minor == 4)
            ok("SET_VERSION query reports interface 1.4");
        else
            bad("SET_VERSION query", "wrong interface version");

        uint32_t magic = 0;
        if (ioctl(drm, DRM_IOCTL_GET_MAGIC, &magic) == 0)
            ok("GET_MAGIC");
        else
            bad("GET_MAGIC", strerror(errno));

        if (ioctl(drm, DRM_IOCTL_SET_MASTER) == 0 &&
            ioctl(drm, DRM_IOCTL_DROP_MASTER) == 0)
            ok("SET_MASTER / DROP_MASTER answer success");
        else
            bad("SET_MASTER / DROP_MASTER", strerror(errno));

        /* AGP is genuinely not there, and the runtime reads the refusal as
         * "not an AGP-era device". A no-op here would tell it something
         * false. */
        if (ioctl(drm, DRM_IOCTL_AGP_ACQUIRE) < 0 && errno == EINVAL)
            ok("AGP_ACQUIRE is refused with -EINVAL");
        else
            bad("AGP_ACQUIRE", "should have been refused with -EINVAL");
    }

    /* ── ACTION ────────────────────────────────────────────────────────── */
    printf("\n-- RKNPU ACTION --\n");
    {
        struct rknpu_action a = { .flags = RKNPU_GET_IOMMU_EN, .value = 0xdead };
        if (ioctl(drm, DRM_IOCTL_RKNPU_ACTION, &a) == 0 && a.value == 0)
            ok("GET_IOMMU_EN answers 0 (no IOMMU: the runtime picks contiguous memory)");
        else
            bad("GET_IOMMU_EN", "should have answered 0");
    }

    /* ── dma-buf -> handle -> dma-buf ──────────────────────────────────── */
    printf("\n-- PRIME round trip (the runtime's main path) --\n");
    {
        int heap = open("/dev/dma_heap/cma", O_RDWR);
        if (heap < 0) {
            bad("open(/dev/dma_heap/cma)", strerror(errno));
        } else {
            struct dma_heap_allocation_data ha;
            memset(&ha, 0, sizeof(ha));
            ha.len = 4096;
            /* The round trip maps this fd writable, so the descriptor must
             * carry write access; fd_flags is the descriptor's access mode. */
            ha.fd_flags = O_RDWR;
            if (ioctl(heap, DMA_HEAP_IOCTL_ALLOC, &ha) != 0) {
                bad("dma-heap alloc", strerror(errno));
            } else {
                int bfd = (int)ha.fd;

                struct drm_prime_handle p;
                memset(&p, 0, sizeof(p));
                p.fd = bfd;
                if (ioctl(drm, DRM_IOCTL_PRIME_FD_TO_HANDLE, &p) != 0) {
                    bad("PRIME_FD_TO_HANDLE", strerror(errno));
                } else {
                    uint32_t h = p.handle;
                    ok("PRIME_FD_TO_HANDLE");

                    /* Back out to a second descriptor. Both have to reach the
                     * same memory, or the round trip lost the buffer. */
                    struct drm_prime_handle q;
                    memset(&q, 0, sizeof(q));
                    q.handle = h;
                    if (ioctl(drm, DRM_IOCTL_PRIME_HANDLE_TO_FD, &q) != 0) {
                        bad("PRIME_HANDLE_TO_FD", strerror(errno));
                    } else {
                        int fdflags = fcntl(q.fd, F_GETFD);
                        if (fdflags >= 0 && (fdflags & FD_CLOEXEC) == 0)
                            ok("PRIME_HANDLE_TO_FD leaves FD_CLOEXEC clear for flags=0");
                        else
                            bad("PRIME flags=0", "unexpected FD_CLOEXEC");

                        struct drm_prime_handle badp;
                        memset(&badp, 0, sizeof(badp));
                        badp.handle = h;
                        badp.flags = 1u << 7;
                        if (ioctl(drm, DRM_IOCTL_PRIME_HANDLE_TO_FD, &badp) < 0 &&
                            errno == EINVAL)
                            ok("PRIME_HANDLE_TO_FD rejects unknown flags");
                        else
                            bad("PRIME unknown flags", "should have been -EINVAL");

                        struct drm_prime_handle cl;
                        memset(&cl, 0, sizeof(cl));
                        cl.handle = h;
                        cl.flags = DRM_CLOEXEC;
                        if (ioctl(drm, DRM_IOCTL_PRIME_HANDLE_TO_FD, &cl) == 0) {
                            int cflags = fcntl(cl.fd, F_GETFD);
                            if (cflags >= 0 && (cflags & FD_CLOEXEC) != 0)
                                ok("PRIME_HANDLE_TO_FD honors DRM_CLOEXEC");
                            else
                                bad("PRIME DRM_CLOEXEC", "FD_CLOEXEC not set");
                            close(cl.fd);
                        } else {
                            bad("PRIME DRM_CLOEXEC", strerror(errno));
                        }

                        uint8_t *m1 = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                                           MAP_SHARED, bfd, 0);
                        uint8_t *m2 = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                                           MAP_SHARED, q.fd, 0);
                        if (m1 == MAP_FAILED || m2 == MAP_FAILED) {
                            bad("round trip reaches one buffer", "mmap failed");
                        } else {
                            memset(m1, 0x5A, 4096);
                            if (m2[0] == 0x5A && m2[4095] == 0x5A)
                                ok("round trip reaches one buffer");
                            else
                                bad("round trip reaches one buffer",
                                    "the two mappings disagree");
                            munmap(m1, 4096);
                            munmap(m2, 4096);
                        }
                        close(q.fd);
                    }

                    /* A GEM name is a cross-process namespace and there is no
                     * second process to name this buffer for; inventing one
                     * would be a name that means nothing. Refused, loudly. */
                    struct drm_gem_flink f = { .handle = h };
                    if (ioctl(drm, DRM_IOCTL_GEM_FLINK, &f) < 0 && errno == EINVAL)
                        ok("GEM_FLINK is refused with -EINVAL (no fake names)");
                    else
                        bad("GEM_FLINK", "should have been refused");

                    struct rknpu_mem_destroy d = { .handle = h };
                    if (ioctl(drm, DRM_IOCTL_RKNPU_MEM_DESTROY, &d) == 0)
                        ok("MEM_DESTROY");
                    else
                        bad("MEM_DESTROY", strerror(errno));
                }
                close(bfd);
            }
            close(heap);
        }
    }

    /* ── MEM_CREATE / MEM_MAP ──────────────────────────────────────────── */
    printf("\n-- RKNPU MEM_CREATE / MEM_MAP --\n");
    {
        struct rknpu_mem_create m;
        memset(&m, 0, sizeof(m));
        /* Deliberately not page-aligned: Linux reports the page-rounded
         * allocation size back, not the requested byte count. */
        m.size = 8191;
        if (ioctl(drm, DRM_IOCTL_RKNPU_MEM_CREATE, &m) != 0) {
            bad("MEM_CREATE", strerror(errno));
        } else {
            printf("  handle=%u size=%llu obj=0x%llx dma=0x%llx\n", m.handle,
                   (unsigned long long)m.size,
                   (unsigned long long)m.obj_addr,
                   (unsigned long long)m.dma_addr);
            ok("MEM_CREATE");

            if (m.size == 8192)
                ok("MEM_CREATE reports the page-rounded size");
            else
                bad("MEM_CREATE size", "not page-rounded");

            if (m.dma_addr != 0)
                ok("MEM_CREATE reports a device address");
            else
                bad("MEM_CREATE device address", "dma_addr was 0");

            /* A buffer the device cannot address as one run is refused rather
             * than quietly handed back as several. */
            struct rknpu_mem_create nc;
            memset(&nc, 0, sizeof(nc));
            nc.size = 4096;
            nc.flags = RKNPU_MEM_NON_CONTIGUOUS;
            if (ioctl(drm, DRM_IOCTL_RKNPU_MEM_CREATE, &nc) < 0 && errno == EINVAL)
                ok("non-contiguous allocation is refused, not downgraded");
            else
                bad("non-contiguous allocation refused", "it succeeded");

            struct rknpu_mem_map mm = { .handle = m.handle };
            if (ioctl(drm, DRM_IOCTL_RKNPU_MEM_MAP, &mm) != 0) {
                bad("MEM_MAP", strerror(errno));
            } else {
                ok("MEM_MAP returns a synthetic offset");

                void *p = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_SHARED,
                               drm, (off_t)mm.offset);
                if (p == MAP_FAILED) {
                    bad("mmap at the synthetic offset", strerror(errno));
                } else {
                    uint8_t *b = p;
                    int good = 1;
                    for (int i = 0; i < 8192; i++)
                        b[i] = (uint8_t)(i * 3);
                    for (int i = 0; i < 8192; i++)
                        if (b[i] != (uint8_t)(i * 3))
                            good = 0;
                    if (good)
                        ok("the mapping is readable and writable");
                    else
                        bad("mapping read-back", "contents did not match");
                    munmap(p, 8192);
                }
            }

            struct rknpu_mem_sync sy;
            memset(&sy, 0, sizeof(sy));
            sy.obj_addr = m.obj_addr;
            sy.size = 8192;
            sy.flags = RKNPU_MEM_SYNC_TO_DEVICE | RKNPU_MEM_SYNC_FROM_DEVICE;
            if (ioctl(drm, DRM_IOCTL_RKNPU_MEM_SYNC, &sy) == 0)
                ok("MEM_SYNC");
            else
                bad("MEM_SYNC", strerror(errno));

            struct rknpu_mem_destroy d = { .handle = m.handle };
            ioctl(drm, DRM_IOCTL_RKNPU_MEM_DESTROY, &d);
        }
    }

    /* ── SUBMIT ────────────────────────────────────────────────────────── */
    /*
     * Deliberately does NOT send a real job.
     *
     * A submission with plausible-looking but meaningless descriptors would
     * be programmed into the cores, and a core that stalls cannot currently
     * be reset — there is no CRU reset provider in this kernel, so recovering
     * one means rebooting the board. A test is not worth that.
     *
     * Both requests below are refused *before* any register is written, which
     * still says the useful thing: whether an engine is attached at all.
     */
    printf("\n-- SUBMIT (refusals only; see the comment) --\n");
    {
        struct rknpu_mem_create m;
        memset(&m, 0, sizeof(m));
        m.size = 4096;
        if (ioctl(drm, DRM_IOCTL_RKNPU_MEM_CREATE, &m) != 0) {
            bad("SUBMIT setup", "MEM_CREATE failed");
        } else {
            struct rknpu_submit s;
            memset(&s, 0, sizeof(s));
            s.timeout = 100;
            s.task_obj_addr = m.obj_addr;

            /* No tasks named. The card refuses this before it asks about
             * hardware, so the answer distinguishes the two cases: a refusal
             * for the request means an engine is attached, and ENODEV means
             * none is. */
            s.task_number = 0;
            int rc = ioctl(drm, DRM_IOCTL_RKNPU_SUBMIT, &s);
            if (rc == 0)
                bad("SUBMIT with no tasks", "it succeeded");
            else if (errno == EINVAL)
                ok("SUBMIT with no tasks is refused -- an engine is attached");
            else if (errno == ENODEV)
                ok("SUBMIT answers -ENODEV -- no engine attached");
            else
                bad("SUBMIT with no tasks", strerror(errno));

            /* A slice that runs off the end of the buffer. The engine checks
             * every slice before it writes a single register, so this cannot
             * reach the hardware either. */
            memset(&s, 0, sizeof(s));
            s.timeout = 100;
            s.task_number = 1;
            s.task_obj_addr = m.obj_addr;
            s.subcore_task[0].task_start = 0;
            s.subcore_task[0].task_number = 4096; /* far past a 4 KiB buffer */
            rc = ioctl(drm, DRM_IOCTL_RKNPU_SUBMIT, &s);
            if (rc == 0)
                bad("SUBMIT with an out-of-range slice", "it succeeded");
            else if (errno == EINVAL || errno == ENODEV)
                ok("SUBMIT with an out-of-range slice is refused");
            else
                bad("SUBMIT with an out-of-range slice", strerror(errno));

            struct rknpu_mem_destroy d = { .handle = m.handle };
            ioctl(drm, DRM_IOCTL_RKNPU_MEM_DESTROY, &d);
        }
    }

    /* ── An unimplemented request ──────────────────────────────────────── */
    printf("\n-- unknown request --\n");
    {
        /* Recovered from the disassembly and never identified. Rejected, and
         * named in the kernel log -- that log is how the table gets completed. */
        if (ioctl(drm, 0xc0106418UL) < 0)
            ok("an unimplemented request is refused, and logged by the kernel");
        else
            bad("unimplemented request", "it succeeded");
    }

    close(drm);
    printf("\n=== %d passed, %d failed ===\n", g_pass, g_fail);
    return g_fail == 0 ? 0 : 1;
}
