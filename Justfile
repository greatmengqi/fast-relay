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

# Needs FAST_RELAY_TEST_POSTGRES_URL pointing at a PostgreSQL server.
test-postgres:
    cargo test -p relay-store -p relay-core -- --ignored

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

deny:
    cargo deny check advisories bans licenses sources

check-everything: fmt-check check test-no-run clippy

ci: check-everything test

generate-ts:
    cargo run -p relay-cli --bin fast-relay -- generate-ts --out console-web/src/generated

console-web-install:
    npm --prefix console-web ci --registry=https://registry.npmjs.org/

console-web-build:
    npm --prefix console-web run build

console-web-dev:
    npm --prefix console-web run dev

console-desktop-install:
    npm --prefix console-desktop ci --registry=https://registry.npmjs.org/

console-desktop-build:
    npm --prefix console-desktop run build

console-desktop-start:
    npm --prefix console-desktop run start

ui-install: console-web-install
ui-build: console-web-build
ui-dev: console-web-dev

pre-pr-check BASE="origin/main":
    bash scripts/git/pre-pr-check.sh {{BASE}}

release:
    cargo build --release --workspace

run *ARGS:
    cargo run -p relay-cli --bin fast-relay -- {{ARGS}}
