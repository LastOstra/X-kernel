#!/usr/bin/env python3
"""Deterministic module-document checks for X-Kernel crates.

Runs only the rules tagged `script` in ``rule-executors.tsv``.  Rules tagged
``ai`` stay with x-review, rules tagged ``clippy`` or ``rustdoc`` stay with the
compiler.  Pure standard library, exit code 1 on any MUST finding.

    python3 docs/ai/review/module-docs/check_docs.py --crate task/kworkng
    python3 docs/ai/review/module-docs/check_docs.py --all
    python3 docs/ai/review/module-docs/check_docs.py --audit-coverage
"""

from __future__ import annotations

import argparse
import csv
import os
import re
import sys
from dataclasses import dataclass
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent
# Overridable so `--self-test` can point the checker at a synthetic fixture crate.
REPO = Path(os.environ.get("XKERNEL_DOC_REPO") or SCRIPT.parents[3])
EXECUTORS = SCRIPT / "rule-executors.tsv"
CHECKS = {
    "QR": SCRIPT / "requirements-doc-checks.tsv",
    "DD": SCRIPT / "design-doc-checks.tsv",
    "SD": SCRIPT / "security-doc-checks.tsv",
    "RD": SCRIPT / "rustdoc-checks.tsv",
}
VALID_EXECUTORS = {"script", "ai", "clippy", "rustdoc"}


CANONICAL = {
    "QR": [
        "Status",
        "Purpose and Boundary",
        "Concepts",
        "Interest Requirements",
        "Analysis Requirements",
        "Specified Requirements",
        "Preconditions and Limitations",
        "Non-Goals",
        "Performance Targets",
        "Revision History",
    ],
    "DD": [
        "Positioning",
        "Scope",
        "Architecture",
        "Execution Context and Calling Constraints",
        "State Machines",
        "Critical Flows",
        "Concurrency Model",
        "Resource Lifecycle",
        "Design Decisions",
        "Limitations",
        "Revision History",
    ],
    "SD": [
        "Document Control",
        "Scope and Trust Boundaries",
        "Protected Assets",
        "Attack Surface Inventory",
        "Unsafe Inventory",
        "Threat Register",
        "Failure Mode and Effects Analysis",
        "Failure Handling",
        "Privacy and Limits",
        "Verification Map and Sign-off",
    ],
}
GRADE_S_QR = [
    "Status",
    "Purpose and Boundary",
    "Interest Requirements",
    "Analysis Requirements",
    "Non-Goals",
    "Revision History",
]
RUSTDOC_SECTIONS = {
    "Examples",
    "Safety",
    "Panics",
    "Errors",
    "Aborts",
    "Notes",
    "Performance",
    "Platform-specific behavior",
}
CJK = re.compile(r"[㐀-鿿぀-ヿ]")
# Owners that resolve outside the workspace: the Rust prelude plus the atomics and
# lock types this kernel reaches through kspin/ksync re-exports. Kept deliberately
# short -- `global_symbols()` already covers anything a crate imports or declares,
# so this list only has to hold names that appear nowhere in the tree.
PRELUDE = {
    "Option", "Result", "Self", "Some", "None", "Ok", "Err",
    "Arc", "Box", "String", "Vec", "Cow", "Pin", "Weak", "NonNull", "MaybeUninit",
    "Cell", "RefCell", "PhantomData", "PhantomPinned", "ManuallyDrop",
    "AtomicBool", "AtomicI32", "AtomicI64", "AtomicU32", "AtomicU64", "AtomicUsize",
    "NonZeroUsize", "Default", "Send", "Sync", "Sized", "Drop", "Fn", "FnMut",
    "FnOnce", "Iterator", "ExactSizeIterator", "std", "core", "alloc",
}
MANIFEST_KEYS = {
    "workspace", "dependencies", "dev-dependencies", "build-dependencies", "features",
    "package", "lib", "bin", "test", "bench", "profile", "target", "patch", "replace",
    "name", "version", "edition", "authors", "description", "license", "readme",
    "keywords", "categories", "repository", "default", "lints", "metadata",
}



# --------------------------------------------------------------------------
# findings
# --------------------------------------------------------------------------


@dataclass
class Finding:
    rule: str
    level: str
    path: Path
    line: int
    message: str

    def render(self) -> str:
        rel = self.path.relative_to(REPO) if self.path.is_absolute() else self.path
        return f"{self.rule} [{self.level}] {rel}:{self.line} {self.message}"


@dataclass
class Ctx:
    crate: Path
    grade: str
    levels: dict[str, str]
    findings: list[Finding]
    model: "CodeModel | None" = None
    changed: set[str] | None = None

    def add(self, rule: str, path: Path, line: int, message: str) -> None:
        if rule not in self.levels:
            return
        self.findings.append(Finding(rule, self.levels[rule], path, line, message))


# --------------------------------------------------------------------------
# crate discovery and grading
# --------------------------------------------------------------------------


def discover_crates() -> list[Path]:
    found = []
    for manifest in REPO.rglob("Cargo.toml"):
        if any(part in {"target", ".git", "vendor"} for part in manifest.parts):
            continue
        crate = manifest.parent
        if (crate / "src").is_dir() and crate != REPO:
            found.append(crate)
    return sorted(found)


def src_files(crate: Path) -> list[Path]:
    return sorted(p for p in (crate / "src").rglob("*.rs") if p.is_file())


def crate_files(crate: Path) -> list[Path]:
    """Every Rust file in the crate, including ut-tests/, tests/ and benches/."""
    out = []
    for path in crate.rglob("*.rs"):
        if "target" in path.parts or path.parent == crate:
            continue
        out.append(path)
    return sorted(out)


def load_lock_sites(crate: Path) -> set[str]:
    """Names of synchronization primitives the crate actually uses."""
    pat = re.compile(
        r"\b(SpinNoIrq|SpinRaw|SpinLock|SpinNoPreempt|RawMutex|RawRwLock"
        r"|Mutex|RwLock|Atomic[A-Z][A-Za-z]+)\s*<"
    )
    hits: set[str] = set()
    for path in src_files(crate):
        try:
            text = path.read_text(encoding="utf-8")
        except OSError:
            continue
        hits.update(pat.findall(text))
    return hits


def dependents(crate: Path) -> int:
    manifest = crate / "Cargo.toml"
    try:
        text = manifest.read_text(encoding="utf-8")
    except OSError:
        return 0
    name = re.search(r'^name\s*=\s*"([^"]+)"', text, re.M)
    if not name:
        return 0
    token = name.group(1)
    count = 0
    for other in REPO.rglob("Cargo.toml"):
        if other == manifest or "target" in other.parts:
            continue
        try:
            body = other.read_text(encoding="utf-8")
        except OSError:
            continue
        if re.search(rf'^{re.escape(token)}\s*=', body, re.M):
            count += 1
    return count


def compute_grade(crate: Path) -> str:
    text = "".join(p.read_text(encoding="utf-8", errors="replace") for p in src_files(crate))
    unsafe_sites = len(re.findall(r"\bunsafe\b", text))
    sync_sites = len(load_lock_sites(crate))
    manifest = (crate / "Cargo.toml").read_text(encoding="utf-8", errors="replace")
    if re.search(r"^\s*members\s*=", manifest, re.M):
        return "L"
    if unsafe_sites or sync_sites >= 20 or dependents(crate) >= 10:
        return "M"
    return "S"


# --------------------------------------------------------------------------
# markdown helpers
# --------------------------------------------------------------------------


def read(path: Path) -> tuple[list[str], str]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return [], ""
    return text.split("\n"), text


