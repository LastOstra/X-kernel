#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
# See LICENSES for license details.

"""Run with python3 -m unittest discover -s scripts/tests -p 'test_xreview_cli.py'.

Drives scripts/xreview.py in a scratch git repository against a local stub
of the xreview kit API. Nothing touches the network.
"""

import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "xreview.py"
EMAIL = "  Agent.Smith@Example.COM "
AUTHOR_KEY = hashlib.sha256(b"agent.smith@example.com").hexdigest()
TOKEN_MARK = "SeCrEtToKeN"
BRANCH = "feat/foo"


class StubXreview:
    """The kit endpoints, enough to tell registrations and revisions apart."""

    def __init__(self):
        self.requests = []
        self.kits = {}
        self.forced = None  # (status, body, headers) answered to every call
        stub = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                stub.handle(self)

            def do_POST(self):
                stub.handle(self)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(
            target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
        ).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def handle(self, h):
        url = urllib.parse.urlsplit(h.path)
        length = int(h.headers.get("Content-Length") or 0)
        body = json.loads(h.rfile.read(length)) if length else None
        self.requests.append({
            "method": h.command,
            "path": url.path,
            "query": dict(urllib.parse.parse_qsl(url.query)),
            "headers": dict(h.headers),
            "body": body,
        })
        status, reply, headers = self.forced or self.route(h, url, body)
        data = json.dumps(reply).encode()
        h.send_response(status)
        for name, value in {"Content-Type": "application/json", **headers}.items():
            h.send_header(name, value)
        h.send_header("Content-Length", str(len(data)))
        h.end_headers()
        h.wfile.write(data)

    def route(self, h, url, body):
        parts = url.path.removeprefix("/api/v1/kits").strip("/").split("/")
        missing = (404, {"detail": "kit not found", "code": "not_found"}, {})
        if parts == [""] and h.command == "POST":
            kit_id = f"kit-{len(self.kits) + 1:010d}"
            token = f"{TOKEN_MARK}{len(self.kits) + 1}"
            self.kits[kit_id] = {"token": token, "body": body, "revisions": 0}
            return 201, {
                "kit_id": kit_id,
                "token": token,
                "received_at": "2026-12-03T00:00:00+00:00",
                "redaction": {"local": body.get("local_redactions"), "server": 0, "status": "clean"},
                "trailer": f"Intent: {kit_id}",
            }, {}
        if parts == [""] and h.command == "GET":
            q = dict(urllib.parse.parse_qsl(url.query))
            kits = [
                {"kit_id": k, "received_at": "t", "bound_pr": None, "revisions": v["revisions"]}
                for k, v in reversed(self.kits.items())
                if v["body"]["branch"] == q.get("branch")
                and v["body"]["author_key"] == q.get("author_key")
            ]
            return 200, {"kits": kits}, {}
        kit = self.kits.get(parts[0])
        if not kit or h.headers.get("Authorization") != f"Bearer {kit['token']}":
            return missing
        if len(parts) == 1 and h.command == "GET":
            return 200, {"kit_id": parts[0], "bound_pr": kit.get("bound_pr"),
                         "revisions": kit["revisions"]}, {}
        if parts[1:] == ["revisions"] and h.command == "POST":
            kit["revisions"] += 1
            return 201, {"kit_id": parts[0], "rev": kit["revisions"],
                         "redaction": {"server": 0, "status": "clean"}}, {}
        return missing


class XreviewCliTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.root)
        self.stub = StubXreview()
        self.addCleanup(self.stub.close)
        home = self.root / "home"
        home.mkdir()
        # Only these variables reach the script: no proxies, no user config.
        self.env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / ".config"),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CEILING_DIRECTORIES": str(self.root),
            "XREVIEW_URL": self.stub.url,
            "LC_ALL": "C.UTF-8",
        }
        self.repo = self.root / "repo"
        self.git("init", "-q", "-b", "main", str(self.repo), cwd=self.root)
        self.git("config", "user.email", EMAIL)
        self.git("config", "user.name", "t")
        self.git("remote", "add", "origin", "git@gitee.com:someone/x-kernel.git")
        self.git("remote", "add", "upstream", "https://gitee.com/openkylin/x-kernel.git")
        self.git("commit", "-q", "--allow-empty", "-m", "init")
        self.git("checkout", "-q", "-b", BRANCH)

    def git(self, *args, cwd=None):
        return subprocess.run(
            ["git", *args], cwd=cwd or self.repo, env=self.env,
            capture_output=True, text=True, check=True,
        ).stdout.strip()

    def config(self, key):
        return subprocess.run(
            ["git", "config", "--get", f"branch.{BRANCH}.{key}"], cwd=self.repo,
            env=self.env, capture_output=True, text=True,
        ).stdout.strip()

    def run_cli(self, *args, text="Fix the scheduler stall on aarch64.", cwd=None, env=None):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "intent", *args], cwd=cwd or self.repo,
            env={**self.env, **(env or {})}, input=text, capture_output=True, text=True,
        )
        self.assertNotIn(TOKEN_MARK, result.stdout + result.stderr)
        return result

    def posts(self):
        return [r for r in self.stub.requests if r["method"] == "POST"]

    def test_register_stores_kit_in_branch_config(self):
        result = self.run_cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.config("xreviewKit"), "kit-0000000001")
        self.assertEqual(self.config("xreviewKitToken"), f"{TOKEN_MARK}1")
        self.assertRegex(self.config("xreviewKitAt"), r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertEqual(self.config("xreviewKitRevs"), "0")
        self.assertIn('registered kit-0000000001 for feat/foo', result.stdout)
        self.assertIn('"Intent: kit-0000000001"', result.stdout)
        body = self.posts()[0]["body"]
        self.assertEqual(body["repo"], "openkylin/x-kernel")
        self.assertEqual(body["branch"], BRANCH)
        self.assertEqual(body["source"], "agent-skill")
        self.assertEqual(body["author_key"], AUTHOR_KEY)
        self.assertEqual(body["text"], "Fix the scheduler stall on aarch64.")
        self.assertEqual(body["local_redactions"], 0)

    def test_client_header_on_every_call(self):
        self.run_cli()
        self.run_cli("--show")
        self.run_cli("--show", env={"XREVIEW_CLIENT": "claude-code/9"})
        clients = [r["headers"]["X-Xreview-Client"] for r in self.stub.requests]
        self.assertEqual(clients, ["x-kernel-scripts/1"] * 3 + ["claude-code/9"])

    def test_second_call_adds_a_revision(self):
        self.run_cli()
        result = self.run_cli("--reason", "narrowed by ops@example.com", text="Only fix arm64.")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("revision 1 recorded on kit-0000000001", result.stdout)
        self.assertEqual(self.config("xreviewKitRevs"), "1")
        last = self.stub.requests[-1]
        self.assertEqual(last["path"], "/api/v1/kits/kit-0000000001/revisions")
        self.assertEqual(last["headers"]["Authorization"], f"Bearer {TOKEN_MARK}1")
        self.assertEqual(last["body"]["text"], "Only fix arm64.")
        self.assertEqual(last["body"]["reason"], "narrowed by [redacted]")
        self.assertEqual(last["body"]["local_redactions"], 1)
        self.assertEqual(len(self.stub.kits), 1)

    def test_file_option_reads_the_request(self):
        path = self.root / "request.txt"
        path.write_text("From a file.\n")
        result = self.run_cli("--file", str(path), text="")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts()[0]["body"]["text"], "From a file.")

    def test_show(self):
        result = self.run_cli("--show")
        self.assertEqual(result.returncode, 0)
        self.assertIn("no kit on feat/foo", result.stdout)
        self.assertEqual(self.stub.requests, [])
        self.run_cli()
        self.run_cli(text="again")
        self.stub.kits["kit-0000000001"]["bound_pr"] = 1567
        result = self.run_cli("--show")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            result.stdout.strip(),
            "intent: kit-0000000001 on feat/foo: 1 revision(s), bound to PR !1567.",
        )
        self.assertEqual(self.stub.requests[-1]["headers"]["Authorization"], f"Bearer {TOKEN_MARK}1")

    def test_lost_token_registers_again(self):
        self.run_cli()
        self.git("config", "--unset", f"branch.{BRANCH}.xreviewKitToken")
        result = self.run_cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("kit-0000000001 has no token stored here", result.stdout)
        self.assertIn("registered kit-0000000002", result.stdout)
        self.assertEqual(self.config("xreviewKit"), "kit-0000000002")
        self.assertEqual(self.config("xreviewKitToken"), f"{TOKEN_MARK}2")

    def test_rejected_token_registers_again(self):
        self.run_cli()
        self.git("config", f"branch.{BRANCH}.xreviewKitToken", "stale")
        result = self.run_cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("rejects the token of kit-0000000001", result.stdout)
        self.assertEqual(self.config("xreviewKit"), "kit-0000000002")

    def test_lookup_finds_kit_lost_from_config(self):
        self.run_cli()
        self.git("config", "--remove-section", f"branch.{BRANCH}")
        self.stub.requests.clear()
        result = self.run_cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        lookup = self.stub.requests[0]
        self.assertEqual((lookup["method"], lookup["path"]), ("GET", "/api/v1/kits"))
        self.assertEqual(lookup["query"], {
            "repo": "openkylin/x-kernel", "branch": BRANCH, "author_key": AUTHOR_KEY,
        })
        self.assertIn("kit-0000000001 has no token stored here", result.stdout)
        self.assertEqual(self.config("xreviewKit"), "kit-0000000002")

    def test_unreachable_xreview_warns_and_exits_zero(self):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        for args in ((), ("--show",)):
            if args:
                self.git("config", f"branch.{BRANCH}.xreviewKit", "kit-0000000009")
                self.git("config", f"branch.{BRANCH}.xreviewKitToken", "t")
            result = self.run_cli(*args, env={"XREVIEW_URL": f"http://127.0.0.1:{port}"})
            self.assertEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertRegex(result.stderr, r"^warning: intent: xreview unreachable; skipped\.\n$")

    def test_rate_limit_and_server_errors_are_skipped(self):
        cases = [
            ((429, {"detail": "slow down", "code": "rate_limited"}, {"Retry-After": "30"}),
             "HTTP 429, retry after 30s"),
            ((503, {"detail": "down", "code": "x"}, {}), "HTTP 503"),
        ]
        for forced, expected in cases:
            self.stub.forced = forced
            result = self.run_cli()
            self.assertEqual(result.returncode, 0)
            self.assertIn(f"warning: intent: xreview {expected}; skipped.", result.stderr)
            self.assertEqual(self.config("xreviewKit"), "")

    def test_other_rejections_exit_one(self):
        self.stub.forced = (400, {"detail": "repo is not reviewed", "code": "repo"}, {})
        result = self.run_cli()
        self.assertEqual(result.returncode, 1)
        self.assertIn("xreview refused: repo is not reviewed (repo)", result.stderr)

    def test_refuses_without_task_branch(self):
        self.git("checkout", "-q", "main")
        self.assertRefused(self.run_cli(), "create the task branch first")
        self.git("checkout", "-q", "--detach", "HEAD")
        self.assertRefused(self.run_cli(), "create the task branch first")
        self.assertRefused(self.run_cli(cwd=self.root), "create the task branch first")
        self.assertEqual(self.stub.requests, [])

    def test_refuses_empty_and_oversize_text(self):
        self.assertRefused(self.run_cli(text=" \n\t\n"), "empty")
        self.assertRefused(self.run_cli(text="x" * 4097), "shorten the request")
        self.assertEqual(self.stub.requests, [])
        # The limit applies after the scrub: an email shrinks to [redacted].
        text = "z" * 4080 + " someone@example.com"
        self.assertEqual(self.run_cli(text=text).returncode, 0)

    def assertRefused(self, result, message):
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn(message, result.stderr)

    def test_scrub_before_sending(self):
        secrets = [
            "ops.team@corp.example.com",
            "10.44.74.214",
            "ghp_" + "a1B2" * 9,
            "github_pat_" + "Z9y8" * 6,
            "sk-proj-abcdefghijklmnopqrstu",
            "AKIAABCDEFGHIJKLMNOP",
            "abc.DEF-123_xyz",  # after "Bearer"
            "0123456789abcdef" * 3,
            "QWxhZGRpbjpvcGVuIHNlc2FtZQ9xYz/+abc12==",
            "/home/alice/",
        ]
        text = (f"mail {secrets[0]} about host {secrets[1]}; keys {secrets[2]}, {secrets[3]},\n"
                f"{secrets[4]} and {secrets[5]}. Authorization: Bearer {secrets[6]}\n"
                f"digest {secrets[7]} blob {secrets[8]}\nlog in {secrets[9]}src/run.log")
        self.assertEqual(self.run_cli(text=text).returncode, 0)
        sent = self.posts()[0]["body"]
        for secret in secrets:
            self.assertNotIn(secret, sent["text"])
        self.assertIn("Bearer [redacted]", sent["text"])
        self.assertIn("log in ~/src/run.log", sent["text"])
        self.assertEqual(sent["text"].count("[redacted]"), 9)
        self.assertEqual(sent["local_redactions"], 10)

    def test_scrub_keeps_ordinary_text(self):
        text = ("Touch docs/ai/skills/pr-ci-review/SKILL.md and platforms/kplat-aarch64/"
                "qemu_defconfig; keep KFEAT_DRIVER_RAMDISK_STATIC_SOMETHING_LONG, "
                "version 1.2.3.4.5, and task-runner-skeleton-generation-helper.")
        self.assertEqual(self.run_cli(text=text).returncode, 0)
        sent = self.posts()[0]["body"]
        self.assertEqual(sent["text"], text)
        self.assertEqual(sent["local_redactions"], 0)


if __name__ == "__main__":
    unittest.main()
