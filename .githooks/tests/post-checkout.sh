#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
# See LICENSES for license details.

# Exercise the post-checkout intent kit hint through real checkouts in a
# scratch repository. Only local git is used; nothing touches the network.
set -euo pipefail
HOOK="$(cd "$(dirname "$0")/.." && pwd)/post-checkout"
read -r -a HOOK_SHELL <<<"${HOOK_SHELL:-sh}"   # e.g. HOOK_SHELL=dash
FIXTURE_ROOT=$(mktemp -d)
trap 'rm -rf "$FIXTURE_ROOT"' EXIT

# Keep the developer's global config (signing, templates, hooks) out.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE SKIP_KIT SKIP_ALL
export HOME="$FIXTURE_ROOT/home" XDG_CONFIG_HOME="$FIXTURE_ROOT/home/.config"
export GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid
export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
mkdir -p "$HOME" "$FIXTURE_ROOT/hooks"
ln -s "$HOOK" "$FIXTURE_ROOT/hooks/post-checkout"

REPO="$FIXTURE_ROOT/repo"
git init -q -b main "$REPO"
cd "$REPO"
echo one > file
git add file
git commit -q -m init
# Created before the hook is enabled, with its own history.
git checkout -q -b old
git commit -q --allow-empty -m 'old work'
git checkout -q main
git config core.hooksPath "$FIXTURE_ROOT/hooks"

fail() {
    printf 'FAIL: %s\n' "$1" >&2
    cat "$FIXTURE_ROOT/output" >&2 2>/dev/null || true
    exit 1
}

# git_case NAME EXPECT(hint|silent) git-args...
git_case() {
    local name=$1 expect=$2 status=0
    shift 2
    git "$@" > "$FIXTURE_ROOT/output" 2>&1 || status=$?
    [[ "$status" = 0 ]] || fail "$name exited $status"
    case $expect in
    hint)
        grep -q 'hint: optional: an agent can register' "$FIXTURE_ROOT/output" \
            || fail "$name printed no hint"
        grep -q 'git config xreview.kitHint false' "$FIXTURE_ROOT/output" \
            || fail "$name hint does not say how to hide it"
        [[ "$(grep -c '^hint:' "$FIXTURE_ROOT/output")" = 2 ]] \
            || fail "$name hint is not two lines"
        ;;
    silent)
        grep -q 'kitHint' "$FIXTURE_ROOT/output" && fail "$name should not hint"
        ;;
    esac
    printf 'PASS: %s\n' "$name"
}

git_case checkout_b_hints hint checkout -b feat
git_case back_to_main_is_silent silent checkout main
git_case revisit_new_branch_is_silent silent checkout feat
git_case existing_branch_is_silent silent checkout old
git_case switch_c_hints hint switch -c feat2
git branch feat3
git_case first_checkout_of_created_branch_hints hint checkout feat3
git_case worktree_add_b_hints hint worktree add -q -b feat4 "$FIXTURE_ROOT/wt"
git_case file_checkout_is_silent silent checkout -- file
git_case detached_checkout_is_silent silent checkout --detach main
git checkout -q main

git branch bound
git config branch.bound.xreviewKit kit-7K2M9Q4X1Z
git_case bound_branch_is_silent silent checkout bound

SKIP_KIT=1 git_case skip_kit_is_silent silent checkout -b feat5
SKIP_ALL=1 git_case skip_all_is_silent silent checkout -b feat6
git config xreview.kitHint false
git_case kit_hint_false_is_silent silent checkout -b feat7
git config --unset xreview.kitHint

git_case clone_is_silent silent -c core.hooksPath="$FIXTURE_ROOT/hooks" clone -q "$REPO" "$FIXTURE_ROOT/clone"

# Deleting the branch drops its hint marker with the rest of its config.
git checkout -q main
git branch -q -D feat
[[ -z "$(git config --get branch.feat.xreviewKitHinted || true)" ]] \
    || fail 'branch_delete_drops_marker left the marker behind'
printf 'PASS: branch_delete_drops_marker\n'

# post-checkout's status becomes the checkout's: the hook must exit 0
# everywhere, including outside a repository.
status=0
(cd "$FIXTURE_ROOT" && GIT_CEILING_DIRECTORIES="$FIXTURE_ROOT" \
    "${HOOK_SHELL[@]}" "$HOOK" 0000000000000000000000000000000000000000 \
    0000000000000000000000000000000000000000 1) > "$FIXTURE_ROOT/output" 2>&1 || status=$?
[[ "$status" = 0 ]] || fail "outside_repository_exits_zero exited $status"
printf 'PASS: outside_repository_exits_zero\n'

if grep -nE 'curl|wget|https?://|git (fetch|ls-remote|push)' "$HOOK"; then
    fail 'post-checkout must not touch the network'
fi
printf 'PASS: hook_is_offline\n'
