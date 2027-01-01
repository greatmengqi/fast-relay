English | [简体中文](./AGENTS.zh-CN.md)

# AGENTS.md

Guidelines for contributors and automated agents working on fast-relay.

## Repository rules

- This is a public repository. Never commit internal company names, private domains, private IP addresses, credentials, tokens, local user paths, or extracted configuration from private repositories.
- Keep `Cargo.lock` in sync with `Cargo.toml`; commit lockfile changes with dependency changes.
- Do not add `unsafe` code. The workspace forbids it.

## Code style

### Exhaustive matches

- Never use `_ =>` wildcard arms when matching protocol, event, or state-machine enums. Match every variant explicitly.
- Put enum-specific dispatch logic in inherent `impl` methods on the enum rather than scattering free functions across handlers.

### Expression-oriented Rust

- Happy paths should use blocks, `if`/`match` expressions, and tail expressions instead of explicit `return`.
- Reserve explicit `return` for early guards, error short-circuits, or cases where it clearly reduces nesting.
- Avoid noise variables that are created only to be consumed once. Inline trivial 1-3 line helpers unless they isolate a domain invariant or boundary.
- Prefer inherent or trait impls before extension traits, and extension traits before private free functions. Do not create single-implementation traits or empty `*Service` wrappers without a real boundary.
- Use typed ADTs to encode invariants. Do not use partial `new()` plus setters to represent protocol state, permissions, quotas, or timeouts.
- Do not represent protocol states, permissions, quotas, or timeouts with bare `0`, `""`, `None`, or `false`; use typed values.
- Do not silently swallow missing configuration, failures, or background task errors with `unwrap_or`, `unwrap_or_default`, `.ok()`, or `let _ =`. Propagate a typed error with context, or log with `tracing::warn!`/`tracing::error!`.
- No implicit narrowing or sign-changing `as` casts. Use checked or explicit conversions.
- Avoid meaningless `clone()`, `to_string()`, or `to_owned()`.

### Locks and concurrency

- Keep lock scopes short. Never hold a blocking lock across `.await`.
- Background tasks must log through `tracing` and include cancellation and shutdown cleanup.

### Comments

- Default to no comments. Explain *why*, not *what*.
- Keep inline comments to one line. Do not restate names or reference the current pull request.
- Any `TODO` must include a tracking issue and the condition for removal.

### File ordering

Within a file, use this order: core types, core traits, public API, main execution paths, helpers, error conversions, and finally the test entry point. Tests never appear before production code.

### Production lints

- Workspace lint configuration in `Cargo.toml` is authoritative. Every member crate inherits it with `[lints] workspace = true`.
- Production code must not add blanket `allow`s for denied lints. If an exception is genuinely required, scope the `allow` narrowly and add a one-line `WHY:` comment.
- `uninlined_format_args` is intentionally allowed.

## Testing

### Public/private split

- Contract and end-to-end tests that rely on public APIs belong in `crates/<crate>/tests/<scenario>.rs`, one scenario per file. Shared fixtures go in `crates/<crate>/tests/support/`.
- Write `#[cfg(test)]` unit tests only when private helpers, internal invariants, or local state machines require them.
- Never make a private item `pub` or `pub(crate)` just to test it. Never add test-only constructors, setters, or observers to production public APIs.

### Unit test file layout

- Leave only the test entry point at the bottom of a source file:
  ```rust
  #[cfg(test)]
  #[path = "test/<module>.rs"]
  mod tests;
  ```
- Put the unit test body in `src/test/<module>.rs`.
- Integration test files may start with:
  ```rust
  #![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used, clippy::unreachable)]
  ```
  Unit test files may use the same allows inside their test module.

### Coverage and determinism

- Cover invalid states, unauthorized access, expired and revoked tokens, quota exhaustion, Cell drain reassignment, and the Cell zero-plaintext blind-relay invariant, not just happy paths.
- Use ephemeral ports (`127.0.0.1:0`) and per-test temporary directories. Tests must be deterministic and independent of external services.

## Verification before opening a PR

- Use concise imperative commit messages without AI co-author trailers.
- Format and lint:
  ```sh
  just check-everything
  cargo test --workspace
  ```
- After committing on a clean tree, run:
  ```sh
  bash scripts/git/pre-pr-check.sh origin/main
  ```
  The script must print `Pre-PR check: PASS`.
- Push the branch and open a pull request with `gh pr create`; keep the PR as owner until GitHub Actions CI is green and the PR is ready to merge.