def headings(lines: list[str]) -> list[tuple[int, int, str]]:
    out = []
    for i, line in enumerate(lines, start=1):
        m = re.match(r"^(#{2,3})\s+(.*?)\s*$", line)
        if m and not line.startswith("```"):
            out.append((i, len(m.group(1)), m.group(2).strip()))
    return out


def section_text(lines: list[str], name: str) -> tuple[int, list[str]]:
    """Return (line number, body lines) of a level-2 section, or (0, [])."""
    idx = [(i, lvl, t) for i, lvl, t in headings(lines)]
    for n, (i, lvl, title) in enumerate(idx):
        if lvl == 2 and title == name:
            end = next((idx[m][0] for m in range(n + 1, len(idx)) if idx[m][1] == 2), len(lines) + 1)
            return i, lines[i : end - 1]
    return 0, []


def strip_code(body: list[str]) -> list[str]:
    out, fence = [], False
    for line in body:
        if line.startswith("```"):
            fence = not fence
            continue
        if not fence:
            out.append(line)
    return out


def cjk_ratio(body: list[str]) -> float:
    text = " ".join(strip_code(body))
    if not text.strip():
        return 0.0
    return len(CJK.findall(text)) / max(len(text), 1)


def entries(body: list[str], prefix: str) -> dict[str, tuple[int, str]]:
    """Parse record headings: id -> (line, title).

    The standard allows both shapes: a bold `**QR-01 — title**` line for requirement
    records, and a `### D-01 title` heading for design decisions.
    """
    out = {}
    bold = re.compile(rf"\*\*({prefix}-\d+)\s*[—-]\s*(.*?)\*\*")
    head = re.compile(rf"^#{{2,4}}\s+({prefix}-\d+)\s+(.*?)\s*$")
    for i, line in enumerate(body, start=1):
        m = head.match(line) or bold.search(line)
        if m:
            out[m.group(1)] = (i, m.group(2).strip())
    return out


def entry_fields(body: list[str], entry_id: str) -> dict[str, str]:
    """Fields of one record, from its heading to the next record heading.

    Only bullet lines are fields; wrapped prose that happens to contain a colon is
    content of the previous field, not a new one.
    """
    prefix = entry_id.split("-")[0]
    start_pat = re.compile(rf"(?:^#+\s+{re.escape(entry_id)}\s|\*\*{re.escape(entry_id)}\s*[—-])")
    next_pat = re.compile(rf"^(?:#+\s+{prefix}-\d+\s|\*\*{prefix}-\d+\s*[—-])")
    field_pat2 = re.compile(r"^\s*([A-Z][A-Za-z ()/-]*?):\s*(.+)\s*$")
    start = next((i for i, l in enumerate(body) if start_pat.search(l)), None)
    if start is None:
        return {}
    end = next((i for i in range(start + 1, len(body)) if next_pat.match(body[i])), len(body))
    fields: dict[str, str] = {}
    pending: str | None = None
    continuable = False
    for line in body[start + 1 : end]:
        bullet = re.match(r"^\s*-\s+(.*)$", line)
        if bullet:
            parts = bullet.group(1).split("|")
            pending = None
            for part in parts:
                m = field_pat2.match(part)
                if m:
                    fields[m.group(1).strip()] = m.group(2).strip()
                    pending = m.group(1).strip()
            continuable = len(parts) == 1 and pending is not None
        elif pending and continuable and line.strip() and not line.strip().startswith(("#", "*", "|", "-")):
            fields[pending] += " " + line.strip()
        else:
            pending, continuable = None, False
    return fields


def table_rows(body: list[str]) -> list[list[str]]:
    rows = []
    for line in body:
        if line.strip().startswith("|"):
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if cells and not all(set(c) <= {"-", " ", ":"} for c in cells):
                rows.append(cells)
    return rows


# --------------------------------------------------------------------------
# shared code-model helpers
# --------------------------------------------------------------------------

