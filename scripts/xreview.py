#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
# See LICENSES for license details.

"""Author actions for xreview, the AI PR reviewer.

    xreview.py intent [--file PATH] [--reason R] < request.txt
    xreview.py intent --show

`intent` records the task request as the current branch's intent kit: the
first call registers the kit and stores its id and token in the branch's
git config (branch.<b>.xreviewKit / xreviewKitToken), later calls add a
revision. Each recorded request also stores its UTC time and the kit's
revision count (xreviewKitAt / xreviewKitRevs), which the pre-push hook
reports. The text is scrubbed locally before it leaves the machine. The API
is described by xreview's agent.md and the "Intent kit" section of
docs/ai/skills/pr-ci-review/SKILL.md.

xreview being unreachable, rate-limited or failing never blocks the caller:
those cases print one warning and exit 0. Exit 2 means the request was
refused locally; exit 1 means xreview rejected it.

Settings: XREVIEW_URL (base URL), XREVIEW_CLIENT (X-Xreview-Client value).
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import http.client
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

DEFAULT_URL = "https://review.x-kernel.com:57482"
DEFAULT_CLIENT = "x-kernel-scripts/1"
DEFAULT_REPO = "openkylin/x-kernel"
SOURCE = "agent-skill"
TEXT_MAX_BYTES = 4096
TIMEOUT_S = 15
PROTECTED_BRANCHES = {"main", "master"}
REDACTED = "[redacted]"


class Refused(Exception):
    """A request refused before anything is sent (exit 2)."""


class XreviewError(Exception):
    """A failed call. `status` is None when xreview could not be reached."""

    def __init__(self, status, code="", detail="", retry_after=None):
        super().__init__(detail or code or "unreachable")
        self.status = status
        self.code = code
        self.detail = detail
        self.retry_after = retry_after

    @property
    def is_transient(self):
        return self.status is None or self.status == 429 or self.status >= 500


def git(*args):
    """Stripped stdout of a git command, or None when it fails."""
    try:
        out = subprocess.run(
            ["git", *args], capture_output=True, text=True, check=True
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    return out.strip()


def api(method, path, body=None, token=None, query=None):
    """Call the xreview API and return the decoded JSON body."""
    url = os.environ.get("XREVIEW_URL") or DEFAULT_URL
    url = url.rstrip("/") + "/api/v1" + path
    if query:
        url += "?" + urllib.parse.urlencode(query)
    headers = {
        "Accept": "application/json",
        "X-Xreview-Client": os.environ.get("XREVIEW_CLIENT") or DEFAULT_CLIENT,
    }
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = "Bearer " + token
    request = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT_S) as response:
            return json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as err:
        try:
            payload = json.loads(err.read() or b"{}")
        except ValueError:
            payload = {}
        if not isinstance(payload, dict):
            payload = {}
        raise XreviewError(
            err.code,
            str(payload.get("code") or ""),
            str(payload.get("detail") or err.reason or ""),
            err.headers.get("Retry-After"),
        ) from None
    except (OSError, http.client.HTTPException, ValueError) as err:
        raise XreviewError(None, detail=str(err)) from None


# Local scrub, applied in order. xreview scrubs again on receipt; this pass
# keeps the obvious secrets from leaving the machine at all. The base64 rule
# only takes runs with digits and both letter cases, so paths and
# identifiers stay readable.
_OCTET = r"(?:25[0-5]|2[0-4]\d|1?\d?\d)"
_SCRUBS = [
    (re.compile(r"[\w.%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"), REDACTED),
    (re.compile(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_\w{20,})"), REDACTED),
    (re.compile(r"(?<![\w-])sk-[\w-]{16,}"), REDACTED),
    (re.compile(r"\bAKIA[0-9A-Z]{16}\b"), REDACTED),
    (re.compile(r"\bBearer\s+[\w.~+/=-]{8,}"), "Bearer " + REDACTED),
    (re.compile(r"(?<![\w+/=-])[0-9a-fA-F]{32,}(?![\w+/=-])"), REDACTED),
    (
        re.compile(
            r"(?<![\w+/=-])(?=[\w+/-]*\d)(?=[\w+/-]*[a-z])(?=[\w+/-]*[A-Z])"
            r"[\w+/-]{32,}={0,2}(?![\w+/=-])"
        ),
        REDACTED,
    ),
    (re.compile(rf"(?<![\d.])(?:{_OCTET}\.){{3}}{_OCTET}(?!\.?\d)"), REDACTED),
    (re.compile(r"/home/[^/\s]+/"), "~/"),
]


def scrub(text):
    """Return the text with local secrets replaced, and the number replaced."""
    total = 0
    for pattern, replacement in _SCRUBS:
        text, count = pattern.subn(replacement, text)
        total += count
    return text, total


def task_branch():
    branch = git("symbolic-ref", "--quiet", "--short", "HEAD")
    if not branch or branch in PROTECTED_BRANCHES:
        where = f"on {branch}" if branch else "no branch checked out"
        raise Refused(f"{where}; create the task branch first.")
    return branch


def repo_name():
    """owner/repo of the upstream or origin remote (upstream first, so a fork
    checkout still names the reviewed repository)."""
    for remote in ("upstream", "origin"):
        url = git("remote", "get-url", remote)
        match = url and re.search(r"[:/]([\w.-]+)/([\w.-]+?)(?:\.git)?/?$", url)
        if match:
            return f"{match.group(1)}/{match.group(2)}"
    return DEFAULT_REPO


def author_key():
    email = git("config", "user.email")
    return hashlib.sha256(email.strip().lower().encode()).hexdigest() if email else None


def read_request(args):
    if args.file:
        try:
            with open(args.file, encoding="utf-8") as f:
                raw = f.read()
        except (OSError, UnicodeDecodeError) as err:
            raise Refused(f"cannot read {args.file}: {err}") from None
    elif sys.stdin.isatty():
        raise Refused("give the request on stdin or with --file PATH.")
    else:
        raw = sys.stdin.read()
    text, count = scrub(raw.strip())
    if not text:
        raise Refused("the request is empty.")
    size = len(text.encode("utf-8"))
    if size > TEXT_MAX_BYTES:
        raise Refused(
            f"the request is {size} bytes, over xreview's {TEXT_MAX_BYTES}; shorten the request."
        )
    return text, count


def register(branch, text, local):
    reply = api("POST", "/kits", {
        "repo": repo_name(),
        "branch": branch,
        "author_key": author_key(),
        "source": SOURCE,
        "text": text,
        "local_redactions": local,
    })
    kit = reply["kit_id"]
    if git("config", f"branch.{branch}.xreviewKit", kit) is None or \
            git("config", f"branch.{branch}.xreviewKitToken", reply["token"]) is None:
        raise Refused(f"registered {kit} but could not store it in git config.")
    note_recorded(branch, 0)
    print(f'intent: registered {kit} for {branch}; commits on this branch carry "Intent: {kit}".')
    return reply


def note_recorded(branch, revisions):
    """Best effort: the pre-push hook only reports these."""
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    git("config", f"branch.{branch}.xreviewKitAt", now)
    git("config", f"branch.{branch}.xreviewKitRevs", str(revisions))


def lost_kit(branch):
    """The newest kit xreview holds for this branch and author, if any."""
    key = author_key()
    if not key:
        return None
    kits = api("GET", "/kits", query={"repo": repo_name(), "branch": branch, "author_key": key})
    found = kits.get("kits") or []
    return found[0]["kit_id"] if found else None


def cmd_intent(args):
    branch = task_branch()
    kit = git("config", f"branch.{branch}.xreviewKit")
    token = git("config", f"branch.{branch}.xreviewKitToken")
    if args.show:
        return show(branch, kit, token)

    text, local = read_request(args)
    reply = None
    if kit and token:
        body = {"text": text, "branch": branch}
        if args.reason:
            body["reason"], count = scrub(args.reason)
            local += count
        body["local_redactions"] = local
        try:
            reply = api("POST", f"/kits/{kit}/revisions", body, token=token)
        except XreviewError as err:
            if err.status != 404:
                raise
            print(f"intent: xreview rejects the token of {kit}; registering a new kit.")
        else:
            note_recorded(branch, reply["rev"])
            print(f"intent: revision {reply['rev']} recorded on {kit}.")
    else:
        old = kit or lost_kit(branch)
        if old:
            print(f"intent: {old} has no token stored here; registering a new kit.")
    if reply is None:
        reply = register(branch, text, local)
    server = (reply.get("redaction") or {}).get("server") or 0
    if local or server:
        print(f"intent: redacted {local} spot(s) locally; xreview redacted {server} more.")
    return 0


def show(branch, kit, token):
    if not kit:
        print(f"intent: no kit on {branch}; record the task's request with make intent.")
        return 0
    if not token:
        print(f"intent: {kit} has no token stored here; make intent registers a new kit.")
        return 0
    try:
        info = api("GET", f"/kits/{kit}", token=token)
    except XreviewError as err:
        if err.status != 404:
            raise
        print(f"intent: xreview rejects the token of {kit}; make intent registers a new kit.")
        return 0
    revisions = info.get("revisions") or 0
    pr = info.get("bound_pr")
    bound = f"bound to PR !{pr}" if pr else "not bound to a PR yet"
    print(f"intent: {kit} on {branch}: {revisions} revision(s), {bound}.")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        prog="xreview.py", description="Author actions for xreview, the AI PR reviewer."
    )
    commands = parser.add_subparsers(dest="command", required=True, metavar="COMMAND")
    intent = commands.add_parser(
        "intent",
        help="record the task request as this branch's intent kit",
        description="Register this branch's intent kit, or add a revision to it. "
        "The request is read from stdin unless --file is given.",
    )
    mode = intent.add_mutually_exclusive_group()
    mode.add_argument("--file", metavar="PATH", help="read the request from PATH")
    mode.add_argument("--show", action="store_true", help="print the kit's id, revisions and PR")
    intent.add_argument("--reason", metavar="R", help="why the task changed (revisions only)")
    intent.set_defaults(func=cmd_intent)
    args = parser.parse_args(argv)

    try:
        return args.func(args)
    except Refused as err:
        print(f"error: {args.command}: {err}", file=sys.stderr)
        return 2
    except XreviewError as err:
        if err.is_transient:
            why = "unreachable" if err.status is None else f"HTTP {err.status}"
            if err.retry_after:
                why += f", retry after {err.retry_after}s"
            print(f"warning: {args.command}: xreview {why}; skipped.", file=sys.stderr)
            return 0
        reason = f"{err.detail} ({err.code or err.status})"
        print(f"error: {args.command}: xreview refused: {reason}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
