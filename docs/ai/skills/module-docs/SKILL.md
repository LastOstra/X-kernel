# Module Docs

Use this skill when an AI agent needs to create,
update, or review module documentation for an X-Kernel crate.

This skill is the canonical workflow for generating module docs.
It covers the crate-local Markdown documents
and the rustdoc content that must stay in sync with code.

## Goal

Produce documentation that is:

- colocated with the crate being documented;
- derived from the current code and APIs,
  not from generic template filler;
- aligned with the shared module-doc skill and existing module-doc style;
- reviewable together with the code change that introduced the behavior.

## Output Layout

Each documented crate should keep its docs under the crate directory:

```text
<crate>/
├── src/
├── Cargo.toml
└── docs/
    ├── requirements.md
    ├── design.md
    └── security.md
```

Example:

```text
util/klazy/
├── src/
├── Cargo.toml
└── docs/
    ├── requirements.md
    ├── design.md
    └── security.md
```

## Source Material

When generating module docs,
use these sources in priority order:

1. the current crate source code;
2. existing crate docs under `<crate>/docs/`;
3. repository-local examples such as `util/klazy/docs/`;
4. this shared skill as the canonical structure and review workflow.

Do not write module docs by copying generic structure verbatim
without first extracting the actual design from the code.

## Document Split

The four lanes, their canonical section names, record fields, identifier scheme,
grading signals and cross-lane ownership rules are normative in
[`docs/ai/review/module-docs/README.md`](../../review/module-docs/README.md).
This skill only shows how to write the documents; it does not define a second set of
section names. Where the two disagree, the standard wins.

### `docs/requirements.md`

Use `requirements.md` for what callers need and what counts as satisfied,
independently of any implementation. Each requirement must pass three questions:
observable outcome, verifiable distinction from a violation, no prescribed
internal mechanism. Source code is not a source of requirements; historical and
comparison evidence stays out of normative clauses.
Section names, grading and the full judgment criteria are normative in
[CG-051](../../../code-guidelines/CG-051-crate-requirements-doc.md).

### `docs/design.md`

Use `design.md` for:

- role in the dependency graph: which subsystems call it and which it calls;
- architecture and component relationships;
- execution-context and calling constraints;
- state machines;
- algorithms and critical flows;
- concurrency model;
- design decisions and tradeoffs;
- resource lifecycle and drop behavior.

### `docs/security.md`

Use `security.md` for:

- trust boundaries;
- external attack surfaces and input boundaries;
- unsafe code inventory;
- memory-safety invariants;
- thread-safety conditions;
- threat analysis;
- FMEA;
- failure handling;
- privacy analysis;
- known limitations;
- audit checklist.

### rustdoc in `src/`

Keep API-level documentation in rustdoc instead of duplicating it
in `docs/design.md` or `docs/security.md`.

Rustdoc should carry:

- public API semantics;
- parameter and return-value explanation;
- error behavior;
- panic behavior;
- `# Safety` requirements for unsafe APIs;
- examples for core public APIs where practical.

## Required Rustdoc Coverage

Section names follow RFC 1574 as core/std actually use them: `Examples`, `Safety`,
`Panics`, `Errors`, `Aborts`, `Notes`, `Performance`, `Platform-specific behavior`.
Measured over `library/core/src`, `library/std/src` and `library/alloc/src`:
`Examples` 3809, `Safety` 708, `Panics` 480, `Errors` 170, `Notes` 12, `Performance` 11,
`Aborts` 5, `Arguments` 5, `Returns` 0, `Undefined Behavior` 0. Do not add
`# Arguments`, `# Returns` or `# Undefined Behavior` sections: argument and return
contracts are prose, and UB statements belong inside `# Safety`.

Coverage expected in code comments rather than repeated in crate-local Markdown:

- crate-level public API overview;
- public functions and methods;
- public types, traits, and modules;
- unsafe usage contracts;
- panic and error behavior.

For important public APIs, rustdoc is expected to include:

- a one-line summary in the third-person singular present ("Returns …", not "Return …");
- prose for non-trivial parameter and return contracts, with each mentioned item linked
  by an intra-doc link;
- `# Errors` when the item returns `Result`;
- `# Panics` with the exact trigger condition, and the post-panic state for stateful APIs;
- `# Safety` on every `unsafe fn` and `unsafe trait`, opened with one of the standard
  contracts ("Behavior is undefined if any of the following conditions are violated:",
  "When calling this method, you have to ensure that …");
- `# Examples` for the entry-point APIs; use `no_run` or `ignore (reason)` when the
  kernel cannot run it, and `?` with a hidden `# fn main()` instead of top-level `unwrap`;
- a thread-safety statement on every shared type: either a `## Thread Safety` block or a
  note on the `unsafe impl Send`/`Sync` giving the condition and the reason;
- performance claims hedged as "In the current implementation, …".

Every `unsafe` block still needs a `// SAFETY:` comment: that comment is the discharge of
the contract, while `# Safety` is the contract itself. See CG-016 and CG-026.

## `design.md` Structure