TYPE_DECL = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:struct|enum|trait|type|union)\s+([A-Za-z_]\w*)",
    re.M,
)
FN_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?fn\s+([A-Za-z_]\w*)", re.M)
MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*[;{]", re.M)
ENUM_BODY = re.compile(r"\benum\s+([A-Z]\w*)[^{;]*\{(.*?)\n\s*\}", re.S)
VARIANT = re.compile(r"^\s*([A-Z][A-Za-z0-9_]*)\s*(?:[(,{]|$)", re.M)
UNSAFE_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?unsafe\s+(?:fn|impl|trait)\b", re.M)


@dataclass
class CodeModel:
    items: set[str]
    modules: set[str]
    files: set[str]
    variants: dict[str, set[str]]
    deps: set[str]
    safety_comments: set[str]
    unsafe_sites: list[tuple[Path, int, str]]


def code_model(crate: Path) -> CodeModel:
    items: set[str] = set()
    modules: set[str] = set()
    files: set[str] = set()
    variants: dict[str, set[str]] = {}
    safety: set[str] = set()
    sites: list[tuple[Path, int, str]] = []
    whole = []
    for src in crate_files(crate):
        text = src.read_text(encoding="utf-8", errors="replace")
        whole.append(text)
        rel = src.relative_to(crate).as_posix()
        files.add(rel)
        files.add(src.name)
        files.add(f"src/{rel}" if not rel.startswith("src/") else rel)
        items.update(TYPE_DECL.findall(text))
        items.update(FN_DECL.findall(text))
        modules.update(MOD_DECL.findall(text))
        for m in UNSAFE_DECL.finditer(text):
            sites.append((src, text[: m.start()].count("\n") + 1, " ".join(m.group(0).split())))
        safety.update(m.group(1)[:40] for m in re.finditer(r"SAFETY:\s*(\S[^\n]{0,120})", text))
    for enum_name, body in ENUM_BODY.findall("\n".join(whole)):
        variants.setdefault(enum_name, set()).update(VARIANT.findall(body))
    deps: set[str] = set()
    manifest = crate / "Cargo.toml"
    if manifest.is_file():
        text = manifest.read_text(encoding="utf-8", errors="replace")
        body = text.split("[dependencies]", 1)[-1]
        # Workspace dependencies are written as `foo.workspace = true`, so the key is a
        # dotted path; the crate name is its first segment.
        for m in re.finditer(r"^([A-Za-z0-9_-]+)(?:\.[A-Za-z0-9_-]+)*\s*=", body, re.M):
            name = m.group(1)
            if name not in MANIFEST_KEYS and not name.startswith("target"):
                deps.add(name.replace("-", "_"))
    return CodeModel(items, modules, files, variants, deps, safety, sites)


USE_ITEM = re.compile(r"\b([A-Za-z_]\w*)(?:\s+as\s+([A-Za-z_]\w*))?")
USE_BLOCK = re.compile(r"\buse\s+[^;{]*\{([^}]*)\}", re.S)
USE_PLAIN = re.compile(r"\buse\s+(?:[\w:]+::)*([A-Z]\w*)\s*(?=[;:])")

_GLOBAL: set[str] | None = None


def global_symbols() -> set[str]:
    """Every type, trait, enum and function name in the repo, plus re-export aliases."""
    global _GLOBAL
    if _GLOBAL is not None:
        return _GLOBAL
    names: set[str] = set()
    for path in REPO.rglob("*.rs"):
        if "target" in path.parts or "vendor" in path.parts:
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        names.update(TYPE_DECL.findall(text))
        names.update(FN_DECL.findall(text))
        for block in USE_BLOCK.findall(text):
            for original, alias in USE_ITEM.findall(block):
                names.add(alias or original)
        names.update(USE_PLAIN.findall(text))
    _GLOBAL = names
    return names


def resolve_refs(ctx: Ctx, path: Path, text: str, model: CodeModel, rule: str) -> None:
    """Report `file.rs` paths and `Type::member` references that do not resolve."""
    paths = sorted(model.files)
    # `\.rs` must not bite into `.rst`; a citation of an external tree (Linux, the
    # language reference) is checked by name, not against this repository.
    external = re.compile(r"\b(Linux|rust-lang|Rust Reference|Rustonomicon|RFC \d+|IEEE \d+|ISO[/IEC \d:-]+)\b")
    for m in re.finditer(r"([A-Za-z0-9_./-]+\.rs)(?![A-Za-z0-9])(?::\d+)?", text):
        target = m.group(1)
        context = text[max(0, m.start() - 200):m.start()]
        if external.search(context):
            continue
        if not (any(p == target or p.endswith("/" + target) for p in paths) or (REPO / target).exists()
                or external.search(text[max(0, m.start() - 200):m.end() + 200])):
            ctx.add(rule, path, text[: m.start()].count("\n") + 1, f"reference `{target}` does not resolve")
    known = model.items | set(model.variants) | global_symbols()
    for m in re.finditer(r"\b([A-Z][A-Za-z0-9_]*)::([A-Za-z_]\w*)", text):
        owner = m.group(1)
        if owner not in PRELUDE and owner not in known:
            ctx.add(rule, path, text[: m.start()].count("\n") + 1,
                    f"reference `{owner}::{m.group(2)}` names no type in the workspace")


# --------------------------------------------------------------------------
# QR: requirements lane
# --------------------------------------------------------------------------


def check_language(ctx: Ctx, rule: str, path: Path, lines: list[str]) -> None:
    if not lines:
        return
    ratio = cjk_ratio(lines)
    if ratio > 0.02:
        ctx.add(rule, path, 1, f"body contains CJK text ({ratio:.0%}); standard requires English")


def qr_sections(ctx: Ctx, path: Path, lines: list[str]) -> None:
    if not lines:
        return
    want = CANONICAL["QR"] if ctx.grade == "M" else GRADE_S_QR
    if ctx.grade == "L":
        want = CANONICAL["QR"]
    have = [(i, t) for i, lvl, t in headings(lines) if lvl == 2]
    present = [t for _, t in have]
    for name in want:
        if name not in present:
            ctx.add("QR-003", path, 1, f"missing required section `{name}`")
    order = [t for t in present if t in want]
    expected = [t for t in want if t in order]
    if order != expected:
        ctx.add("QR-003", path, 1, "sections out of canonical order")
    for i, title in have:
        if title not in CANONICAL["QR"] and title not in {"Overview", "Evidence"}:
            ctx.add("QR-003", path, i, f"section `{title}` is not a canonical name")


def qr_ids(ctx: Ctx, path: Path, lines: list[str]) -> None:
    text = "\n".join(lines)
    seen: dict[str, int] = {}
    for m in re.finditer(r"\b((?:IR|AR|SR)-\d+)\b", text):
        seen.setdefault(m.group(1), text[: m.start()].count("\n") + 1)
    declared = set()
    for prefix in ("IR", "AR", "SR"):
        _, body = section_text(
            lines,
            {"IR": "Interest Requirements", "AR": "Analysis Requirements", "SR": "Specified Requirements"}[prefix],
        )
        declared |= set(entries(body, prefix))
    missing = sorted(set(seen) - declared)
    for ident in missing:
        ctx.add("QR-009", path, seen[ident], f"{ident} is referenced but never declared")
    for prefix in ("IR", "AR", "SR"):
        nums = sorted(int(i.split("-")[1]) for i in declared if i.startswith(prefix))
        gaps = [n for n in range(1, max(nums) + 1) if nums and n not in nums] if nums else []
        if gaps:
            ctx.add("QR-009", path, 1, f"{prefix} numbering has unexplained gaps: {gaps}")


def qr_chain(ctx: Ctx, path: Path, lines: list[str]) -> None:
    ir = entries(section_text(lines, "Interest Requirements")[1], "IR")
    ar = entries(section_text(lines, "Analysis Requirements")[1], "AR")
    sr = entries(section_text(lines, "Specified Requirements")[1], "SR")
    ir_body = section_text(lines, "Interest Requirements")[1]
    ar_body = section_text(lines, "Analysis Requirements")[1]
    sr_body = section_text(lines, "Specified Requirements")[1]

    for ident, (line, _) in ir.items():
        fields = entry_fields(ir_body, ident)
        src = fields.get("Source", "")
        cov = fields.get("Covered by", "")
        if not src:
            ctx.add("QR-016", path, line, f"{ident} has no Source scenario")
        if not cov:
            ctx.add("QR-016", path, line, f"{ident} is covered by no AR")
        for child in re.findall(r"AR-\d+", cov):
            if child not in ar:
                ctx.add("QR-016", path, line, f"{ident} points to undeclared {child}")

    for ident, (line, _) in ar.items():
        fields = entry_fields(ar_body, ident)
        if not fields.get("Source"):
            ctx.add("QR-016", path, line, f"{ident} has no Source AR/IR link")
        for parent in re.findall(r"IR-\d+", fields.get("Source", "")):
            if parent not in ir:
                ctx.add("QR-016", path, line, f"{ident} cites undeclared {parent}")
        if not fields.get("Covered by"):
            ctx.add("QR-016", path, line, f"{ident} is covered by no SR")
        if not fields.get("Analysis"):
            ctx.add("QR-016", path, line, f"{ident} has no Analysis field")

    for ident, (line, _) in sr.items():
        fields = entry_fields(sr_body, ident)
        if not fields.get("Source"):
            ctx.add("QR-016", path, line, f"{ident} has no Source")
        for parent in re.findall(r"AR-\d+", fields.get("Source", "")):
            if parent not in ar:
                ctx.add("QR-016", path, line, f"{ident} cites undeclared {parent}")
        for field in ("Precondition", "Statement", "Criterion"):
            if not fields.get(field):
                ctx.add("QR-016", path, line, f"{ident} has no {field}")

    covered_ar = {a for f in (entry_fields(ir_body, i) for i in ir) for a in re.findall(r"AR-\d+", f.get("Covered by", ""))}
    for ident, (line, _) in ar.items():
        if ident not in covered_ar:
            ctx.add("QR-016", path, line, f"{ident} has no upstream IR")


def qr_status(ctx: Ctx, path: Path, lines: list[str]) -> None:
    line, body = section_text(lines, "Status")
    text = " ".join(body).lower()
    if not body:
        return
    if not re.search(r"\d+\.\d+", text):
        ctx.add("QR-004", path, line, "Status states no specification version")
    if "approved" not in text and "approval" not in text:
        ctx.add("QR-004", path, line, "Status names no approver or approval state")
    if "not" not in text or "compliance" not in text:
        ctx.add("QR-004", path, line, "Status does not disclaim implementation compliance")


def qr_nonempty(ctx: Ctx, path: Path, lines: list[str]) -> None:
    for name, rule in (("Non-Goals", "QR-007"), ("Performance Targets", "QR-008")):
        line, body = section_text(lines, name)
        if line and len([b for b in strip_code(body) if b.strip()]) < 1:
            ctx.add(rule, path, line, f"`{name}` section is empty")
        if line and re.search(r"\bTBD\b|\bTODO\b", " ".join(body)):
            ctx.add(rule, path, line, f"`{name}` carries an unresolved placeholder")


VAGUE_WORDS = [
    "some", "sufficient", "typical", "several", "many", "few", "reasonable",
    "if possible", "as appropriate", "better than",
]
PLACEHOLDERS = ["TBD", "TBS", "TBR", "TODO"]
PRIORITY_VALUES = {"essential", "conditional", "optional"}
STATUS_VALUES = {"draft", "approved", "implemented", "verified"}
CATEGORY_VALUES = {"function", "performance", "reliability", "safety", "compatibility"}
VERIFICATION_VALUES = {"test", "inspection", "analysis"}


def qr_style(ctx: Ctx, path: Path, lines: list[str]) -> None:
    """QR-017 banned wording and QR-018 attribute vocabularies."""
    clause_sections = {
        "Interest Requirements": "IR",
        "Analysis Requirements": "AR",
        "Specified Requirements": "SR",
    }
    for name, prefix in clause_sections.items():
        line, body = section_text(lines, name)
        if not line:
            continue
        entries_ = entries(body, prefix)
        for ident, (offset, _title) in entries_.items():
            at = line + offset
            fields = entry_fields(body, ident)
            # Only the normative text is held to the vocabulary; Analysis and Source are prose.
            prose = " ".join(fields.get(k, "") for k in ("Statement", "Criterion", "Precondition"))
            for word in VAGUE_WORDS:
                if re.search(rf"(?<![\w-]){re.escape(word)}(?![\w-])", prose, re.I):
                    ctx.add("QR-017", path, at, f"{ident} uses the vague term `{word}`")
            for word in PLACEHOLDERS:
                if re.search(rf"\b{word}\b", prose):
                    ctx.add("QR-017", path, at, f"{ident} carries the placeholder `{word}`")
            if re.search(r"\bshall not\b", prose, re.I):
                ctx.add("QR-017", path, at, f"{ident} states a negative obligation; rephrase positively")

            priority = fields.get("Priority", "")
            if priority and priority.split("|")[0].strip().split()[0].lower() not in PRIORITY_VALUES:
                ctx.add("QR-018", path, at,
                        f"{ident} Priority `{priority}` is outside essential/conditional/optional")
            status = fields.get("Status", "")
            if status and status.split("|")[0].strip().split()[0].lower() not in STATUS_VALUES:
                ctx.add("QR-018", path, at,
                        f"{ident} Status `{status}` is outside draft/approved/implemented/verified")
            category = fields.get("Category", "")
            for part in re.split(r"[,|]", category):
                token = part.strip().split()[0].lower() if part.strip() else ""
                if token and token not in CATEGORY_VALUES:
                    ctx.add("QR-018", path, at, f"{ident} Category `{part.strip()}` is outside the fixed list")
            if prefix == "SR":
                method = (fields.get("Verification", "") + " " + fields.get("Criterion", "")).lower()
                if not any(v in method for v in VERIFICATION_VALUES):
                    ctx.add("QR-018", path, at,
                            f"{ident} names no verification method (Verification: test/inspection/analysis)")


def check_qr(ctx: Ctx, path: Path) -> None:
    lines, _ = read(path)
    if ctx.grade == "S" and not lines:
        pointer = path.with_name("requirements.md")
        ctx.add("QR-015", pointer, 1, "grade S crate has no requirements.md and no pointer")
        return
    if not lines:
        ctx.add("QR-002", path, 1, f"grade {ctx.grade} crate is missing docs/requirements.md")
        return
    check_language(ctx, "QR-001", path, lines)
    resolve_refs(ctx, path, "\n".join(strip_code(lines)), ctx.model, "QR-010")
    qr_sections(ctx, path, lines)
    qr_ids(ctx, path, lines)
    qr_chain(ctx, path, lines)
    qr_status(ctx, path, lines)
    qr_nonempty(ctx, path, lines)
    qr_style(ctx, path, lines)


# --------------------------------------------------------------------------
# DD: design lane
# --------------------------------------------------------------------------


def dd_sections(ctx: Ctx, path: Path, lines: list[str]) -> None:
    have = [(i, t) for i, lvl, t in headings(lines) if lvl == 2]
    present = [t for _, t in have]
    for name in CANONICAL["DD"]:
        if name not in present:
            ctx.add("DD-022", path, 1, f"missing required section `{name}`")
    order = [t for t in present if t in CANONICAL["DD"]]
    if order != [t for t in CANONICAL["DD"] if t in order]:
        ctx.add("DD-022", path, 1, "sections out of canonical order")


def dd_decisions(ctx: Ctx, path: Path, lines: list[str]) -> None:
    line, body = section_text(lines, "Design Decisions")
    if not line:
        return
    decisions = entries(body, "D")
    if not decisions:
        ctx.add("DD-021", path, line, "Design Decisions has no `D-nn` record")
        return
    required = ["Status", "Date", "Context", "Decision", "Alternatives considered", "Consequences", "Confirmation"]
    for ident, (offset, _title) in decisions.items():
        fields = entry_fields(body, ident)
        for field in required:
            if not fields.get(field):
                ctx.add("DD-021", path, line + offset, f"{ident} has no {field}")
        if fields.get("Context") and not re.search(
            r"\b(IR|AR|SR)-\d+|precondition|does not serve a requirement|test-only",
            fields["Context"], re.I,
        ):
            ctx.add(
                "DD-021", path, line + offset,
                f"{ident} Context names no requirement and cites no caller precondition",
            )


def dd_prose(ctx: Ctx, path: Path, lines: list[str]) -> None:
    for i, line in enumerate(lines, start=1):
        if line.startswith("```"):
            j = next((k for k in range(i, len(lines)) if lines[k].startswith("```") and k + 1 != i), len(lines))
            block = lines[i:j]
            after = [l for l in lines[j + 1 : j + 12] if l.strip() and not l.startswith("|")]
            if any(set(b) <= {"-", "|", "+", "=", " ", "<", ">", "v", "^"} or "->" in b for b in block[:6]) and len(block) < 40:
                sentences = sum(len(re.findall(r"[.!?]", a)) for a in after)
                if sentences < 3:
                    ctx.add("DD-024", path, i, "diagram has fewer than three sentences of adjacent prose")
            if len(block) >= 3 and any(re.match(r"^\s*pub (fn|struct|enum|trait)\b", b) for b in block):
                ctx.add("DD-025", path, i, "design document pastes source signatures; link to rustdoc instead")


def dd_coverage(ctx: Ctx, path: Path, lines: list[str]) -> None:
    text = "\n".join(lines)
    for name in load_lock_sites(ctx.crate):
        if name not in text:
            ctx.add("DD-017", path, 1, f"synchronization primitive `{name}` used by the crate is not described")
    scope_line, scope = section_text(lines, "Scope")
    if not scope_line:
        listed = set()
    else:
        listed = {m.group(0) for m in re.finditer(r"[\w/\-]+\.rs", "\n".join(scope))}
        for name in sorted(listed):
            if name not in ctx.model.files:
                ctx.add("DD-010", path, 1, f"Scope lists `{name}` which does not exist in src/")
        # Completeness of the file list is not DD-010's judgment; only stale entries are.
    lim_line, lim_body = section_text(lines, "Limitations")
    if lim_line and not [b for b in strip_code(lim_body) if b.strip()]:
        ctx.add("DD-020", path, lim_line, "Limitations section is empty")


def dd_vs_code(ctx: Ctx, path: Path, lines: list[str]) -> None:
    text = "\n".join(strip_code(lines))
    resolve_refs(ctx, path, text, ctx.model, "DD-003")
    # Accuracy: things the document names must exist; coverage of every module is
    # only required for modules touched by the diff (DD-013).
    for m in re.finditer(r"`(mod\s+)?([a-z_][a-z0-9_]*)`\s+(?:module|模块)", text):
        name = m.group(2)
        if name not in ctx.model.modules and name not in ctx.model.deps:
            ctx.add("DD-004", path, text[: m.start()].count("\n") + 1,
                    f"design.md describes module `{name}` which the crate does not declare")
    # Accuracy: names the document uses must exist in code (completeness is DD-016/DD-007).
    state_enums = [n for n, v in ctx.model.variants.items() if len(v) >= 3]
    for enum in state_enums:
        if enum not in text:
            continue
        for m in re.finditer(rf"\b{enum}::([A-Z]\w*)", text):
            if m.group(1) not in ctx.model.variants[enum]:
                ctx.add("DD-008", path, text[: m.start()].count("\n") + 1,
                        f"`{enum}::{m.group(1)}` does not exist in code")
        declared = set(re.findall(r"\b([A-Z]\w*)\b", text)) & ctx.model.variants[enum]
        if len(declared) < 2:
            ctx.add("DD-006", path, 1,
                    f"`{enum}` is named but its {len(ctx.model.variants[enum])} states are not recorded")
    state_line, state_body = section_text(lines, "State Machines")
    if state_enums and state_line and not [b for b in strip_code(state_body) if b.strip()]:
        ctx.add("DD-016", path, state_line,
                f"State Machines is empty although the crate declares {len(state_enums)} state-like types")
    for err in [n for n in ctx.model.items if n.endswith("Error")]:
        known = ctx.model.variants.get(err, set())
        if not known or err not in text:
            continue
        for m in re.finditer(rf"\b{err}::([A-Z]\w*)", text):
            if m.group(1) not in known:
                ctx.add("DD-009", path, text[: m.start()].count("\n") + 1,
                        f"error variant `{err}::{m.group(1)}` does not exist in code")
    line, purpose = section_text(lines, "Positioning")
    if line and len([b for b in strip_code(purpose) if b.strip()]) < 2:
        ctx.add("DD-011", path, line, "Positioning states no responsibility or non-responsibility")
    if ctx.changed:
        for rel in sorted(ctx.changed):
            if rel.startswith(f"{ctx.crate.relative_to(REPO)}/src/") and Path(rel).name not in text:
                ctx.add("DD-013", path, 1, f"changed module `{Path(rel).name}` is not covered by design.md")


def check_dd(ctx: Ctx, path: Path) -> None:
    lines, _ = read(path)
    if not lines:
        ctx.add("DD-002", path, 1, f"grade {ctx.grade} crate is missing docs/design.md")
        return
    check_language(ctx, "DD-001", path, lines)
    dd_sections(ctx, path, lines)
    dd_decisions(ctx, path, lines)
    dd_prose(ctx, path, lines)
    dd_coverage(ctx, path, lines)
    dd_vs_code(ctx, path, lines)


# --------------------------------------------------------------------------
# SD: security lane
# --------------------------------------------------------------------------


THREAT_STATUSES = {
    "Mitigated",
    "Needs investigation",
    "Open",
    "Accepted with rationale",
    "Not applicable",
}


SD_THREAT_FIELDS = ["Threat event", "Asset", "Trigger", "Impact", "Status"]
# Verification counts as normative text for QR-017 in the requirements lane.


def sd_sections(ctx: Ctx, path: Path, lines: list[str]) -> None:
    present = [t for i, lvl, t in headings(lines) if lvl == 2]
    for name in CANONICAL["SD"]:
        if name not in present:
            ctx.add("SD-027", path, 1, f"missing required section `{name}`")
    order = [t for t in present if t in CANONICAL["SD"]]
    if order != [t for t in CANONICAL["SD"] if t in order]:
        ctx.add("SD-027", path, 1, "sections out of canonical order")


def sd_threats(ctx: Ctx, path: Path, lines: list[str]) -> None:
    line, body = section_text(lines, "Threat Register")
    if not line:
        return
    threats = entries(body, "T")
    if not threats:
        ctx.add("SD-003", path, line, "Threat Register has no `T-nn` record")
        return
    for ident, (offset, _title) in threats.items():
        fields = entry_fields(body, ident)
        at = line + offset
        for field in SD_THREAT_FIELDS:
            if not fields.get(field):
                ctx.add("SD-003", path, at, f"{ident} has no {field}")
        if not (fields.get("Mitigation") or fields.get("Response")):
            ctx.add("SD-004", path, at, f"{ident} states no response strategy")
        status = fields.get("Status", "")
        if status and status.split("—")[0].strip() not in THREAT_STATUSES:
            ctx.add("SD-021", path, at, f"{ident} Status is outside the fixed vocabulary")
        if status.startswith(("Accepted", "Not applicable")) and not re.search(
            r"owner|accepting|re-review|复评|接受", " ".join(fields.values()), re.I
        ):
            ctx.add("SD-021", path, at, f"{ident} is accepted without an owning role or re-review date")
        if fields.get("Mitigation") and not fields.get("Verification"):
            ctx.add("SD-022", path, at, f"{ident} names a mitigation with no verification handle")
        for test in re.findall(r"\b(\w*(?:tests?|test)_\w+|\w+::tests?::\w+)", fields.get("Verification", "")):
            if not repo_symbol_exists(test):
                ctx.add("SD-022", path, at, f"{ident} cites verification `{test}` which is not found in the tree")


def sd_inventory(ctx: Ctx, path: Path, lines: list[str]) -> None:
    text = "\n".join(lines)
    for src, lineno, decl in ctx.model.unsafe_sites:
        rel = src.relative_to(ctx.crate).as_posix()
        if rel not in text and src.name not in text:
            ctx.add("SD-005", path, 1, f"`{rel}:{lineno}` declares `{decl}` but appears in no security record")
    body = " ".join(strip_code(lines)).lower()
    if ctx.model.unsafe_sites and re.search(r"no unsafe|contains no unsafe", body):
        ctx.add("SD-013", path, 1, f"claims no unsafe code while {len(ctx.model.unsafe_sites)} unsafe items exist")


def sd_records(ctx: Ctx, path: Path, lines: list[str]) -> None:
    text = "\n".join(strip_code(lines))
    resolve_refs(ctx, path, text, ctx.model, "SD-006")
    _line, register = section_text(lines, "Threat Register")
    claimed = [l for l in strip_code(lines) if l not in register]
    resolve_refs(ctx, path, "\n".join(claimed), ctx.model, "SD-011")
    for ident in entries(register, "T"):
        fields = entry_fields(register, ident)
        refs = " ".join(fields.get("Mitigation", "") + " " + fields.get("Verification", ""))
        resolve_refs(ctx, path, refs, ctx.model, "SD-020")
    # Section presence is SD-027's judgment; here only emptiness of a present section.
    for name, rule in (("Scope and Trust Boundaries", "SD-014"),
                       ("Protected Assets", "SD-015"),
                       ("Attack Surface Inventory", "SD-015"),
                       ("Unsafe Inventory", "SD-015")):
        line, body = section_text(lines, name)
        if line and not [b for b in strip_code(body) if b.strip()]:
            ctx.add(rule, path, line, f"`{name}` section is empty")
    if section_text(lines, "Protected Assets")[0] and not re.search(r"\bA-\d+", text):
        ctx.add("SD-015", path, 1, "Protected Assets lists no `A-nn` identifier")
    for src, lineno, decl in ctx.model.unsafe_sites:
        if not re.search(r"\bunsafe\s+(fn|trait)\b", decl):
            continue
        block = src.read_text(encoding="utf-8", errors="replace").split("\n")
        window = "\n".join(block[max(0, lineno - 14) : lineno + 40])
        if "Safety" not in window and "SAFETY" not in window:
            ctx.add("SD-007", path, 1, f"{src.name}:{lineno} `{decl}` has neither a Safety section nor a SAFETY comment")


def sd_surface(ctx: Ctx, path: Path, lines: list[str]) -> None:
    _line, surface = section_text(lines, "Attack Surface Inventory")
    if not surface:
        return
    listed = "\n".join(surface)
    for src in src_files(ctx.crate):
        text = src.read_text(encoding="utf-8", errors="replace")
        for m in re.finditer(r"pub (?:unsafe )?fn\s+(\w+)[^\n]*\*\s*(?:const|mut)", text):
            if m.group(1) not in listed:
                ctx.add("SD-017", path, 1, f"public entry `{m.group(1)}` takes a raw pointer but is not in the attack surface inventory")
    doc = "\n".join(lines)
    for m in re.finditer(r"unsafe impl\s+(?:Send|Sync)\s+for\s+(\w+)", "".join(
        p.read_text(encoding="utf-8", errors="replace") for p in src_files(ctx.crate))):
        if m.group(1) not in doc:
            ctx.add("SD-009", path, 1, f"`unsafe impl ... for {m.group(1)}` has no record naming its target and basis")


def check_sd(ctx: Ctx, path: Path) -> None:
    lines, _ = read(path)
    if not lines:
        ctx.add("SD-002", path, 1, f"grade {ctx.grade} crate is missing docs/security.md")
        return
    check_language(ctx, "SD-001", path, lines)
    sd_sections(ctx, path, lines)
    ctrl_line, ctrl_body = section_text(lines, "Document Control")
    if ctrl_line and not re.search(r"\d{4}-\d{2}-\d{2}", " ".join(ctrl_body)):
        ctx.add("SD-023", path, ctrl_line, "Document Control states no analysis date")
    sd_threats(ctx, path, lines)
    sd_inventory(ctx, path, lines)
    sd_records(ctx, path, lines)
    sd_surface(ctx, path, lines)
    if ctx.changed is not None:
        stale = [
            src.name
            for src, _line, _decl in ctx.model.unsafe_sites
            if f"{ctx.crate.relative_to(REPO)}/{src.relative_to(ctx.crate)}" in ctx.changed
        ]
        if stale and not all(name in "\n".join(lines) for name in stale):
            ctx.add("SD-008", path, 1, "unsafe boundaries changed in this diff but no security record was updated")


# --------------------------------------------------------------------------
# RD: rustdoc lane
# --------------------------------------------------------------------------


# --------------------------------------------------------------------------
# self-test
# --------------------------------------------------------------------------

FIXTURE_BAD = {
    "Cargo.toml": '[package]\nname = "fixture_crate"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\nkspin = { workspace = true }\n',
    "src/lib.rs": """//! Fixture crate for the document checker self-test.

use core::sync::atomic::AtomicUsize;

/// A holder.
pub struct Holder {
    /// Count.
    count: AtomicUsize,
}

unsafe impl Send for Holder {}

impl Holder {
    /// Reads the count.
    pub unsafe fn read(&self) -> usize {
        self.count.load(core::sync::atomic::Ordering::Acquire)
    }
}
""",
    "docs/requirements.md": """# fixture Requirements

## Status

Version 1.0-draft, approved by nobody.

## Purpose and Boundary

The fixture exists to be checked.

## Non-Goals

Nothing is promised about ordering.

## Performance Targets

No target is set.

## Interest Requirements

**IR-01 — Demand**
- Statement: Callers need somewhere to run work.
- Category: function | Priority: high | Status: draft | Covered by: AR-99
""",
    "docs/design.md": """# fixture Design

## Purpose

It exists.

```text
a -> b
```
""",
    "docs/security.md": """# fixture Security

## Threats

Some pointer may be invalid.

## Threat Register

**T-01 — Stale read**
- Impact: High
- Status: Probably fine
""",
}

FIXTURE_GOOD = {
    "Cargo.toml": FIXTURE_BAD["Cargo.toml"],
    "src/lib.rs": """//! Fixture crate that satisfies the checker.

use core::sync::atomic::{AtomicUsize, Ordering};

/// A holder shared across threads because every read is atomic.
///
/// # Safety
///
/// Behavior is undefined if any of the following conditions are violated:
/// - `count` is a valid atomic.
pub struct Holder {
    /// Count.
    count: AtomicUsize,
}

// SAFETY: the only field is an atomic, so no data race is possible.
unsafe impl Send for Holder {}

impl Holder {
    /// Reads the count.
    ///
    /// # Safety
    ///
    /// When calling this method, you have to ensure that the holder is initialised.
    pub unsafe fn read(&self) -> usize {
        // SAFETY: the field is initialised by the constructor.
        self.count.load(Ordering::Acquire)
    }
}
""",
    "docs/requirements.md": """# fixture Requirements

## Status

Specification version: 1.0-draft - not yet approved.
This document is not an implementation-compliance claim.

## Purpose and Boundary

The fixture states one promise.

## Concepts

No shared term needs fixing.

## Interest Requirements

**IR-01 — Demand**
- Statement: Callers need somewhere to run accepted work.
- Source: a caller accepts work in task context
- Category: function | Priority: essential | Status: draft | Covered by: AR-01

## Analysis Requirements

**AR-01 — Capacity exists**
- Source: IR-01
- Statement: Accepted work runs on a place that permits blocking.
- Analysis: The count is set elsewhere so this record only fixes existence.
- Category: function | Priority: essential | Status: draft | Covered by: SR-01

## Specified Requirements

**SR-01 — Blocking runs**
- Source: AR-01
- Precondition: An occurrence reached the sleeping place.
- Statement: The occurrence runs its callback to completion.
- Verification: test
- Criterion: A callback held until released completes normally.
- Commonly misread as: a blocked callback is cancelled.

## Preconditions and Limitations

Callers must run in task context.

## Non-Goals

No ordering guarantee is made between sources.

## Performance Targets

No numeric target is set in this revision.

## Revision History

| Version | Date | Change | Approver |
| --- | --- | --- | --- |
| 1.0-draft | 2026-12-03 | First draft. | pending |
""",
    "docs/design.md": """# fixture — Design

## Positioning

The fixture is called by nothing and calls nothing. See `docs/requirements.md`.

## Scope

| Source | Responsibility |
| --- | --- |
| `src/lib.rs` | Holds the counter |

## Architecture

The single type owns the counter. Its field is atomic, so no lock is needed, and
the read path returns a copy rather than a reference. Callers therefore cannot hold
state across threads without going through the constructor.

```text
caller -> Holder.count
```

## Execution Context and Calling Constraints

Reads happen in task context only.

## State Machines

Not applicable: the type has no states.

## Critical Flows

Start-up creates the holder; the error path is unreachable because construction is
infallible.

## Concurrency Model

`count` is the only shared field and every access is atomic, so no lock order exists.

## Resource Lifecycle

The holder is dropped by its owner; nothing is registered globally.

## Design Decisions

**D-01 — Atomic field instead of a lock**
- Status: accepted
- Date: 2026-12-03
- Context: SR-01 requires a blocking callback to observe the count without sleeping.
- Decision: We will store an atomic counter.
- Alternatives considered: A mutex - Bad because the read would need a lock holder.
- Consequences: Good: reads are wait-free. Bad: composite updates are impossible.
- Confirmation: `fixture_crate::tests::read_returns_count`

## Limitations

No bounded latency is offered because the callback is caller supplied.

## Revision History

| Date | Change | Reviewer |
| --- | --- | --- |
| 2026-12-03 | First draft against the standard. | owner |
""",
    "docs/security.md": """# fixture — Security Analysis

## Document Control

Date: 2026-12-03. Initial analysis. Risk: one unsafe read, bounded scope.

## Scope and Trust Boundaries

| ID | Boundary | Control change |
| --- | --- | --- |
| B-01 | caller to crate API | kernel caller crosses into unsafe read |

## Protected Assets

| ID | Asset | Loss means |
| --- | --- | --- |
| A-01 | `Holder.count` | wrong count read |

## Attack Surface Inventory

| API | Boundary |
| --- | --- |
| `read` | B-01 |

## Unsafe Inventory

| Site | Invariant |
| --- | --- |
| `src/lib.rs` `read` | I-01 holder initialised |

## Threat Register

**T-01 — Stale holder read**
- Threat event: A kernel caller reads a freed holder by calling `read` after drop, causing a use-after-free.
- Asset: A-01
- Trigger: caller keeps a reference past the owner's drop
- Impact: High — memory corruption
- Mitigation: the holder is borrowed, so the borrow checker enforces I-01
- Verification: review-only: owner, 2026-12-03, no runtime path
- Status: Mitigated

## Failure Mode and Effects Analysis

| ID | Item | Failure mode | Severity | Detection | Handling | Verification |
| --- | --- | --- | --- | --- | --- | --- |
| F-01 | `read` | atomic unsupported on target | 2 | build failure | target gate | `make clippy` |

## Failure Handling

The read cannot fail.

## Privacy and Limits

No user data is processed.

## Verification Map and Sign-off

| Threat | Evidence | Status | Owner |
| --- | --- | --- | --- |
| T-01 | review-only note above | Mitigated | owner |
""",
}

EXPECTED_BAD = {
    "QR-003", "QR-004", "QR-016", "QR-018", "DD-022", "DD-024", "SD-003",
    "SD-021", "SD-027", "RD-031",
}


def unreferenced_constants() -> list[str]:
    """Module-level UPPER_CASE names that no code reads.

    The split table and this file drift the moment someone deletes a rule; an unused
    constant is the same class of defect, so the audit gate reports it too.
    """
    import ast

    source = Path(__file__).read_text(encoding="utf-8")
    tree = ast.parse(source)
    defined = []
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id.isupper():
                    defined.append(target.id)
        elif isinstance(node, (ast.AnnAssign,)) and isinstance(node.target, ast.Name):
            if node.target.id.isupper():
                defined.append(node.target.id)
    reads = {
        n.id for n in ast.walk(tree) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load)
    }
    reads |= {
        n.attr for n in ast.walk(tree) if isinstance(n, ast.Attribute)
    }
    return sorted(name for name in defined if name not in reads)


