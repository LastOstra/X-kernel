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
import re
import sys
from dataclasses import dataclass
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent
REPO = SCRIPT.parents[3]
EXECUTORS = SCRIPT / "rule-executors.tsv"
CHECKS = {
    "QR": SCRIPT / "requirements-doc-checks.tsv",
    "DD": SCRIPT / "design-doc-checks.tsv",
    "SD": SCRIPT / "security-doc-checks.tsv",
    "RD": SCRIPT / "rustdoc-checks.tsv",
}
VALID_EXECUTORS = {"script", "ai", "clippy", "rustdoc"}

LANES = {
    "QR": ("docs/requirements.md", "IR", "AR", "SR"),
    "DD": ("docs/design.md", "D", "", ""),
    "SD": ("docs/security.md", "T", "I", "F"),
    "RD": ("rustdoc", "", "", ""),
}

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
PRELUDE = {
    "Arc", "Option", "Result", "Self", "Box", "Pin", "Weak", "NonNull", "MaybeUninit",
    "KBox", "ManuallyDrop", "Vec", "String", "Cow", "Cell", "RefCell", "PhantomData",
    "PhantomPinned", "SpinNoIrq", "SpinLock", "SpinNoPreempt", "SpinRaw", "Mutex",
    "RwLock", "AtomicUsize", "AtomicBool", "AtomicU64", "AtomicI64", "NonZeroUsize",
    "Iterator", "Default", "Send", "Sync", "Drop", "Fn", "FnMut", "FnOnce",
}
DEPENDENCY_HINTS = {"aarch64", "aarch64-pmuv3", "acpi", "acpi-rs", "addr2line", "aead", "aead_throughput", "aes", "alloc-engine", "allocator", "anon", "anon_inodefs", "arm-gic-driver", "arm_gic_driver", "arm_pl011", "arm_pl031", "arrayvec", "async-channel", "authors", "backtrace", "bitflags", "bitmaps", "block", "boot-info", "boot_info", "bpffs", "buddy_stress", "buddy_system_allocator", "bytemuck", "ccm", "cfg-if", "cgroup-test", "cgroup2fs", "char_driver", "chrono", "cipher", "cipher_throughput", "clap", "cmac", "collections", "console-driver", "console_driver", "cpumask", "crate_interface", "criterion", "crypto-bigint", "crypto-primes", "ctr", "curve25519-dalek", "deferred-fault-probe", "define-simple-interfaces", "der", "derive_more", "des", "devfs", "devpts", "dice-driver", "dice_driver", "digest", "display", "documentation", "driver-os-api", "driver-os-api-xkernel", "driver_base", "driver_os_api", "driver_os_api_xkernel", "drm-gem-close-regression", "drm-identity-regression", "drm-mode-regression", "drm-render-node-regression", "drm-set-property-regression", "drm-sync-regression", "drmdevice", "ecdsa", "ed25519-dalek", "edition", "elliptic-curve", "embedded-io", "entropy", "entry", "enum_dispatch", "env_logger", "etherparse", "evdev-regression", "event-listener", "fat", "fatfs", "fbdevice", "fd-slots-host", "fdt_parse", "ffi_equivalence", "filemap", "firmware-handoff", "firmware_handoff", "fs_block", "fs_boot", "fs_context", "futures-util", "fwnode", "ghash", "gicv3_nmi_attribute", "gimli", "hash_throughput", "hashbrown", "hello-uapp", "hex", "hexagon", "hmac", "hwrng", "impl-simple-interfaces", "input", "inputdev", "int_ratio", "intrusive-collections", "iov_iter", "irq-driver", "irq-types", "irq-work-host", "irq_driver", "irq_types", "kaddr_layout", "kalloc", "kalloc-types", "karch", "kbandwidth", "kbpf", "kbuild_config", "kcgroup", "kclass", "kcompletion", "kcompletion-host", "kcpu", "kcpu_id_map", "kcpu_slot", "kcred", "kdevice", "kdevice-uevent", "kdevice_uevent", "kdma", "kdriver", "kernel-boot", "kernel-elf-loader", "kernel-elf-parser", "kernel-image-metadata", "kernel_boot", "kernel_elf_loader", "kerrno", "kexec", "kext4", "kfd", "kfd_objects", "kfeat", "kfinalize", "kfutex", "khal", "kidentity", "kiface", "kiface-console-api", "kiface-cpu-api", "kiface-irq-context-api", "kiface-logging-api", "kiface-mm-api", "kiface-task-api", "kiface-task-wait-api", "kiface-time-api", "kio", "kipi", "kirq", "kirq-action-chain-models", "klazy", "klockstat", "klockstat-macros", "klogger", "kmutex", "knet", "kns", "kplat", "kplat-aarch64", "kplat-loongarch64", "kplat-macros", "kplat-riscv64", "kplat-x86_64", "kpm", "kpoll", "kprocess", "kquota", "krcu", "krcu-core", "krcu-list", "krcu-list-kernel-tests", "kresources", "krlimit", "krtmutex", "kruntime", "ksched", "kseccomp", "ksignal", "kspin", "ksync", "ksyscall", "ktask", "ktask-types", "ktime", "ktime_types", "ktimer", "ktimer-core", "ktimer_core", "ktracepoint", "ktracing", "ktty", "kuaccess", "kvfs", "kvirtiodrivers", "kvmm", "kvmm-api", "kworkerpool_ng", "kworkng", "kworkqueue_ng", "kxarray", "kxarray-kernel-tests", "lazy_static", "lazyinit", "license", "linkme", "linux-raw-sys", "linux_sysno", "lock_api", "log", "mac_kdf_throughput", "macros", "md5", "memacct", "memaddr", "memchr", "memfs", "memoffset", "memspace", "mini-oci", "multiboot2", "net", "num_enum", "oci-test-init", "opensbi-rt", "osvm", "ouroboros", "ownership", "p192", "p224", "p256", "p384", "p521", "page-meta", "page_table", "pagecache", "parser_bench", "paste", "pbkdf2", "pci", "pipefs", "pkcs1", "pkcs8", "pkix_anchor_nc", "pkix_stitch", "portable-atomic", "posix-bpf", "posix-fs", "posix-ipc", "posix-mm", "posix-net", "posix-process", "posix-types", "postcard", "procfs", "publication", "rand", "rand_chacha", "rand_core", "raw-cpuid", "ringbuf", "riscv", "riscv_goldfish", "rlsf", "rs_fdtree", "rsa", "rtc-driver", "rtc_driver", "safe-mmio", "sbi-rt", "serde", "serde_repr", "sha1", "sha2", "signature", "slab", "sm2", "sm3", "sm4", "smallvec", "smoltcp", "spki", "static-keys", "strum", "subtle", "syn", "sysfs", "tasign", "task-registry-slot-probe", "tee_app1", "tee_app2", "tee_crypto", "tee_kernel", "tee_raw_sys", "tee_task_iface", "tests_address", "tests_fwnode", "tests_index", "thiserror", "time", "timer-core-bench", "timer-driver", "timer_driver", "tipc", "tipc_handle", "tock-registers", "uapp", "uart_16550", "uefi", "unexpected_cfgs", "unittest", "unittest_support", "uuid", "v9fs", "vdev", "vdev-core", "vdev-test-mmio", "vdev-uart16550", "vdev-virtio", "vdev-virtio-blk", "vdev-virtio-net", "vdev-vpl011", "virtio", "virtio-drivers", "vmobj", "vsock", "vsock_server", "watchdog", "x-kernel-fuzz", "x2apic", "x448", "x509-cert", "x86-apic", "x86-boot-common", "x86_64", "x86_64-boot-stub", "x86_64-uefi-loader", "x86_apic", "x86_boot_common", "x86_rtc", "xarray-publication-models", "xconf", "xconfig", "xcover", "xdice", "xkernel_lints", "xkmake", "xmas-elf", "xts_throughput", "zerocopy", "zeroize", "zstd"}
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
    """Parse `**QR-01 — title**` style records: id -> (line, title)."""
    out = {}
    pat = re.compile(rf"\*\*({prefix}-\d+)\s*[—-]\s*(.*?)\*\*")
    for i, line in enumerate(body, start=1):
        m = pat.search(line)
        if m:
            out[m.group(1)] = (i, m.group(2).strip())
    return out


