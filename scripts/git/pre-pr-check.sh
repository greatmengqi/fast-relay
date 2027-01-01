#!/usr/bin/env bash
set -euo pipefail

BASE="${1:-origin/main}"

fail() {
    printf 'Pre-PR check: FAIL - %s\n' "$1" >&2
    exit 1
}

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    fail "not inside a git worktree"
fi

if [ -n "$(git status --porcelain)" ]; then
    printf '%s\n' "$(git status --short)" >&2
    fail "working tree is not clean"
fi

if ! git fetch --quiet origin; then
    fail "failed to fetch origin"
fi

if ! git rev-parse --verify --quiet "$BASE" >/dev/null; then
    fail "base branch '$BASE' does not exist"
fi

if ! merge_output="$(git merge-tree --write-tree --name-only --messages "$BASE" HEAD 2>&1)"; then
    printf '%s\n' "$merge_output" >&2
    fail "merge conflicts with $BASE"
fi

if ! cargo fmt --all -- --check; then
    fail "cargo fmt --all -- --check"
fi

if ! cargo clippy --workspace --all-targets -- -D warnings; then
    fail "cargo clippy --workspace --all-targets -- -D warnings"
fi

if ! cargo test --workspace; then
    fail "cargo test --workspace"
fi

if command -v cargo-deny >/dev/null 2>&1; then
    if ! cargo deny check advisories bans licenses sources; then
        fail "cargo deny check advisories bans licenses sources"
    fi
else
    printf 'cargo-deny not installed; skipping deny checks\n'
fi

printf 'Pre-PR check: PASS\n'
