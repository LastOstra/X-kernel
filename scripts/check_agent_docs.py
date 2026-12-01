#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
# See LICENSES for license details.

"""Check agent-facing documentation for drift from the tree it describes.

Errors (exit status 1):

* a Markdown link or a backticked repository path in an agent document does
  not resolve to a tracked file or directory;
* a shared skill is malformed: missing ``SKILL.md``, missing or invalid
  ``name``/``description`` frontmatter, a name that differs from its
  directory, more than ``SKILL_MAX_LINES`` lines, or no entry in the index;
* a ``make <target>`` command in ``AGENTS.md`` or a skill names a target the
  top-level Makefile does not define;
* an agent document repeats a dated toolchain pin such as
  ``cargo +nightly-<date>``; the Makefile and CI own the pin.

Warnings: a crate ``docs/design.md`` larger than the design document budget.

The check reads the working tree and ``git ls-files``; it needs Git and
Python 3, no network and no third-party modules. Run it through
``make check_agent_docs``.
"""

from __future__ import annotations

import argparse
import re
import shlex
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from urllib.parse import unquote

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

# Agent documents whose links and backticked paths must resolve.
AGENT_DOC_ROOTS = ("AGENTS.md", "docs/ai", "docs/code-guidelines")

# Documents whose `make <target>` commands must name real Makefile targets.
COMMAND_DOC_ROOTS = ("AGENTS.md", "docs/ai/skills")

SKILLS_DIR = "docs/ai/skills"
SKILL_INDEX = "docs/ai/skills/README.md"

# Agent Skills specification limits (agentskills.io).
SKILL_MAX_LINES = 500
SKILL_NAME_MAX_CHARS = 64
SKILL_DESCRIPTION_MAX_CHARS = 1024

# Size budget for one crate `docs/design.md`, enforced as a warning. The
# module-docs skill states the budget for authors (about 10k tokens, 45 KB);
# change both together.
DESIGN_DOC_BUDGET_BYTES = 45_000

# Backticked paths that name a per-crate location rather than a repository
# path, for example "update `docs/design.md`" in module documentation rules.
CRATE_RELATIVE_PATHS = frozenset({"docs/design.md", "docs/security.md"})

# Extensions of Linux source files that the MM knowledge skills cite by path.
# X-Kernel tracks no such files outside experiments, so a backticked
# `mm/memory.c` is a Linux path, not a stale one.
FOREIGN_SOURCE_SUFFIXES = frozenset({".c", ".h", ".rst"})

# Backticked tokens that start with a repository directory but are not paths:
# a Jenkins REST endpoint suffix and a Cargo `crate/feature` example.
NON_PATH_TOKENS = frozenset({"api/json", "entry/unittest"})

# Documents whose fenced code blocks run another project's Makefile (the
# Starry test harness); their inline `make ...` spans are still checked.
FOREIGN_COMMAND_DOCS = frozenset(
    {
        "docs/ai/skills/performance-analysis/references/workloads.md",
        "docs/ai/skills/test-harness/references/starry-test-harness.md",
    }
)

# ---------------------------------------------------------------------------

FENCE_RE = re.compile(r"^\s*(`{3,}|~{3,})")
CODE_SPAN_RE = re.compile(r"(`+)(.+?)(?<!`)\1(?!`)")
INLINE_LINK_RE = re.compile(r"!?\[(?:[^\]\\]|\\.)*\]\(\s*(<[^>]*>|[^)\s]+)(?:\s+[\"'(][^)]*)?\s*\)")
REFERENCE_DEF_RE = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*(<[^>]*>|\S+)")
HTML_ANCHOR_RE = re.compile(r"<a\s+(?:[^>]*\s)?(?:id|name)\s*=\s*[\"']([^\"']+)[\"']", re.I)
HEADING_RE = re.compile(r"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$")
URL_SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")
LINE_SUFFIX_RE = re.compile(r":\d+(?:-\d+)?$")
SKILL_NAME_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
MAKE_TARGET_RE = re.compile(r"^([A-Za-z0-9_.-][A-Za-z0-9_. -]*?)\s*::?(?![=:])")
PINNED_TOOLCHAIN_RE = re.compile(r"\+nightly-\d{4}-\d{2}-\d{2}\b")
ENV_ASSIGNMENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
# Characters that mark a token as a pattern, placeholder or non-path.
NON_PATH_CHARS = set("<>*?[]$=~()|,;'\"\\@#")


