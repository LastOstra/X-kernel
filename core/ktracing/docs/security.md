# Observation integrity

Scheduler trace callbacks run in non-sleepable context. The record ring and
command cache retain their existing bounded sizes and locking. Task state is
copied into the event while the scheduler owns the switch decision.

Trace readers receive an owned snapshot and cannot mutate the ring through it.
Every concurrently open snapshot retains its own bounded allocation until
close. Fairness consumers must detect overwritten records, verify clock and
single-CPU assumptions, and reject incomplete evidence rather than infer equal
service from a truncated trace.