Use the canonical section list and order from the standard
(`Positioning`, `Scope`, `Architecture`, `Execution Context and Calling Constraints`,
`State Machines`, `Critical Flows`, `Concurrency Model`, `Resource Lifecycle`,
`Design Decisions`, `Limitations`, `Revision History`). Delete a section that does not
apply instead of leaving an empty heading.

Section guidance:

- `Positioning`: state only dependency facts: which subsystems call it and which it
  calls, plus one line referencing `docs/requirements.md`. Motivation belongs in the
  requirements document.
- `Scope`: list the source files this design covers, so that every piece of code can be
  located in the architecture.
- `Architecture`: static decomposition with a diagram that has a legend and at least
  three sentences of prose; a black-box table per component (purpose, key interfaces by
  name, code location).
- `Execution Context and Calling Constraints`: state where the module may run and what
  execution assumptions callers must satisfy. For kernel crates this must explicitly
  consider: whether the API may run in interrupt context; whether it is valid during
  early boot; whether it needs a current process thread or only an execution path;
  whether it may sleep or block; whether it is reentrant; whether it depends on
  CPU-local state, platform initialization, memory mappings or scheduler availability.
- `State Machines`: keep only when the module truly has state transitions; a
  state × event → result table plus the prose invariants.
- `Critical Flows`: 2-5 scenarios that matter, in order. Must include a start-up or
  stop scenario and an error or exception scenario.
- `Concurrency Model`: locks, atomics and their ordering rationale, reentrancy rules and
  hot-path tradeoffs.
- `Resource Lifecycle`: ownership chain, drop behavior, and stop/join ordering when it
  is not obvious from the types alone.
- `Design Decisions`: one `D-nn` record per load-bearing choice, using the field schema
  in the standard. This is the only lane allowed to carry solution-side "why not X"
  reasoning, and its `Context` must name the `SR-nn` or `AR-nn` it serves.
- `Limitations`: what this design deliberately does not provide at runtime, with the
  reason. Caller-facing non-promises belong to `requirements.md` `Non-Goals`; reference
  them, do not restate them.

If the module has no unsafe code and no concurrency, merge `Concurrency Model` into
`Architecture` rather than inventing content.

## `security.md` Structure

Use the canonical section list from the standard (`Document Control`, `Scope and Trust
Boundaries`, `Protected Assets`, `Attack Surface Inventory`, `Unsafe Inventory`, `Threat
Register`, `Failure Mode and Effects Analysis`, `Failure Handling`, `Privacy and Limits`,
`Verification Map and Sign-off`).

Section guidance:

- `Document Control`: date, whether this is an initial or a triggered re-assessment and
  what triggered it, plus one overall risk statement.
- `Scope and Trust Boundaries`: name each boundary `B-nn` by the change of control it
  represents, not by directory.
- `Attack Surface Inventory`: the public API × boundary matrix. It is an inventory:
  every public `unsafe fn`, every `unsafe impl Send`/`Sync`, and every externally
  supplied pointer crosses a named boundary and appears here.
- `Unsafe Inventory`: one entry per unsafe site with real invariants, the why-sound
  argument, and the guards that enforce it. If the module has no unsafe code, shorten or
  delete this section instead of fabricating content.
- `Threat Register`: concrete threats derived from boundaries, each as a record with the
  fields in the standard. Reference boundaries and assets by ID.
- `Failure Mode and Effects Analysis`: operational failure modes only. Malicious threats
  stay in the threat register; the two tables share asset IDs and never merge rows.
- `Failure Handling`: `Result`, panic, poisoning, retry or recovery behavior.
- `Privacy and Limits`: state explicitly when the module does not process user data, and
  list what is assumed but not guaranteed.
- `Verification Map and Sign-off`: threat ID → test name or `review-only` record →
  status → accepting owner and re-review date.

For kernel crates, `Scope and Trust Boundaries` must check whether the module interacts
with: user memory or user-provided pointers; MMIO or PIO registers; DMA buffers or
device-owned memory; FFI, inline assembly or architecture-specific raw interfaces;
bootloader, firmware, device tree or ACPI metadata; device input, interrupts or hardware
status; file system, network, IPC or other externally sourced data. A relevant boundary
is recorded as a boundary definition here; this section alone is not the threat analysis.

For the mitigation field of a threat record: first describe the controls already
implemented in code or design; if controls are incomplete, add the recommended
hardening measure and the residual risk; when a risk is intentionally accepted, record
the accepting role and the re-review date. Avoid phrases such as "add more validation"
that name no real control.

## Unsafe Traceability

Unsafe documentation must be traceable back to code.

For each important unsafe path,
record at least:

- function or method name;
- source file path;
- line number when practical;
- invariant being relied on;
- why the code is safe under that invariant;
- which safe entry points or guards enforce the invariant.

If multiple unsafe blocks participate in one safety story,
group them only when the shared invariant is explicit.

## Table Formats

Threat records are field lists, one block per threat, so long values stay readable:

```markdown
**T-01 — <short noun-phrase title>**
- Threat event: A <actor> … by <means> … causing <harm>  (category: Tampering)
- Asset / boundary: A-01 / B-05
- Threat source: trusted-kernel-caller
- Trigger: <concrete state or call sequence>
- Impact: High — <what breaks>
- Likelihood: Low | n/a (enforced by invariant I-02)
- Mitigation: <control + `src/file.rs:symbol`>
- Verification: `<module>::tests::<name>` | review-only: <who, when, why>
- Status: Mitigated | Needs investigation | Open | Accepted with rationale | Not applicable
- Acceptance: <residual risk, accepting role, re-review date> — required when status is
  accepted or not applicable
```

An optional index table may follow for scanning:
`| ID | Threat event | Category | Impact | Status | Verification |`.

Impact guide: `Critical` UB or security breach; `High` memory corruption, privilege
escalation; `Medium` panic, service unavailability, inconsistent state; `Low` performance
degradation, lost logs, degraded functionality.

FMEA is a table, because the columns are short:

```markdown
| ID | Item / function | Failure mode | Cause | Local effect | Final effect | Severity | Detection | Handling | Verification |
|----|-----------------|--------------|-------|--------------|--------------|----------|-----------|----------|--------------|
| F-01 | ... | ... | ... | ... | ... | 1-4 | ... | ... | ... |
```

Severity guide: `1` fatal, `2` serious, `3` moderate, `4` minor.

## Generation Workflow

When generating module docs for an existing crate:

1. Read the crate entry points in `src/lib.rs` or `src/mod.rs`.
2. Identify the key exported types, state, and cross-file structure.
3. Inspect the main implementation files,
   especially unsafe, concurrent, or stateful paths.
4. Extract execution-context constraints from the code paths and callers.
5. Draft `docs/design.md` from the actual architecture.
6. Identify external boundaries, unsafe paths,
   invariants, and failure modes.
7. Draft `docs/security.md`
   from those real boundaries and constraints.
8. Update rustdoc for the public APIs touched by the documented behavior.
9. Re-read the docs against the code
   to remove any unsupported claims or template leftovers.

When generating docs for a new crate:

1. Create `<crate>/docs/` if missing.
2. Add `design.md` first.
3. Add `security.md` once safety boundaries and failure behavior are clear.
4. Keep rustdoc in lockstep with the initial public API.

## Doc Update Triggers

When a code change touches an already documented crate,
explicitly check whether the docs need to change.

Documentation updates are usually required when the patch changes:

- public API behavior, contracts, or error semantics;
- crate architecture, file layout, or the role of major types;
- execution-context or caller obligations;
- state machines, lifecycle, cleanup, or drop behavior;
- `unsafe` paths, safety invariants, or thread-safety conditions;
- external input boundaries, trust assumptions, or threat analysis;
- failure modes, recovery behavior, or known limitations.

Update targets:

- `docs/requirements.md` for added or changed caller needs, observable criteria,
  non-goals and performance-target statements;
- `docs/design.md` for architecture, execution context,
  state, flow, concurrency, and lifecycle changes;
- `docs/security.md` for trust boundaries, unsafe inventory,
  invariants, threats, FMEA, or failure-management changes;
- rustdoc for public API contract changes.

## Writing Rules

- Write from code facts, not from guessed architecture.
- Prefer concrete names from the module over generic placeholders.
- Replace every template placeholder before finishing.
- Use ASCII diagrams when they materially improve comprehension.
- Explain why a design exists, not just what files exist.
- State caller obligations and execution assumptions explicitly.
- Treat hardware, firmware, user memory,
  and external input as first-class documentation inputs.
- Keep the Markdown focused on module-level design;
  do not duplicate line-by-line API docs from rustdoc.
- If a section does not apply, delete it.
- If a template statement is no longer true for the code, rewrite it.

## Review Checklist

Before considering the docs complete, verify:

- the four lanes exist at the grade the standard computes for the crate;
- no requirement statement names an internal type, lock or algorithm;
- no claim appears in two lanes without one of them referencing the other;
- `docs/design.md` matches the current file layout and major types.
- execution-context constraints match the actual callers and runtime model.
- `docs/security.md` matches the current unsafe and failure behavior.
- external boundaries and input sources are identified where relevant.
- rustdoc covers the public APIs introduced or changed by the module.
- no placeholder text such as `[模块名]` remains.
- diagrams have legends and adjacent prose, and section names match the standard;
- accepted `D-nn` decisions were not edited in place but superseded by a new record;
- every threat record has a status from the fixed vocabulary, and every accepted or
  not-applicable one names an accepting owner and re-review date.
- design claims are consistent with current code,
  atomics, locks, state transitions, and drop behavior.
- important unsafe paths are traceable from the doc back to code locations.

## When To Say "无"

For sections that are genuinely not applicable:

- use brief explicit statements such as `无`
  only when the section is required for review context;
- otherwise delete the section entirely.

Examples:

- no state machine;
- no user-data handling;
- no redundant design;
- no overload-control design;
- no human-factor design.

## Related Repository Files

- `docs/ai/review/module-docs/README.md` — the normative four-lane standard
- `docs/ai/review/module-docs/{requirements,design,security,rustdoc}-doc-checks.tsv`
  — executable checkpoints (QR / DD / SD / RD)
- `util/klazy/docs/design.md`
- `util/klazy/docs/security.md`