def self_test() -> int:
    """Run the checker against a synthetic bad and good crate.

    Catches the failure mode where the tool silently reports nothing: a fixture that
    must fail is asserted to fail with the expected rule ids, and a fixture that must
    pass is asserted to produce no MUST finding.
    """
    import tempfile

    global REPO
    original = REPO
    problems = []
    for name, files, expect in (("bad", FIXTURE_BAD, "fail"), ("good", FIXTURE_GOOD, "pass")):
        with tempfile.TemporaryDirectory(prefix=f"check-docs-{name}-") as raw:
            root = Path(raw)
            (root / "docs").mkdir()
            (root / "src").mkdir()
            for rel, content in files.items():
                target = root / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")
            REPO = root
            globals()["REPO"] = root
            levels, _ = load_levels()
            _global_reset()
            findings = run_crate(root, levels, None, None, True)
            hit = {f.rule for f in findings}
            musts = sorted(f.render() for f in findings if f.level == "MUST")
            if expect == "fail":
                missing = sorted(EXPECTED_BAD - hit)
                if missing:
                    problems.append(f"fixture 'bad' did not trigger: {missing}")
            elif musts:
                problems.append(f"fixture 'good' still reported MUST findings:\n  " + "\n  ".join(musts))
    REPO = globals()["REPO"] = original
    for p in problems:
        print(p)
    print(f"self-test: {'FAILED' if problems else 'ok'} (2 fixtures)")
    return 1 if problems else 0


