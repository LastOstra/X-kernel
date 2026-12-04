// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

/* Guest smoke probe: the CPU clock kinds (PROF/VIRT/SCHED) through
 * clock_gettime + timer_create on FD-encoded self-process clocks. */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* Self clocks of each kind: the kind sits in the low bits, the per-thread bit
 * above it, and the inverted target above both. Zero target, process scope. */
#define P_PROF  (-8)
#define P_VIRT  (-7)
#define P_SCHED (-6)
#define T_PROF  (-4)
#define T_SCHED (-2)
/* The PROF encoding aimed at PID 123457: a foreign target. */
#define FOREIGN (-987664)

static volatile long sink;

static long long ns_of(const struct timespec *ts)
{
    return (long long)ts->tv_sec * 1000000000LL + ts->tv_nsec;
}

/* Burn roughly `wall_ms` of wall time entirely in user mode. */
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

static long long getres_ns(int clock)
{
    struct timespec ts;

    if (clock_getres(clock, &ts) != 0 || ts.tv_sec != 0)
        return -1;
    return ts.tv_nsec;
}

/* Arm a one-shot POSIX timer on `clock`, spin in user mode, and wait for
 * SIGALRM. Returns 0 when the timer fired within the spin window. */
static int cpu_timer_fires(int clock, long long interval_ms, long long spin_ms)
{
    struct itimerspec its = {
        .it_interval = { 0, 0 },
        .it_value = { 0, interval_ms * 1000000LL },
    };
    struct sigevent sev;
    sigset_t set;
    struct timespec wa, wb, tmo;
    timer_t id;

    memset(&sev, 0, sizeof(sev));
    sev.sigev_notify = SIGEV_SIGNAL;
    sev.sigev_signo = SIGALRM;
    if (timer_create(clock, &sev, &id) != 0) {
        printf("CPUCLOCK create errno=%d FAIL\n", errno);
        return 1;
    }
    sigemptyset(&set);
    sigaddset(&set, SIGALRM);
    sigprocmask(SIG_BLOCK, &set, NULL);
    if (timer_settime(id, 0, &its, NULL) != 0) {
        printf("CPUCLOCK settime errno=%d FAIL\n", errno);
        timer_delete(id);
        return 1;
    }
    clock_gettime(CLOCK_MONOTONIC, &wa);
    spin_user_ms(spin_ms);
    clock_gettime(CLOCK_MONOTONIC, &wb);
    tmo = (struct timespec){ .tv_sec = 1, .tv_nsec = 0 };
    int r = sigtimedwait(&set, NULL, &tmo);
    long long el = (ns_of(&wb) - ns_of(&wa)) / 1000000;
    int fail = r != SIGALRM;
    printf("CPUCLOCK t%d-fired elapsed=%lldms %s\n", clock, el,
           fail ? "FAIL" : "PASS");
    sigprocmask(SIG_UNBLOCK, &set, NULL);
    timer_delete(id);
    return fail;
}

/* The busy columns of /proc/stat: user + system, in USER_HZ ticks. */
static int read_busy(unsigned long long *busy)
{
    unsigned long long user, nice, system, idle;
    FILE *f = fopen("/proc/stat", "r");
    int ok;

    if (!f)
        return -1;
    ok = fscanf(f, "cpu %llu %llu %llu %llu", &user, &nice, &system, &idle) == 4;
    fclose(f);
    if (!ok)
        return -1;
    *busy = user + system;
    return 0;
}

