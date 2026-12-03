---
id: CG-051-crate-requirements-doc
level: MUST
paths:
  - "**/docs/requirements.md"
  - "**/docs/design.md"
  - "**/docs/security.md"
  - "docs/ai/review/module-docs/**"
  - "docs/ai/skills/module-docs/**"
checks:
  - backend: ai
---

# CG-051-crate-requirements-doc: Each crate keeps four separate document lanes

- **Rule**: Every documented crate MUST keep a crate-local `docs/requirements.md` that
  states what callers need and what counts as satisfied, independently of any
  implementation, and MUST keep motivation out of `docs/design.md`. Each of the four
  lanes (`requirements.md`, `design.md`, `security.md`, rustdoc) answers only its own
  question, every claim has exactly one authoritative home, and cross-lane references
  point one way: design and security reference requirement IDs, never the reverse.
  This rule exists to make the missing-document case visible during code review; the
  content judgment belongs to the document-review checkpoints, not to this file.
- **Scope**: New crates and new public capability surfaces; added or changed
  requirement, design or security documents; changes to the module-doc skill or to
  the checkpoint tables that move content between lanes. Documentation-only wording
  changes are in scope even when no code changes.
- **Why**: Without a design-independent requirement document, reviewers and
  downstream AI agents can only infer intent from code, which makes duplicated
  mechanisms the path of least resistance and makes requirement drift invisible.
  When the same claim lives in two documents, both copies are treated as authoritative
  and they diverge as soon as one is edited.
- **Required standard**: Section names, record fields, identifier scheme
  (`IR/AR/SR`, `D`, `A/B/I/T/F`), the S/M/L grading signals, update triggers and the
  lane-ownership table are normative in
  [`docs/ai/review/module-docs/README.md`](../ai/review/module-docs/README.md).
  Executable judgment criteria are the checkpoint tables in the same directory:
  `QR-*` for requirements, `DD-*` for design, `SD-*` for security, `RD-*` for rustdoc.
  Do not restate those tables here.
- **How to check**:
  1. Determine whether the change adds a crate or a public capability surface. If so,
     verify the four lanes exist at the grade the standard computes, and that a
     missing `docs/requirements.md` is reported rather than excused.
  2. Verify `docs/design.md` opens with dependency facts and references the
     requirements document instead of arguing why the service exists.
  3. Report a claim that appears in two lanes as a single-home violation, naming both
     locations and the lane that owns it.
  4. Do not judge clause quality, section wording or record fields from this file:
     route that to the checkpoint tables, which run under `docreview`.
- **Exceptions**: Crates with no public capability of their own (pure re-export shims,
  build helpers, test-only crates) may omit the documents. A crate may stay at grade S
  until its first unsafe or concurrency site is added. Where a subsystem document
  already carries a lane, the crate file may be a pointer to it, provided the pointer
  resolves inside the same crate directory.
- **Counter-example**: `docs/design.md` starts with a "Background" section explaining
  that without this service each subsystem would maintain its own thread pool, while
  `docs/requirements.md` states the same argument as the reason a requirement exists.
  Two copies, one claim: the next design change edits only one of them.
- **Example**: `docs/design.md` opens with a dependency-fact paragraph and one line
  referencing `docs/requirements.md`; the motivation lives only as the `Source` of the
  interest requirements.