@dataclass
class Report:
    errors: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)

    def error(self, path: str, line: int | None, message: str) -> None:
        self.errors.append(f"{_location(path, line)}: error: {message}")

    def warning(self, path: str, line: int | None, message: str) -> None:
        self.warnings.append(f"{_location(path, line)}: warning: {message}")


def _location(path: str, line: int | None) -> str:
    return f"{path}:{line}" if line else path


@dataclass
class Tree:
    """Tracked files of the checkout and every directory that contains one."""

    root: Path
    files: frozenset[str]
    dirs: frozenset[str]

    @classmethod
    def load(cls, root: Path) -> "Tree":
        # Tracked files, not the filesystem: untracked local files must not
        # hide a reference that is broken in the commit.
        output = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z"],
            check=True,
            capture_output=True,
        ).stdout.decode()
        files = {name for name in output.split("\0") if name}
        # `git ls-files` lists deleted-but-unstaged files; drop them.
        files = {name for name in files if (root / name).exists() or (root / name).is_symlink()}
        dirs = {""}
        for name in files:
            parent = PurePosixPath(name).parent
            while str(parent) != ".":
                dirs.add(str(parent))
                parent = parent.parent
        return cls(root, frozenset(files), frozenset(dirs))

    def exists(self, path: str) -> bool:
        return path in self.files or path in self.dirs

    def is_ignored(self, path: str) -> bool:
        """Whether Git ignores the path, i.e. it names a generated file."""
        try:
            result = subprocess.run(
                ["git", "-C", str(self.root), "check-ignore", "-q", "--no-index", path],
                check=False,
                capture_output=True,
            )
        except OSError:
            return False
        return result.returncode == 0

    def docs_under(self, roots: tuple[str, ...]) -> list[str]:
        selected = []
        for name in sorted(self.files):
            if not name.endswith(".md"):
                continue
            if any(name == root or name.startswith(root + "/") for root in roots):
                selected.append(name)
        return selected

    def top_level(self) -> frozenset[str]:
        return frozenset(name.split("/", 1)[0] for name in self.files)


def normalize(path: PurePosixPath) -> str | None:
    """Collapse `.` and `..`; return None when the path leaves the repository."""
    parts: list[str] = []
    for part in path.parts:
        if part in ("", "."):
            continue
        if part == "..":
            if not parts:
                return None
            parts.pop()
        else:
            parts.append(part)
    return "/".join(parts)


@dataclass
class Line:
    number: int
    text: str
    in_fence: bool


def scan_lines(text: str) -> list[Line]:
    """Split a Markdown file into lines, marking those inside fenced blocks."""
    lines = []
    fence: str | None = None
    for number, raw in enumerate(text.splitlines(), start=1):
        match = FENCE_RE.match(raw)
        if fence is None:
            if match:
                fence = match.group(1)
                lines.append(Line(number, raw, True))
                continue
            lines.append(Line(number, raw, False))
        else:
            lines.append(Line(number, raw, True))
            if match and match.group(1)[0] == fence[0] and len(match.group(1)) >= len(fence):
                if raw.strip() == match.group(1) or raw.strip().strip(fence[0]) == "":
                    fence = None
    return lines


def heading_anchors(text: str) -> set[str]:
    """Anchors a Markdown renderer generates for the headings of a file."""
    anchors: set[str] = set()
    counts: dict[str, int] = {}
    for line in scan_lines(text):
        if line.in_fence:
            anchors.update(HTML_ANCHOR_RE.findall(line.text))
            continue
        anchors.update(HTML_ANCHOR_RE.findall(line.text))
        match = HEADING_RE.match(line.text)
        if not match:
            continue
        title = CODE_SPAN_RE.sub(lambda m: m.group(2), match.group(2))
        title = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", title)
        slug = re.sub(r"[^\w\- ]", "", title.lower()).replace(" ", "-")
        seen = counts.get(slug, 0)
        counts[slug] = seen + 1
        anchors.add(slug if seen == 0 else f"{slug}-{seen}")
    return anchors


