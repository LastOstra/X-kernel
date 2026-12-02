---
id: CG-050-core-query-naming
level: MUST
paths: ["drivers/**/*.rs"]
checks:
  - backend: dylint
    lint: [core_query_naming, core_query_naming_advisory]
---

# CG-050-core-query-naming: Name core query APIs by what they return

- **Rule**: New public query functions/methods under `drivers/` MUST NOT use
  the retired `_snapshot` suffix (hard gate, Deny). Name point-in-time
  collections of **strong owners** (`Arc`/`KBox`/`Box`/`NonNull` elements)
  `live_<plural>` (R1), and point-in-time collections of **plain records**
  `<plural>_records` (R2). Single-handle lookups keep their `get_`/`find_`
  prefixes (R4, unchanged). Names containing `snapshot` in any other
  position draw an advisory (Warn) — the suffix-only deny must not become
  an escape hatch for `snapshot_*` prefixes.
- **Scope**: `pub` free functions, `pub` methods of `pub` types, and `pub`
  trait methods of `pub` traits under any `drivers/` path component;
  `cfg(test)`/`cfg(unittest)` items and `ut-tests/` files are exempt.
- **Why**: One semantic family ("take the current live set") repeatedly grew
  new spellings (`*_snapshot` reached 218 occurrences across 36 files) and
  the name says nothing about ownership or freshness. `live_*` promises
  strong owners the caller must keep alive; `*_records` promises inert
  copies safe to hold. Review cannot scale to catch this; the gate does.
- **Advisory scope (v1)**: the R1/R2 advisories only fire on names that
  already contain the `snapshot` token — generalizing them to every
  collection-returning query is deferred to the ticket that upgrades R1 to
  Deny. A `pub fn list_active_devices()` is not policed in v1.
- **Visibility (v1)**: the gate reads the syntactic `pub` — a `pub fn`
  inside a private module is still checked. Acceptable for v1 (such
  functions are usually re-export candidates); a reachability-aware
  refinement can ride the R1 upgrade ticket.
- **Advisory layer**: R1/R2 are Warn, not Deny — the "plain value record"
  half of R2 is not statically decidable, and a noisy deny teaches people
  to ignore the lint. Upgrading R1 to Deny (its strong-owner detection is
  decidable for recognized shapes) is a follow-up ticket once the baseline
  drains. `Rc` is deliberately absent from the strong-owner list: it does
  not exist in the kernel domain.
- **Baseline**: existing stock lives in
  [CG-050-baseline.txt](CG-050-baseline.txt) (keys
  `crate::path::Type::method`, sorted, machine-generated). Baseline entries
  are exempt from BOTH the deny and the advisory; the M3-② rename ticket
  drains the file entry by entry. Stale entries fail regeneration parity:
  `make cg050-baseline` exits non-zero when a fresh dump differs from the
  committed file (the parity check is not wired into a blocking gate yet —
  run it after renames).
- **How to check**: `make dylint` (hard gate) and `make dylint_test` (UI
  fixtures). Regenerate the baseline after intentional renames with
  `make cg050-baseline` (lint-side dump: `CG050_EMIT_BASELINE=1`, the only
  generator — it shares the exact detection code with the gate, so the
  baseline can never drift from what the lint sees). `--fix` is
  intentionally not offered: renames touch call sites across crates and are
  not machine-safe.
- **Counter-example**:

```rust,ignore
// drivers/base/kdevice/src/registry.rs
pub fn device_snapshot() -> Vec<Arc<DeviceObject>> { ... }
```

Denied: retired suffix; the strong-owner return also tells you the name
should have been `live_device_objects`.

- **Example**:

```rust,ignore
pub fn live_device_objects() -> Vec<Arc<DeviceObject>> { ... }   // R1
pub fn device_records() -> Vec<DeviceRecord> { ... }             // R2
pub fn find_device(id: DeviceId) -> Option<DeviceHandle> { ... } // R4
```