int main(void)
{
    struct timespec p0, v0, s0, t0, tp0, p1, v1, s1, t1, tp1;
    int fails = 0;

    /* 1. All five self-process/self-thread encodings read; the resolution
     *    follows the kind alone: SCHED reports 1 ns, PROF/VIRT report the tick
     *    period. */
    if (clock_gettime(P_PROF, &p0) | clock_gettime(P_VIRT, &v0)
        | clock_gettime(P_SCHED, &s0) | clock_gettime(T_SCHED, &t0)
        | clock_gettime(T_PROF, &tp0)) {
        printf("CPUCLOCK reads errno=%d FAIL\n", errno);
        return 1;
    }
    {
        long long rs = getres_ns(P_SCHED), rts = getres_ns(T_SCHED);
        long long rp = getres_ns(P_PROF), rv = getres_ns(P_VIRT);
        long long rtp = getres_ns(T_PROF);
        if (rs == 1 && rts == 1 && rp > 1 && rp == rv && rv == rtp)
            printf("CPUCLOCK getres sched=%lldns prof/virt=%lldns PASS\n", rs, rp);
        else {
            printf("CPUCLOCK getres sched=%lld/%lld prof=%lld virt=%lld tprof=%lld FAIL\n",
                   rs, rts, rp, rv, rtp);
            fails++;
        }
    }
    if (ns_of(&p0) < ns_of(&v0)) {
        printf("CPUCLOCK prof<virt FAIL\n");
        fails++;
    }

    /* 2. A pure user spin advances VIRT and PROF alike (PROF >= VIRT with a
     * tiny system remainder), SCHED tracks the runtime, and the thread
     * clocks follow the same task. */
    spin_user_ms(250);
    clock_gettime(P_PROF, &p1);
    clock_gettime(P_VIRT, &v1);
    clock_gettime(P_SCHED, &s1);
    clock_gettime(T_SCHED, &t1);
    clock_gettime(T_PROF, &tp1);
    long long dv = ns_of(&v1) - ns_of(&v0);
    long long dp = ns_of(&p1) - ns_of(&p0);
    long long ds = ns_of(&s1) - ns_of(&s0);
    long long dt = ns_of(&t1) - ns_of(&t0);
    if (dv < 150 * 1000000LL || dp < dv || ds <= 0 || dt <= 0) {
        printf("CPUCLOCK spin dv=%lld dp=%lld ds=%lld dt=%lld FAIL\n",
               dv, dp, ds, dt);
        fails++;
    } else {
        printf("CPUCLOCK spin dv=%lld dp=%lld st=%lld PASS\n",
               dv, dp, dp - dv);
    }
    if (ns_of(&tp1) - ns_of(&tp0) < dv - 50 * 1000000LL) {
        printf("CPUCLOCK threadprof FAIL\n");
        fails++;
    }

    /* 3. POSIX VIRT and PROF timers expire on user CPU time alone. */
    fails += cpu_timer_fires(P_VIRT, 50, 400);
    fails += cpu_timer_fires(P_PROF, 50, 400);

    /* 4. A foreign-PID clock stays rejected (its target does not resolve),
     *    while the calling thread's own thread clock is a valid timer target:
     *    record which of the two the running kernel actually does. */
    {
        struct sigevent sev;
        timer_t id;
        int err;

        memset(&sev, 0, sizeof(sev));
        sev.sigev_notify = SIGEV_SIGNAL;
        sev.sigev_signo = SIGALRM;
        if (timer_create(T_SCHED, &sev, &id) == 0) {
            printf("CPUCLOCK thread-timer created\n");
            timer_delete(id);
        } else {
            printf("CPUCLOCK thread-timer rejected errno=%d\n", errno);
        }

        err = 0;
        if (timer_create(FOREIGN, &sev, &id) == 0) {
            timer_delete(id);
        } else {
            err = errno;
        }
        if (err == EINVAL) {
            printf("CPUCLOCK foreign-timer errno=%d PASS\n", err);
        } else if (err) {
            printf("CPUCLOCK foreign-timer errno=%d FAIL\n", err);
            fails++;
        } else {
            printf("CPUCLOCK foreign-timer accepted FAIL\n");
            fails++;
        }
    }

    /* 5. The named process clock keeps its SCHED semantics at tick
     * granularity (a running delta may sit between reads). */
    {
        struct timespec a, b;
        clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &a);
        clock_gettime(P_SCHED, &b);
        long long d = ns_of(&b) - ns_of(&a);
        if (d < 0)
            d = -d;
        if (d < 10 * 1000000LL)
            printf("CPUCLOCK named-eq delta=%lld PASS\n", d);
        else
            printf("CPUCLOCK named-eq delta=%lld FAIL\n", d);
        if (d >= 10 * 1000000LL)
            fails++;
    }

    /* 6. The busy columns are charged where time is consumed, so neither a
     *    child that exited without being waited for nor reaping it afterwards
     *    may take the ticks it earned out of the system total. */
    {
        unsigned long long before = 0, zombied = 0, reaped = 0;
        int ok = read_busy(&before) == 0;
        pid_t kid = ok ? fork() : -1;

        if (kid == 0) {
            spin_user_ms(300);
            _exit(0);
        }
        ok = kid > 0;
        if (ok) {
            /* Nothing waits here: the child exits as a zombie, so its thread
             * group leaves the /proc process walk while its ledger is still
             * its own. */
            sleep(2);
            ok = read_busy(&zombied) == 0;
            waitpid(kid, NULL, 0);
            ok = ok && read_busy(&reaped) == 0;
        }
        if (!ok) {
            printf("CPUCLOCK busy child=%ld FAIL\n", (long)kid);
            fails++;
        } else if (zombied < before || reaped < zombied) {
            printf("CPUCLOCK busy before=%llu zombie=%llu reaped=%llu FAIL\n",
                   before, zombied, reaped);
            fails++;
        } else if (zombied < before + 25) {
            /* ~300 ms of user time is ~30 ticks; it has to show up. */
            printf("CPUCLOCK busy child-missing before=%llu zombie=%llu FAIL\n",
                   before, zombied);
            fails++;
        } else {
            printf("CPUCLOCK busy before=%llu zombie=%llu reaped=%llu PASS\n",
                   before, zombied, reaped);
        }
    }

    printf("CPUCLOCK %s\n", fails ? "FAIL" : "PASS");
    return fails != 0;
}
