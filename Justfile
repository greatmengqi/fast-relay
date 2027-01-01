set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

check:
    cargo check --workspace --all-targets

test-no-run:
    cargo test --workspace --no-run

test:
    cargo test --workspace

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

deny:
    cargo deny check advisories bans licenses sources

check-everything: fmt-check check test-no-run clippy

ci: check-everything test

pre-pr-check BASE="origin/main":
    bash scripts/git/pre-pr-check.sh {{BASE}}

release:
    cargo build --release --workspace

run *ARGS:
    cargo run -p relay-cli --bin fast-relay -- {{ARGS}}