def _global_reset() -> None:
    """Drop the memoised workspace symbol index between fixtures."""
    globals()["_GLOBAL"] = None



def repo_symbol_exists(symbol: str) -> bool:
    """A named test or symbol is considered present if it appears in any Rust file."""
    tail = symbol.split("::")[-1]
    if not tail:
        return False
    for path in REPO.rglob("*.rs"):
        if "target" in path.parts:
            continue
        try:
            if tail in path.read_text(encoding="utf-8", errors="replace"):
                return True
        except OSError:
            continue
    return False


def check_rd(ctx: Ctx) -> None:
    section_pat = re.compile(r"^(\s*)///\s*#\s+(.+?)\s*$")
    for src in src_files(ctx.crate):
        lines = src.read_text(encoding="utf-8", errors="replace").split("\n")
        text = "\n".join(lines)
        doc_text = "\n".join(l for l in lines if l.lstrip().startswith(("///", "//!")))
        if doc_text and cjk_ratio(doc_text.split("\n")) > 0.02:
            ctx.add("RD-001", src, 1, "rustdoc prose contains CJK text; standard requires English")
        for i, line in enumerate(lines, start=1):
            m = section_pat.match(line)
            if m:
                name = m.group(2)
                if name not in RUSTDOC_SECTIONS:
                    ctx.add("RD-029", src, i, f"`# {name}` is not in the RFC 1574 section set")
            if line.lstrip().startswith(("///", "//!")):
                code, _ = re.subn(r"\[[^\]]*\]\([^)]*\)", "", line)
                code, _ = re.subn(r"<https?://[^>]+>", "", code)
                if re.search(r"https?://", code):
                    ctx.add("RD-024", src, i, "bare URL in rustdoc; wrap it in a link or autolink")
        for m in re.finditer(r"unsafe impl\s+(?:Send|Sync)\s+for\s+([A-Za-z_]\w*)", text):
            lineno = text[: m.start()].count("\n") + 1
            before = "\n".join(lines[max(0, lineno - 12) : lineno - 1])
            after = "\n".join(lines[lineno : lineno + 12])
            stated = re.search(r"(?i)// SAFETY:|///.*(send|sync|thread|because|must)", before + after)
            if not stated:
                ctx.add("RD-031", src, lineno, f"`unsafe impl` for {m.group(1)} states no condition or reason")
        for i, line in enumerate(lines, start=1):
            if not line.lstrip().startswith("///"):
                continue
            for name in re.findall(r"(?<![\[])`([A-Z][A-Za-z0-9_]*)`", line):
                if (name in ctx.model.items or name in ctx.model.variants) and f"[`{name}`]" not in line:
                    ctx.add("RD-025", src, i, f"`{name}` in prose is not an intra-doc link")
        if src.name == "lib.rs":
            crate_doc = []
            for line in lines:
                if line.startswith("//!"):
                    crate_doc.append(line)
                elif crate_doc:
                    break
            if crate_doc and not any("```" in d for d in crate_doc):
                ctx.add("RD-015", src, 1, "crate-level rustdoc has no example block")
            for i, line in enumerate(lines, start=1):
                m = re.match(r"^\s*///\s+(.+)$", line)
                if not m or m.group(1).startswith("#"):
                    continue
                first = m.group(1)
                if len(first) > 140 or not first.rstrip().endswith("."):
                    ctx.add("RD-017", src, i, "summary line is not a single sentence ending with a period")
                    break