def entry_fields(body: list[str], entry_id: str) -> dict[str, str]:
    """Fields of one record, from its heading to the next record heading."""
    pat = re.compile(rf"\*\*{re.escape(entry_id)}\b")
    start = next((i for i, l in enumerate(body) if pat.search(l)), None)
    if start is None:
        return {}
    nxt = re.compile(r"^\*\*[A-Z]{2}-\d+\s*[—-]")
    end = next((i for i in range(start + 1, len(body)) if nxt.match(body[i])), len(body))
    fields = {}
    for line in body[start + 1 : end]:
        for part in line.strip().lstrip("-").split("|"):
            m = re.match(r"\s*([A-Za-z][A-Za-z0-9 ()/._-]*?):\s*(.+)\s*$", part)
            if m:
                fields[m.group(1).strip()] = m.group(2).strip()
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
        for m in re.finditer(r"^([A-Za-z0-9_-]+)\s*=", body, re.M):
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
    for m in re.finditer(r"([A-Za-z0-9_./-]+\.rs)(?::\d+)?", text):
        target = m.group(1)
        if not (any(p == target or p.endswith("/" + target) for p in paths) or (REPO / target).exists()):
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
        if fields.get("Context") and not re.search(r"\b(IR|AR|SR)-\d+", fields["Context"]):
            ctx.add("DD-021", path, line + offset, f"{ident} Context names no requirement it serves")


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
    for m in re.finditer(r"unsafe impl\s+(?:Send|Sync)\s+for\s+(\w+)", "".join(
        p.read_text(encoding="utf-8", errors="replace") for p in src_files(ctx.crate))):
        if m.group(1) not in listed:
            ctx.add("SD-009", path, 1, f"`unsafe impl ... for {m.group(1)}` is not recorded with its target and basis")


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
    for rule, who in sorted(executors.items()):
        if who == "script" and rule not in implemented:
            problems.append(f"{rule} is tagged `script` but check_docs.py does not implement it")
        if rule in implemented and who != "script":
            problems.append(f"{rule} is implemented by check_docs.py but tagged `{who}`")
    for p in problems:
        print(p)
    print(f"{len(levels)} rules, {len(problems)} coverage problems")
    return 1 if problems else 0


