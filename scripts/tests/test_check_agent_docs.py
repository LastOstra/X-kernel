#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
# See LICENSES for license details.

"""Run with python3 -m unittest discover -s scripts/tests -p 'test_check_agent_docs.py'."""

import importlib.util
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "check_agent_docs.py"
SPEC = importlib.util.spec_from_file_location("check_agent_docs", SCRIPT)
docs = importlib.util.module_from_spec(SPEC)
# Dataclasses resolve annotations through sys.modules.
sys.modules[SPEC.name] = docs
SPEC.loader.exec_module(docs)

VALID_SKILL = """\
---
name: demo
description: >-
  Demo skill used by the checker tests.
---

# Demo
"""

BASE_FILES = {
    "Makefile": "build:\n\t@true\n\nfmt clippy:\n\t@true\nVAR := x\n",
    ".gitignore": "/.cargo/.generated.toml\n",
    ".cargo/config.toml": "",
    "core/kdemo/src/lib.rs": "",
    "core/kdemo/docs/design.md": "# Design\n",
    "docs/ai/skills/README.md": "- `demo/`: demo skill.\n",
    "docs/ai/skills/demo/SKILL.md": VALID_SKILL,
    "docs/ai/skills/demo/references/notes.md": "# Notes\n\n## Deep Section\n",
}


class CheckerTestCase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, files):
        for name, content in files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(textwrap.dedent(content))
        subprocess.run(["git", "-C", str(self.root), "add", "-A"], check=True)

    def run_check(self, agents_md, extra=None):
        files = dict(BASE_FILES)
        files["AGENTS.md"] = agents_md
        files.update(extra or {})
        self.write(files)
        return docs.run(self.root)


class PathTests(CheckerTestCase):
    def test_existing_paths_and_links_pass(self):
        report = self.run_check(
            """\
            See `core/kdemo`, `core/kdemo/src/lib.rs:12-14`, `./core/kdemo/docs/`
            and `core/kdemo/docs/{design,security}.md`.
            Read [notes](docs/ai/skills/demo/references/notes.md#deep-section).
            Generated `.cargo/.generated.toml` comes from configuration.
            """,
            {"core/kdemo/docs/security.md": "# Security\n"},
        )
        self.assertEqual(report.errors, [])

    def test_broken_link_anchor_and_backticked_path_fail(self):
        report = self.run_check(
            """\
            Read [gone](docs/missing.md) and [bad](docs/ai/skills/README.md#nope).
            The crate moved: `core/kold/src/lib.rs`.
            """
        )
        self.assertEqual(len(report.errors), 3, report.errors)
        self.assertIn("docs/missing.md", report.errors[0])
        self.assertIn("#nope", report.errors[1])
        self.assertIn("core/kold/src/lib.rs", report.errors[2])

    def test_non_paths_are_skipped(self):
        report = self.run_check(
            """\
            Skip `<crate>/docs/`, `core/*/src`, `https://example.com/a/b`,
            `mm/memory.c:do_fault`, `include/linux/mm.h`, `docs/design.md`,
            `~/code/linux`, `/proc/lock_stat`, `vm_start/vm_end`, and
            [web](https://example.com/x).

            ```text
            core/kmissing/src/lib.rs [link](nowhere.md)
            ```
            """
        )
        self.assertEqual(report.errors, [])

    def test_skill_relative_paths_resolve_against_skill_root(self):
        report = self.run_check(
            "# Agents\n",
            {
                "docs/ai/skills/demo/references/more.md": (
                    "See `references/notes.md` and `references/absent.md`.\n"
                ),
            },
        )
        self.assertEqual(len(report.errors), 1, report.errors)
        self.assertIn("references/absent.md", report.errors[0])


    def test_dated_toolchain_pin_fails(self):
        report = self.run_check("```bash\ncargo +nightly-2026-01-02 fmt --all\n```\n")
        self.assertEqual(len(report.errors), 1, report.errors)
        self.assertIn("toolchain pin", report.errors[0])


class SkillTests(CheckerTestCase):
    def test_missing_frontmatter_fails(self):
        report = self.run_check("# Agents\n", {"docs/ai/skills/demo/SKILL.md": "# Demo\n"})
        self.assertEqual(len(report.errors), 1)
        self.assertIn("frontmatter", report.errors[0])

    def test_name_must_match_directory(self):
        skill = VALID_SKILL.replace("name: demo", "name: other")
        report = self.run_check("# Agents\n", {"docs/ai/skills/demo/SKILL.md": skill})
        self.assertEqual(len(report.errors), 1)
        self.assertIn("differs from directory", report.errors[0])

    def test_empty_description_and_length_limit_fail(self):
        skill = "---\nname: demo\ndescription:\n---\n" + "line\n" * docs.SKILL_MAX_LINES
        report = self.run_check("# Agents\n", {"docs/ai/skills/demo/SKILL.md": skill})
        messages = "\n".join(report.errors)
        self.assertIn("lines; skills must stay within", messages)
        self.assertIn("no `description`", messages)

    def test_unindexed_skill_fails(self):
        report = self.run_check("# Agents\n", {"docs/ai/skills/README.md": "# Skills\n"})
        self.assertEqual(len(report.errors), 1)
        self.assertIn("not listed in the index", report.errors[0])


class MakeTargetTests(CheckerTestCase):
    def test_documented_targets_must_exist(self):
        report = self.run_check(
            """\
            Run `make build` or `make UNITTEST=y fmt`; never `make <target>`.

            ```bash
            cp a .config && make clippy
            stdbuf -oL -eL make build
            make -C uapps/demo all
            make bogus
            ```
            """
        )
        self.assertEqual(len(report.errors), 1, report.errors)
        self.assertIn("make bogus", report.errors[0])

    def test_blocks_after_cd_are_foreign(self):
        report = self.run_check(
            """\
            ```bash
            cd ../harness
            make harness-only
            ```
            """
        )
        self.assertEqual(report.errors, [])


class DesignBudgetTests(CheckerTestCase):
    def test_oversized_design_doc_only_warns(self):
        budget = docs.DESIGN_DOC_BUDGET_BYTES
        report = self.run_check(
            "# Agents\n", {"core/kdemo/docs/design.md": "x" * (budget + 1)}
        )
        self.assertEqual(report.errors, [])
        self.assertEqual(len(report.warnings), 1)
        self.assertIn("core/kdemo/docs/design.md", report.warnings[0])


if __name__ == "__main__":
    unittest.main()