def expand_braces(token: str) -> list[str]:
    """Expand one `{a,b}` group, as in `docs/{design,security}.md`."""
    match = re.search(r"\{([^{}]*)\}", token)
    if not match or "," not in match.group(1):
        return [token]
    head, tail = token[: match.start()], token[match.end() :]
    return [head + choice + tail for choice in match.group(1).split(",")]


class DocChecker:
    def __init__(self, tree: Tree, report: Report) -> None:
        self.tree = tree
        self.report = report
        self.top_level = tree.top_level()
        self._anchor_cache: dict[str, set[str]] = {}

    def anchors(self, path: str) -> set[str]:
        if path not in self._anchor_cache:
            text = (self.tree.root / path).read_text(encoding="utf-8", errors="replace")
            self._anchor_cache[path] = heading_anchors(text)
        return self._anchor_cache[path]

    def check(self, doc: str) -> None:
        text = (self.tree.root / doc).read_text(encoding="utf-8", errors="replace")
        doc_dir = PurePosixPath(doc).parent
        skill_root = self.skill_root(doc)
        for line in scan_lines(text):
            if PINNED_TOOLCHAIN_RE.search(line.text):
                self.report.error(
                    doc,
                    line.number,
                    "dated toolchain pin; use the make target that owns it (for example `make fmt`)",
                )
            if line.in_fence:
                continue
            spans = [match.group(2).strip() for match in CODE_SPAN_RE.finditer(line.text)]
            prose = CODE_SPAN_RE.sub("``", line.text)
            targets = [m.group(1) for m in INLINE_LINK_RE.finditer(prose)]
            definition = REFERENCE_DEF_RE.match(prose)
            if definition:
                targets.append(definition.group(1))
            for target in targets:
                self.check_link(doc, doc_dir, line.number, target)
            for span in spans:
                for token in expand_braces(span):
                    self.check_code_path(doc, doc_dir, skill_root, line.number, token)

    @staticmethod
    def skill_root(doc: str) -> PurePosixPath | None:
        parts = PurePosixPath(doc).parts
        prefix = PurePosixPath(SKILLS_DIR).parts
        if len(parts) > len(prefix) + 1 and parts[: len(prefix)] == prefix:
            return PurePosixPath(*parts[: len(prefix) + 1])
        return None

    def check_link(self, doc: str, doc_dir: PurePosixPath, line: int, target: str) -> None:
        target = target.strip("<>")
        if not target or URL_SCHEME_RE.match(target) or target.startswith("//"):
            return
        path_part, _, anchor = target.partition("#")
        path_part = unquote(path_part.split("?", 1)[0])
        if path_part:
            base = PurePosixPath() if path_part.startswith("/") else doc_dir
            resolved = normalize(base / path_part.lstrip("/"))
            if resolved is None or not self.tree.exists(resolved):
                self.report.error(doc, line, f"link target `{target}` does not exist")
                return
        else:
            resolved = doc
        if anchor and resolved.endswith(".md") and resolved in self.tree.files:
            if unquote(anchor).lower() not in {a.lower() for a in self.anchors(resolved)}:
                self.report.error(doc, line, f"link anchor `{target}` matches no heading")

    def check_code_path(
        self,
        doc: str,
        doc_dir: PurePosixPath,
        skill_root: PurePosixPath | None,
        line: int,
        token: str,
    ) -> None:
        token = LINE_SUFFIX_RE.sub("", token)
        if token in NON_PATH_TOKENS or not self.looks_like_repo_path(token):
            return
        relative = token[2:] if token.startswith("./") else token
        first = relative.split("/", 1)[0]
        if relative.startswith("../"):
            resolved = normalize(doc_dir / relative)
        elif first in self.top_level:
            if relative in CRATE_RELATIVE_PATHS:
                return
            resolved = normalize(PurePosixPath(relative))
        elif self.tree.exists(normalize(doc_dir / first) or ""):
            resolved = normalize(doc_dir / relative)
        elif skill_root is not None and self.tree.exists(normalize(skill_root / first) or ""):
            resolved = normalize(skill_root / relative)
        else:
            # Not anchored in this repository: a path in Linux, the test
            # harness, or a crate-relative path such as `src/lib.rs`.
            return
        if resolved is None:
            self.report.error(doc, line, f"path `{token}` leaves the repository")
        elif not self.tree.exists(resolved.rstrip("/")) and not self.tree.is_ignored(resolved):
            self.report.error(doc, line, f"path `{token}` does not exist")

    @staticmethod
    def looks_like_repo_path(token: str) -> bool:
        if "/" not in token or token.startswith("/") or "..." in token:
            return False
        if any(char.isspace() or char in NON_PATH_CHARS for char in token):
            return False
        if "://" in token or ":" in token or "{" in token:
            return False
        if PurePosixPath(token).suffix in FOREIGN_SOURCE_SUFFIXES:
            return False
        return True