def git_diff(refs: list[str]) -> set[str]:
    import subprocess

    out = subprocess.run(
        ["git", "-C", str(REPO), "diff", "--name-only", *refs],
        capture_output=True, text=True, check=False,
    )
    return {line.strip() for line in out.stdout.splitlines() if line.strip()}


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
    picked = {"QR", "DD", "SD", "RD"} if full else lanes_for(crate, changed or set(), lanes)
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
    parser.add_argument("--grade", action="store_true", help="print computed grades and exit")
    parser.add_argument("--diff-base", help="restrict checks to crates changed against this ref")
    parser.add_argument("--staged", action="store_true", help="restrict checks to staged changes")
    parser.add_argument("--summary", action="store_true", help="print per-rule counts and exit 0")
    args = parser.parse_args()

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
        changed = git_diff([args.diff_base])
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

    if args.summary:
        from collections import Counter

        counts: Counter[str] = Counter()
        for crate in crates:
            if (crate / "Cargo.toml").is_file():
                for f_ in run_crate(crate, levels, changed, only, args.crate is None):
                    counts[f_.rule] += 1
        for rule, n in counts.most_common():
            print(f"{rule}\t{levels.get(rule, '?')}\t{n}")
        print(f"crates scanned: {len(crates)}, findings: {sum(counts.values())}")
        return 0

    only = set(args.lane) if args.lane else None
    failures = 0
    for crate in crates:
        if not (crate / "Cargo.toml").is_file():
            print(f"not a crate: {crate}", file=sys.stderr)
            failures += 1
            continue
        full = args.all or bool(args.crate)
        for finding in run_crate(crate, levels, changed, only, full):
            print(finding.render())
            if finding.level == "MUST":
                failures += 1
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
