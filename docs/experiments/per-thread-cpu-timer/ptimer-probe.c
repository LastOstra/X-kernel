// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

/* Guest smoke probe: Linux per-thread POSIX CPU timers (CPUCLOCK_PERTHREAD).
 *
 * The discriminating case: a `timer_create` on a self-thread CPU clock must be
 * driven by that thread's OWN cpu time, never the thread-group accumulator. A
 * worker thread arms a per-thread PROF timer and then blocks consuming no CPU;
 * while the main thread burns far more CPU than the interval, the worker's
 * timer must NOT fire (a group-scoped implementation would fire it). Only when
 * the worker itself runs on-CPU past its interval does the timer mature. This
 * mirrors Linux `check_thread_timers` sampling `task_struct.posix_cputimers`
 * versus `check_process_timers` sampling `signal_struct.posix_cputimers`. */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

/* Linux make_process_cpuclock(~pid<<3 | clock) plus the CPUCLOCK_PERTHREAD bit
 * (4); kind bits CPUCLOCK_CLOCK_MASK (3): PROF 0, VIRT 1, SCHED 2. */
static clockid_t mk_cpuclock(unsigned int target, int which, int per_thread)
{
    return (clockid_t)(((~(int)target) << 3) | (which | (per_thread ? 4 : 0)));
}
/* Self-thread clocks (target 0 => task_pid(current)). */
#define T_PROF  mk_cpuclock(0, 0, 1) /* -4 */
#define T_VIRT  mk_cpuclock(0, 1, 1) /* -3 */
#define T_SCHED mk_cpuclock(0, 2, 1) /* -2 */
/* A per-thread clock naming a sibling TID this thread cannot own: rejected. */
#define T_FOREIGN mk_cpuclock(400000, 0, 1)

static volatile long sink;
static int rtmin; /* set to SIGRTMIN in main: glibc SIGRTMIN is not a constant */

static long long ns_of(const struct timespec *ts)
{
    return (long long)ts->tv_sec * 1000000000LL + ts->tv_nsec;
}

/* Burn roughly `wall_ms` of wall time entirely in user mode (user CPU only). */
static void spin_user_ms(long long wall_ms)
{
    struct timespec a, b;
    long long acc = 0;

    clock_gettime(CLOCK_MONOTONIC, &a);
    for (;;) {
        for (int i = 0; i < 20000; i++)
            acc += i * (sink + 1);
        sink = acc;
        clock_gettime(CLOCK_MONOTONIC, &b);
        if ((ns_of(&b) - ns_of(&a)) / 1000000 >= wall_ms)
            break;
    }
}

/* Block SIGRTMIN and arm a self-thread POSIX timer on `clock` for `interval_ms`.
 * Returns the created id via *id; the caller spins or waits then drains. */
static int arm_thread_timer(clockid_t clock, long long interval_ms, timer_t *id)
{
    struct sigevent sev;
    struct itimerspec its = {
        .it_interval = { 0, 0 },
        .it_value = { 0, interval_ms * 1000000LL },
    };

    memset(&sev, 0, sizeof(sev));
    sev.sigev_notify = SIGEV_SIGNAL;
    sev.sigev_signo = rtmin;
    if (timer_create(clock, &sev, id) != 0)
        return errno;
    if (timer_settime(*id, 0, &its, NULL) != 0) {
        int e = errno;
        timer_delete(*id);
        return e;
    }
    return 0;
}

/* One-shot self-thread timer that runs in the same thread that created it:
 * create + arm, spin in user mode past the interval, expect SIGRTMIN. */
static int self_thread_timer_fires(clockid_t clock, long long interval_ms,
                                   long long spin_ms)
{
    sigset_t set;
    timer_t id;
    struct timespec tmo;
    int err, r, fail;

    sigemptyset(&set);
    sigaddset(&set, rtmin);
    pthread_sigmask(SIG_BLOCK, &set, NULL);
    err = arm_thread_timer(clock, interval_ms, &id);
    if (err) {
        printf("PTIMER %ld create errno=%d FAIL\n", (long)clock, err);
        return 1;
    }
    spin_user_ms(spin_ms);
    tmo = (struct timespec){ .tv_sec = 1, .tv_nsec = 0 };
    r = sigtimedwait(&set, NULL, &tmo);
    fail = r != rtmin;
    printf("PTIMER clk=%ld fired=%d %s\n", (long)clock, r == rtmin,
           fail ? "FAIL" : "PASS");
    timer_delete(id);
    return fail;
}