# ---------------------------------------------------------------------------
# Skills
# ---------------------------------------------------------------------------


def parse_frontmatter(lines: list[str]) -> dict[str, str] | None:
    """Parse the top-level scalar keys of a YAML frontmatter block.

    Supports plain, quoted, and block (`|`, `>`) scalars, which is all the
    Agent Skills fields need, so the check does not depend on PyYAML.
    """
    if not lines or lines[0].strip() != "---":
        return None
    try:
        end = next(i for i in range(1, len(lines)) if lines[i].strip() == "---")
    except StopIteration:
        return None
    fields: dict[str, str] = {}
    key: str | None = None
    block: list[str] = []
    folded = False

    def flush() -> None:
        if key is not None and block:
            joined = (" " if folded else "\n").join(part.strip() for part in block)
            fields[key] = joined.strip()

    for raw in lines[1:end]:
        match = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", raw)
        if match and not raw[0].isspace():
            flush()
            key, value = match.group(1), match.group(2).strip()
            block = []
            folded = value.startswith(">")
            if value[:1] in ("|", ">"):
                continue
            if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                value = value[1:-1]
            fields[key] = value
            key = None if value else key
        elif key is not None:
            block.append(raw)
    flush()
    return fields


def check_skills(tree: Tree, report: Report) -> None:
    skill_dirs = sorted(
        {
            name.split("/")[3]
            for name in tree.files
            if name.startswith(SKILLS_DIR + "/") and name.count("/") >= 4
        }
    )
    index_text = ""
    if SKILL_INDEX in tree.files:
        index_text = (tree.root / SKILL_INDEX).read_text(encoding="utf-8")
    for skill in skill_dirs:
        entry = f"{SKILLS_DIR}/{skill}/SKILL.md"
        if entry not in tree.files:
            report.error(f"{SKILLS_DIR}/{skill}", None, "skill directory has no SKILL.md")
            continue
        if f"`{skill}/`" not in index_text:
            report.error(SKILL_INDEX, None, f"skill `{skill}/` is not listed in the index")
        lines = (tree.root / entry).read_text(encoding="utf-8").splitlines()
        if len(lines) > SKILL_MAX_LINES:
            report.error(entry, None, f"{len(lines)} lines; skills must stay within {SKILL_MAX_LINES}")
        fields = parse_frontmatter(lines)
        if fields is None:
            report.error(entry, 1, "missing YAML frontmatter with `name` and `description`")
            continue
        name = fields.get("name", "")
        if not name:
            report.error(entry, 1, "frontmatter has no `name`")
        elif name != skill:
            report.error(entry, 1, f"frontmatter name `{name}` differs from directory `{skill}`")
        elif len(name) > SKILL_NAME_MAX_CHARS or not SKILL_NAME_RE.match(name):
            report.error(entry, 1, f"frontmatter name `{name}` is not lowercase-hyphenated")
        description = fields.get("description", "")
        if not description:
            report.error(entry, 1, "frontmatter has no `description`")
        elif len(description) > SKILL_DESCRIPTION_MAX_CHARS:
            report.error(
                entry,
                1,
                f"description has {len(description)} characters; the limit is {SKILL_DESCRIPTION_MAX_CHARS}",
            )


# ---------------------------------------------------------------------------
# Make targets
# ---------------------------------------------------------------------------


def makefile_targets(tree: Tree) -> set[str]:
    targets: set[str] = set()
    makefile = tree.root / "Makefile"
    if not makefile.exists():
        return targets
    for raw in makefile.read_text(encoding="utf-8").splitlines():
        if raw.startswith(("\t", " ", "#")):
            continue
        match = MAKE_TARGET_RE.match(raw)
        if match:
            targets.update(name for name in match.group(1).split() if "%" not in name)
    return targets


