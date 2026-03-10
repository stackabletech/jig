# bbq — Claude Code Instructions

Read `AGENTS.md` for project overview and conventions.

## Quick Reference

- **Build**: `cargo build`
- **Test**: `cargo test` (no cluster needed)
- **Run real tests**: `cargo run -- run --case <name> --test-directory tests`
- **Render (dry-run)**: `cargo run -- render --case <name> --test-directory tests`
- **Lint**: `cargo clippy -- -D warnings`
- **Format**: `cargo fmt`

## Rules

- Always run `cargo test` after code changes to verify all tests pass.
- Always run `cargo clippy` before committing.
- Use `anyhow::Result` with `.context()` for error handling — no bare `.unwrap()`.
- The `Reactor` trait is the abstraction boundary for Kubernetes. All cluster interaction goes through it. Use `MockReactor` in tests.
- Assertion matching is a pure function (`match_fields` in `assertion.rs`). Keep it that way.
- Template context has `namespace` and `consts` only. Don't add more without discussion.
- Hyphenated const keys need bracket notation in Tera: `{{ consts['my-key'] }}`, not `{{ consts.my-key }}`.
- Test case YAML files use `{{ namespace }}` — always quote it (`namespace: "{{ namespace }}"`) to avoid YAML parsing issues.
- The `bbq.stackable.tech/assertion` label is stripped before field matching. Don't assert on it.

## Design Docs

- `docs/plans/2026-03-10-bbq-design.md` — full architecture and design decisions
- `docs/plans/2026-03-10-bbq-implementation.md` — MVP implementation plan (completed)
- `docs/plans/2026-03-10-zk-smoke-test-design.md` — ZooKeeper test conversion design
- `TODO.md` — prioritized backlog of missing features