# --------------------------------------------------------------------------
# driver
# --------------------------------------------------------------------------


def load_levels() -> tuple[dict[str, str], dict[str, str]]:
    levels: dict[str, str] = {}
    for table in CHECKS.values():
        for row in csv.reader(table.open(encoding="utf-8"), delimiter="\t"):
            if row and row[0] != "规则 ID":
                levels[row[0]] = row[1]
    executors = {}
    for row in csv.reader(EXECUTORS.open(encoding="utf-8"), delimiter="\t"):
        if row and row[0] != "规则 ID":
            executors[row[0]] = row[1]
    return levels, executors


def audit_coverage(levels: dict[str, str], executors: dict[str, str]) -> int:
    problems = []
    for rule, level in sorted(levels.items()):
        if rule not in executors:
            problems.append(f"{rule} [{level}] has no executor assignment")
    for rule, who in sorted(executors.items()):
        if rule not in levels:
            problems.append(f"{rule} is assigned to `{who}` but exists in no checkpoint table")
        if who not in VALID_EXECUTORS:
            problems.append(f"{rule} has invalid executor `{who}`")
    implemented = {
        "QR-001", "QR-002", "QR-003", "QR-004", "QR-007", "QR-008", "QR-009",
        "QR-010", "QR-015", "QR-016", "QR-017", "QR-018", "DD-001", "DD-002", "DD-003", "DD-004",
        "DD-006", "DD-008", "DD-009", "DD-010", "DD-011", "DD-013",
        "DD-016", "DD-017", "DD-020", "DD-021", "DD-022", "DD-024", "DD-025",
        "SD-001", "SD-002", "SD-003", "SD-004", "SD-005", "SD-006", "SD-007",
        "SD-008", "SD-009", "SD-011", "SD-013", "SD-014", "SD-015", "SD-017", "SD-020",
        "SD-021", "SD-022", "SD-023", "SD-027", "RD-001", "RD-015", "RD-017", "RD-024",
        "RD-025", "RD-029", "RD-031",
    }
    for name in unreferenced_constants():
        problems.append(f"{name} is defined at module level but never read")

    for rule, who in sorted(executors.items()):
        if who == "script" and rule not in implemented:
            problems.append(f"{rule} is tagged `script` but check_docs.py does not implement it")
        if rule in implemented and who != "script":
            problems.append(f"{rule} is implemented by check_docs.py but tagged `{who}`")
    for p in problems:
        print(p)
    print(f"{len(levels)} rules, {len(problems)} coverage problems")
    return 1 if problems else 0


