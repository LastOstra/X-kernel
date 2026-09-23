# Scheduler trace observations

`sched_switch` records outgoing/incoming task IDs, the outgoing `TaskState`
(1 running, 2 ready, 3 blocked, 4 exited), and the event's monotonic `ts_ns`.
`sched_wakeup` records the newly ready task and its monotonic `ts_ns`.
Consumers use the embedded timestamp: the third-party text formatter's outer
CPU and timestamp describe the reader. A global stream cannot currently be
split into per-CPU streams using those outer fields.

The trace ring retains 4096 events in a pre-reserved bounded VecDeque.
Insertion/eviction is O(1); snapshot output uses linear iteration, avoiding
repeated front removal of thousands of records in the measurement path. `/proc/tracing/trace` captures a stable,
read-only snapshot per open; `/proc/tracing/snapshot_abi` advertises version 1.
Continuous single-CPU observers verify overlapping snapshots and switch-chain
continuity. The formatted entries-written header is not a cumulative loss
counter. Lack of overlap means the observer cannot claim complete coverage.
