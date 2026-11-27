# per-thread POSIX CPU timers: end-to-end regression

This standalone C probe drives Linux `CPUCLOCK_PERTHREAD` POSIX timers through
the real `timer_create`/`timer_settime` ABI and asserts that a self-thread CPU
timer is matured by **that thread's own** CPU time and is partitioned from the
thread-group (process) accumulator. It exists because the in-kernel unit tests
cover the `clock_target` partitioning, the per-thread gate publication, and the
threshold math, but not the full chain from a `SIGEV_SIGNAL` delivery to bytes a
second thread observes on a blocked `sigtimedwait`.

## Build and run

```sh
mkdir -p target/experiments/per-thread-cpu-timer
aarch64-linux-musl-gcc -std=c11 -O2 -Wall -Wextra -Werror -static -no-pie \
  docs/experiments/per-thread-cpu-timer/ptimer-probe.c \
  -o target/experiments/per-thread-cpu-timer/ptimer-probe
```

(`aarch64-linux-gnu-gcc -static` works too where the musl wrapper is absent.)

Copy the static binary into an AArch64 guest and run it there:

```sh
./ptimer-probe
```

It exits 0 when every check passes, prints one `PTIMER ... PASS`/`FAIL` line
per step plus a final `PTIMER PASS`/`FAIL`.

## Clock encodings

The probe builds negative FD-style CPU clock ids the way Linux does —
`make_process_cpuclock(target, clock) = (~target << 3) | clock`, with the
`CPUCLOCK_PERTHREAD` bit (4) OR'd into the kind field for a thread target.
Kind bits (`CPUCLOCK_CLOCK_MASK`, 3): PROF 0, VIRT 1, SCHED 2.

| Macro | Value | Meaning |
| --- | --- | --- |
| `T_PROF` | -4 | self-thread PROF clock (`make_thread_cpuclock(0, 0)`) |
| `T_VIRT` | -3 | self-thread VIRT clock |
| `T_SCHED` | -2 | self-thread SCHED clock |
| `T_FOREIGN` | ~400000<<3 \| 4 | per-thread clock naming a TID the caller cannot own |

## Checks

| Check | Expectation |
| --- | --- |
| `clk=-4 fired` | A self-thread PROF timer, armed then spun in user mode on the same thread, delivers `SIGRTMIN` |
| `clk=-3 fired` | Same for self-thread VIRT (user CPU matures it) |
| `clk=-2 fired` | Same for self-thread SCHED |
| `foreign-thread errno=` | A per-thread clock naming a foreign TID is rejected (`timer_create` fails, e.g. `EINVAL`/`EOVERFLOW`) — no remote thread sampling |
| `partition sibling-no-fire self-fire` | A worker arms a self-thread PROF timer then idles while the **main** thread burns CPU well past the interval: the worker's timer must NOT mature on a sibling's clock; it matures only once the worker itself runs on-CPU past the interval |

The partition check is the discriminating one: a group-scoped implementation
(that fired per-thread timers off `signal_struct.posix_cputimers`) would wrongly
mature the worker's idle timer during the main thread's burn and report
`partition fired-on-sibling FAIL`.

## Relation to the kernel

Mirrors `kernel/time/posix-cpu-timers.c`: `check_thread_timers` samples
`task_struct.posix_cputimers` (the thread's own raw utime/stime plus committed
`se.sum_exec_runtime`), while `check_process_timers` samples
`signal_struct.posix_cputimers`. A thread clock has no running accumulator, so
it is sampled lock-free every tick — matching the `Thread` fastpath gate added
in this change.