def git_diff(refs: list[str], base: str | None = None) -> set[str]:
    """Names of files this worktree adds or changes relative to a base.

    `base` must be a merge base, not a branch tip: diffing against a tip that has
    advanced would report upstream's own changes as ours, reversed, and a PR would be
    blamed for legacy documents it never touched. Callers pass a ref; this resolves it.
    """
    import subprocess

    def run(args: list[str]) -> str:
        out = subprocess.run(
            ["git", "-C", str(REPO), *args], capture_output=True, text=True, check=False
        )
        return out.stdout

    if base:
        resolved = run(["merge-base", base, "HEAD"]).strip() or base
        return {line.strip() for line in run(["diff", "--name-only", resolved]).splitlines() if line.strip()}
    return {line.strip() for line in run(["diff", "--name-only", *refs]).splitlines() if line.strip()}


def crates_for(paths: set[str]) -> list[Path]:
    """Crate directories that own a changed docs/, src/ or Cargo.toml path."""
    picked: set[Path] = set()
    for rel in paths:
        path = REPO / rel
        if not (rel.startswith(("task/", "drivers/", "fs/", "io/", "mm/", "net/", "core/", "util/", "process/", "arch/", "api/", "syscall/", "security/")) or "/" in rel):
            continue
        if rel.endswith(("/Cargo.toml", ".rs")) or "/docs/" in rel or rel.endswith(".md"):
            for parent in path.parents:
                if (parent / "Cargo.toml").is_file() and (parent / "src").is_dir():
                    picked.add(parent)
                    break
    return sorted(picked)


