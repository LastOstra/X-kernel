# Vsock Contract Security And Reliability

## Trust Model

The contract crate trusts callers to obey buffer ownership rules and trusts
drivers to fill protocol headers correctly. It validates buffer geometry and
frame lengths at the API boundary. It does not trust an upper layer to stay
within advertised credit; each transport must cap submitted payloads again.

## TX Buffer Safety

`VsockTxBuf` accesses pool storage through `get_slice()` and `get_slice_mut()`.

**Invariants:**

- A slot is owned by exactly one `VsockTxBuf` between allocation and drop.
- The pool backing `Vec<u8>` is allocated once and never resized.
- `hdr_len + payload_len` never exceeds `buf_len`.
- All slice starts and lengths are checked against the owned slot.
- `&mut self` is required for mutable slice access.

**Mitigation:** Setters validate the combined frame length before mutating
metadata. Slice construction uses the validated lengths and the stable pool base
pointer captured from `Vec::as_mut_ptr()` while the storage is uniquely owned in
the pool constructor, so writes never go through a pointer derived from a shared
`Vec` reference. Dropping a buffer returns its offset to the pool exactly once.

## Progress Notifier Trust Boundary

The progress notifier crosses the hard IRQ trust boundary: once installed, a
transport may call `notify_progress()` from interrupt context at any time.

**Invariants:**

- A notifier implementation must only schedule task-context work. It must not
  sleep, allocate, call back into `VsockDevice`, or acquire sleepable manager or
  connection locks. A buggy notifier that sleeps in IRQ context stalls or
  corrupts the interrupt path; the contract documents this but cannot police it.
- `set_event_notifier(Some(_))` / `set_event_notifier(None)` run in sleepable
  task context without device locks held, so replacement cannot deadlock against
  an in-flight IRQ callback. After `None` returns, the transport guarantees the
  old notifier is never invoked again; implementations must drop the last strong
  reference before returning.
- The notification is advisory only. A consumer must re-poll and use
  check -> register -> recheck to close the registration race; relying on a
  notification alone can lose a wakeup.
- The default `set_event_notifier` returns `DriverError::Unsupported`. Consumers
  must only enter an event-only wait after installation succeeds, so a
  polling-only driver can never silently hang a consumer that is waiting for a
  wake that will never come.

## Failure Modes

| Failure | Effect | Mitigation |
| --- | --- | --- |
| Pool allocation fails | Driver initialization fails | `try_reserve_exact` maps failure to `DriverError::NoMemory`. |
| Pool exhausted | No TX buffer available | `alloc_buf()` returns `None`; drivers map this to `WouldBlock`. |
| Frame length overflow | Invalid buffer access | Header/payload setters return `DriverError::InvalidInput`. |
| Caller drops an unsent buffer | Slot returns to the pool | The driver free list may observe a temporary capacity loss; callers must submit or explicitly return allocated buffers. |
| Peer credit is exhausted | No data can be submitted | `VsockDevice::request_credit()` asks the peer for an update; the manager waits for capacity. |
| Notifier sleeps or allocates in IRQ context | Interrupt path stalls or corrupts state | Contract documents task-context-only scheduling; driver tests must cover the IRQ-safe path. |
| Consumer waits event-only on a polling-only driver | Consumer hangs | `Unsupported` default forces the consumer to keep polling. |
| Notification lost or coalesced | Consumer sleeps past an event | Consumer re-polls after wake and closes the race with check -> register -> recheck. |