def make_invocations(command: str) -> list[list[str]]:
    """Target lists of top-level `make` invocations in one shell line."""
    command = command.split(" #", 1)[0]
    invocations = []
    for segment in re.split(r"&&|\|\||[;|]", command):
        try:
            words = shlex.split(segment)
        except ValueError:
            continue
        while words and (ENV_ASSIGNMENT_RE.match(words[0]) or words[0] in ("$", "sudo", "time", "env")):
            words.pop(0)
        if words[:1] == ["stdbuf"]:
            words = [w for w in words[1:] if not w.startswith("-")]
        if not words or words[0] != "make":
            continue
        args = words[1:]
        if any(arg in ("-C", "-f", "--directory", "--file") or arg.startswith(("-C", "-f")) for arg in args):
            continue  # another Makefile
        targets = []
        for arg in args:
            if arg.startswith("-") or ENV_ASSIGNMENT_RE.match(arg):
                continue
            if not re.fullmatch(r"[A-Za-z0-9_.-]+", arg):
                targets = []  # placeholder or prose such as `make <target>`
                break
            targets.append(arg)
        if targets:
            invocations.append(targets)
    return invocations


def check_make_targets(tree: Tree, report: Report) -> None:
    targets = makefile_targets(tree)
    if not targets:
        report.error("Makefile", None, "no targets found; cannot check documented commands")
        return
    for doc in tree.docs_under(COMMAND_DOC_ROOTS):
        text = (tree.root / doc).read_text(encoding="utf-8", errors="replace")
        foreign_block = False
        for line in scan_lines(text):
            commands: list[str] = []
            if line.in_fence:
                if doc in FOREIGN_COMMAND_DOCS:
                    continue
                if FENCE_RE.match(line.text):
                    foreign_block = False
                    continue
                stripped = line.text.strip()
                # A block that changes directory runs another project's make.
                if re.match(r"^(\$\s*)?(cd|pushd)\s", stripped):
                    foreign_block = True
                if not foreign_block and not re.search(r"\b(cd|pushd)\s", stripped):
                    commands.append(stripped)
            else:
                commands = [
                    match.group(2).strip()
                    for match in CODE_SPAN_RE.finditer(line.text)
                    if match.group(2).strip().startswith("make ")
                ]
            for command in commands:
                for invocation in make_invocations(command):
                    for target in invocation:
                        if target not in targets:
                            report.error(doc, line.number, f"`make {target}`: no such Makefile target")


# ---------------------------------------------------------------------------
# Design documents
# ---------------------------------------------------------------------------


def check_design_docs(tree: Tree, report: Report) -> None:
    for name in sorted(tree.files):
        if not name.endswith("/docs/design.md"):
            continue
        size = (tree.root / name).stat().st_size
        if size > DESIGN_DOC_BUDGET_BYTES:
            report.warning(
                name,
                None,
                f"{size} bytes exceeds the {DESIGN_DOC_BUDGET_BYTES}-byte design.md budget; "
                "see the module-docs skill",
            )


# ---------------------------------------------------------------------------


def run(root: Path) -> Report:
    tree = Tree.load(root)
    report = Report()
    checker = DocChecker(tree, report)
    for doc in tree.docs_under(AGENT_DOC_ROOTS):
        checker.check(doc)
    check_skills(tree, report)
    check_make_targets(tree, report)
    check_design_docs(tree, report)
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="repository root (default: this script's checkout)",
    )
    parser.add_argument("--no-warnings", action="store_true", help="print errors only")
    args = parser.parse_args(argv)

    try:
        report = run(args.root.resolve())
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"check_agent_docs: needs a Git checkout: {error}", file=sys.stderr)
        return 2
    if not args.no_warnings:
        for message in report.warnings:
            print(message)
    for message in report.errors:
        print(message)
    print(
        f"check_agent_docs: {len(report.errors)} error(s), {len(report.warnings)} warning(s)",
        file=sys.stderr,
    )
    return 1 if report.errors else 0


if __name__ == "__main__":
    sys.exit(main())