LANE_FILES = {
    "QR": "docs/requirements.md",
    "DD": "docs/design.md",
    "SD": "docs/security.md",
}


def lanes_for(crate: Path, changed: set[str], lanes: set[str] | None) -> set[str]:
    """Lanes to audit for one crate.

    Diff mode audits only the documents the change touched: a commit that edits
    `requirements.md` must not be blocked by legacy section names in the same
    crate's `design.md`. That is the review policy in `docs/ai/review/README.md`
    ("发现型规则只评论 PR diff 中可评论的行"). The rustdoc lane is not run in diff
    mode at all: `missing_safety_doc`, `missing_docs` and the `rustdoc::*` lints own
    that lane, and re-deriving it per pull request only duplicates CI.
    """
    if lanes:
        return lanes
    rel = f"{crate.relative_to(REPO).as_posix()}/"
    picked = {lane for lane, name in LANE_FILES.items() if rel + name in changed}
    return picked


def run_crate(
    crate: Path,
    levels: dict[str, str],
    changed: set[str] | None = None,
    lanes: set[str] | None = None,
    full: bool = False,
) -> list[Finding]:
    grade = compute_grade(crate)
    ctx = Ctx(crate=crate, grade=grade, levels=levels, findings=[], model=code_model(crate), changed=changed)
    picked = lanes or ({"QR", "DD", "SD", "RD"} if full else lanes_for(crate, changed or set(), None))
    if "QR" in picked:
        check_qr(ctx, crate / "docs" / "requirements.md")
    if "DD" in picked:
        check_dd(ctx, crate / "docs" / "design.md")
    if "SD" in picked:
        check_sd(ctx, crate / "docs" / "security.md")
    if "RD" in picked:
        check_rd(ctx)
    return ctx.findings


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--crate", action="append", default=[], type=Path)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--lane", action="append", choices=["QR", "DD", "SD", "RD"],
                        help="audit only these lanes (repeatable)")
    parser.add_argument("--audit-coverage", action="store_true")
    parser.add_argument("--self-test", action="store_true", help="run the built-in fixtures")
    parser.add_argument("--grade", action="store_true", help="print computed grades and exit")
    parser.add_argument("--diff-base", help="restrict checks to crates changed against this ref")
    parser.add_argument("--staged", action="store_true", help="restrict checks to staged changes")
    parser.add_argument("--summary", action="store_true", help="print per-rule counts and exit 0")
    args = parser.parse_args()

    if args.self_test:
        return self_test()

    levels, executors = load_levels()
    if args.audit_coverage:
        return audit_coverage(levels, executors)

    changed: set[str] | None = None
    if args.staged:
        changed = git_diff(["--cached", "--name-only"]) or git_diff(["--name-only"])
        crates = crates_for(changed)
        if not crates:
            print("no crate documents changed in this commit")
            return 0
    elif args.diff_base:
        changed = git_diff([], base=args.diff_base)
        crates = crates_for(changed)
        if not crates:
            print(f"no crate documents changed against {args.diff_base}")
            return 0
    elif args.all:
        crates = discover_crates()
    elif args.crate:
        crates = [c if c.is_absolute() else REPO / c for c in args.crate]
    else:
        parser.error("choose --all or at least one --crate")

    if args.grade:
        for crate in crates:
            print(f"{compute_grade(crate)}\t{crate.relative_to(REPO)}")
        return 0

    only = set(args.lane) if args.lane else None
    # --all and --crate audit every lane; diff mode (--staged/--diff-base) audits only
    # the documents the change touched.
    full = args.all or bool(args.crate)
    if args.summary:
        from collections import Counter

        counts: Counter[str] = Counter()
        for crate in crates:
            if (crate / "Cargo.toml").is_file():
                for f_ in run_crate(crate, levels, changed, only, full):
                    counts[f_.rule] += 1
        for rule, n in counts.most_common():
            print(f"{rule}\t{levels.get(rule, '?')}\t{n}")
        print(f"crates scanned: {len(crates)}, findings: {sum(counts.values())}")
        return 0

    failures = 0
    for crate in crates:
        if not (crate / "Cargo.toml").is_file():
            print(f"not a crate: {crate}", file=sys.stderr)
            failures += 1
            continue
        for finding in run_crate(crate, levels, changed, only, full):
            print(finding.render())
            if finding.level == "MUST":
                failures += 1
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
