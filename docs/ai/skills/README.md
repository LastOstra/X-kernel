# Shared AI Skills

This directory contains tool-neutral skills
for AI agents working in the X-Kernel repository.

Goals:

- Keep reusable project guidance in one place.
- Avoid duplicating the same instructions across `.claude/`, `.codex/`,
  `.agents/`, or future tool-specific directories.
- Make it easy for both humans and AI tools
  to discover the canonical workflow documents.

Conventions:

- Each skill lives in its own directory.
- Each skill entry file is named `SKILL.md` and starts with YAML frontmatter
  holding `name` (equal to the directory name) and `description` (what the
  skill does and when to use it). Tools load only these two fields until the
  skill is used.
- `.agents/skills` and `.claude/skills` at the repository root are symlinks
  to this directory, so Codex, Claude Code, and other Agent Skills tools
  discover the skills without reading this index.
- Skills should describe when they apply,
  the assumptions they rely on,
  and the exact commands or checks to run.
- Tool-specific directories may add thin adapters or pointers,
  but the canonical content should stay here.

Current skills:

- `build-workflow/`:
  baseline project configuration, build, run, clippy, and formatting flow.
- `module-docs/`:
  module documentation generation flow for per-crate `design.md`,
  `security.md`, and required rustdoc coverage.
- `code-guidelines/`:
  executable coding and code-review conventions for Rust kernel code,
  backed by the rule registry in `docs/code-guidelines/`.
- `test-harness/`:
  external Starry Test Harness workflow for guest regression cases,
  suite registration, execution, result inspection, and syscall-focused
  test design constraints.
- `problem-diagnosis/`:
  first-pass issue classification and localization workflow for build,
  boot, panic, hang, regression, and performance problems.
- `performance-analysis/`:
  performance investigation workflow (workloads, baselines, reporting);
  `lock_stat` is under `references/lock-stat.md`; scheduler (schbench /
  EEVDF / IRQ / affinity) is under `references/scheduler/`.
- `linux-mm-design-knowledge/`:
  Linux MM semantic knowledge base used by X-Kernel memory design work,
  covering address space (mm struct), VMA, mmap, page faults, anonymous
  memory, file-backed mmap, COW, brk, madvise, msync, and mlock.
- `xkernel-mm-design-workflow/`:
  multi-agent design-first workflow for X-Kernel memory subsystem topics,
  coordinating Linux semantic analysis, X-Kernel adaptation, arbiter review,
  and implementation task splitting without code generation.
- `pr-ci-review/`:
  Gitee PR lifecycle, Jenkins CI status, and AI review via xreview (status,
  requesting a review, responding to findings).

## Ownership and changes

Agent-facing docs are `AGENTS.md`, `docs/ai/`, and `docs/code-guidelines/`.
Their owners are listed in `.gitee/CODEOWNERS`, and Gitee requests their
review on pull requests that touch these paths.

- When a change alters a command, path, or workflow, update the docs that
  describe it in the same pull request.
- When unrelated work shows that `AGENTS.md` or a shared skill is wrong,
  stale, or missing a rule, do not edit it as a side effect. Propose the change
  in the pull request description; an owner decides whether to adopt it.
- Write commands through their `make` targets instead of repeating toolchain
  versions or other pins that the Makefile and CI own.
- `make check_agent_docs` checks that paths, links, skill frontmatter, and
  documented `make` targets still resolve, and warns when a crate
  `docs/design.md` exceeds the size budget in the module-docs skill. CI runs
  the same check.
- Keep one-off reports and audits outside `docs/ai/`; agents treat everything
  under it as current guidance.