/* The partition proof. A worker thread arms a self-thread PROF timer then
 * blocks; the main thread burns CPU well past the interval. A correct
 * per-thread timer does NOT mature (worker consumed ~no CPU); a group-scoped
 * one wrongly would. Then the worker runs on-CPU and its own timer matures. */
struct worker_arg {
    timer_t id;
    int armed;
    int fired_early;
    int fired_own;
};

static void *worker(void *p)
{
    struct worker_arg *w = p;
    sigset_t set;
    struct timespec tmo;

    sigemptyset(&set);
    sigaddset(&set, rtmin);
    pthread_sigmask(SIG_BLOCK, &set, NULL);
    if (arm_thread_timer(T_PROF, 150, &w->id) != 0) {
        w->armed = -1;
        return NULL;
    }
    w->armed = 1;
    /* Wait for the main thread's burn to finish (signalled via fired_early
     * sentinel set by main), consuming no CPU in the meantime. */
    tmo = (struct timespec){ .tv_sec = 1, .tv_nsec = 0 };
    while (!w->fired_early)
        usleep(20 * 1000);
    /* The sibling burned CPU; our own thread clock must not have. */
    w->fired_early = sigtimedwait(&set, NULL, &(struct timespec){ 0, 0 }) == rtmin;
    /* Now burn our OWN CPU past the interval and confirm maturity. */
    spin_user_ms(400);
    w->fired_own = sigtimedwait(&set, NULL, &tmo) == rtmin;
    timer_delete(w->id);
    return NULL;
}

int main(void)
{
    struct sigevent sev;
    timer_t id;
    int fails = 0;

    rtmin = SIGRTMIN;
    signal(rtmin, SIG_IGN); /* keep the default disposition inert; we drain. */

    /* 1. Self-thread PROF/VIRT/SCHED timers are accepted and fire on their own
     * thread's CPU time. */
    fails += self_thread_timer_fires(T_PROF, 50, 400);
    fails += self_thread_timer_fires(T_VIRT, 50, 400);
    fails += self_thread_timer_fires(T_SCHED, 50, 400);

    /* 2. A per-thread clock naming a foreign TID stays rejected (no remote
     * thread sampling); a bogus tid must not be the caller's. */
    memset(&sev, 0, sizeof(sev));
    sev.sigev_notify = SIGEV_SIGNAL;
    sev.sigev_signo = rtmin;
    if (timer_create(T_FOREIGN, &sev, &id) == 0) {
        printf("PTIMER foreign-thread accepted FAIL\n");
        timer_delete(id);
        fails++;
    } else {
        printf("PTIMER foreign-thread errno=%d PASS\n", errno);
    }

    /* 3. Partition proof: worker self-thread timer ignores a sibling's burn. */
    {
        pthread_t th;
        struct worker_arg w;

        memset(&w, 0, sizeof(w));
        pthread_create(&th, NULL, worker, &w);
        if (w.armed != 1) {
            /* race-free enough for a smoke probe: brief poll for armed. */
            for (int i = 0; i < 500 && w.armed == 0; i++)
                usleep(5 * 1000);
        }
        /* Burn on the main thread far past the worker's 150ms interval while
         * the worker idles; then release it so it can report whether its own
         * self-thread timer matured on a sibling's CPU (it must not). */
        spin_user_ms(600);
        w.fired_early = 1; /* release the worker's idle wait */
        pthread_join(th, NULL);
        if (w.armed != 1) {
            printf("PTIMER partition worker-unarmed(%d) FAIL\n", w.armed);
            fails++;
        } else if (w.fired_early) {
            printf("PTIMER partition fired-on-sibling FAIL\n");
            fails++;
        } else if (!w.fired_own) {
            printf("PTIMER partition not-fired-on-self FAIL\n");
            fails++;
        } else {
            printf("PTIMER partition sibling-no-fire self-fire PASS\n");
        }
    }

    printf("PTIMER %s\n", fails ? "FAIL" : "PASS");
    return fails != 0;
}
