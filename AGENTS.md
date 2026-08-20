# jig — AI Agent Guide

## Where things are written down

- **`docs/reference.md`** — the language: every config key, step type, directive, template variable
  and CLI flag, written for someone writing a test. **A user-visible feature is not finished until
  it is in there.** This file is the contributor half and does not repeat it.
  `crates/jig-cli/tests/reference_tests.rs` enforces it for directives, cluster facts, template
  variables and CLI flags — each list is read from the code that defines it, so a new one fails the
  build until it is documented. It checks presence, never correctness.
- **`DECISIONS.md`** — why jig is shaped the way it is: the greenfield rule, what replaced kuttl
  and beku, the poll-until-deadline and teardown designs, defaults, viewer direction. Read this
  before changing anything structural. The reference says what a feature does; this says why it is
  that and not the obvious alternative.
- **This repo has no task list.** Open work, findings and new decisions are tracked outside it, as
  cross-session state rather than a team artefact — so anything a teammate needs belongs in this
  repo instead. Completed work is not kept there either; `git log` is the changelog and the commit
  messages carry the why.
- **`docs/migrating-an-operator.md`** — the repeatable kuttl+beku → jig procedure, and the mistakes
  already made once. Read before migrating any operator repo.
- Commit messages carry the *why* of individual changes, including which tests were verified
  against deliberate breaks.

## Project Overview

**jig** is a Rust Kubernetes integration test runner replacing the unmaintained [kuttl](https://kuttl.dev). It uses a DAG of tasks with explicit dependencies, label-based assertions co-located in manifest YAML files, and Tera templating.

## Architecture

Event-driven with channels. Four main components:

1. **Parser/Loader** (`config.rs`) — reads `jig.yaml` config and scenario files, produces typed models
2. **DAG Executor** (`executor.rs`) — walks dependency graph, emits events, drives task/step execution
3. **Reactor** (`reactor.rs` trait, `kube_reactor.rs` impl) — abstracts Kubernetes API calls. `MockReactor` for tests.
4. **Output Renderer** (`output.rs`) — subscribes to events, renders progress lines and diffs

Four things consume the event stream and each is its own path: `output.rs` (plain), `live.rs` (the
live view), `eventlog.rs` (`--log-json`) and `telemetry.rs` (`--otlp`). Three match exhaustively, so
a new event cannot silently bypass them. `live.rs` is the exception and the one to check by hand: it
builds a row's subtree from the events it recognises, so it must tolerate the rest.

## Project Structure

```text
jig/
├── Cargo.toml                  # workspace root
├── crates/
│   ├── jig-core/               # library crate — all logic
│   │   ├── src/
│   │   │   ├── lib.rs
│   │   │   ├── config.rs       # Config + Scenario parsing, dimension resolution, discovery
│   │   │   ├── dag.rs          # DAG building with petgraph, cycle detection
│   │   │   ├── plan.rs         # What a run will do: the startup block and the expanded listing
│   │   │   ├── lint.rs         # Everything checkable without a cluster
│   │   │   ├── executor.rs     # Task runner, assertion polling, run steps
│   │   │   ├── matrix_runner.rs# One case across every combination, several at a time
│   │   │   ├── poll.rs         # poll-until-deadline, and the `remains:` hold
│   │   │   ├── reactor.rs      # Reactor trait + MockReactor
│   │   │   ├── kube_reactor.rs # Real Kubernetes client (kube crate)
│   │   │   ├── teardown.rs     # Ordered teardown of what a run applied
│   │   │   ├── facts.rs        # Cluster facts, detected from the API group list
│   │   │   ├── stamp.rs        # The labels and annotations jig puts on what it creates
│   │   │   ├── interrupt.rs    # Ctrl+C, and the namespaces still outstanding
│   │   │   ├── assertion.rs    # Field matching + diff rendering
│   │   │   ├── embedded.rs     # XML/YAML/JSON inside a string value
│   │   │   ├── template.rs     # Tera rendering (namespace, consts, dimensions, facts)
│   │   │   ├── manifest.rs     # Multi-doc YAML parsing, assertion label detection
│   │   │   ├── events.rs       # Event and MatrixEvent enums
│   │   │   ├── output.rs       # Plain renderer, and `sanitize`
│   │   │   ├── live.rs         # The live status block
│   │   │   ├── eventlog.rs     # --log-json (NDJSON)
│   │   │   ├── telemetry.rs    # --otlp spans
│   │   │   ├── report.rs       # The failure report and --report-json
│   │   │   └── style.rs        # Colour, and whether to use it
│   │   └── tests/              # Every test is an integration test against the public API
│   └── jig-cli/                # binary crate — CLI only
│       └── src/main.rs         # clap CLI: run, list, lint, render
├── tests/                      # Real test cases (run against cluster)
│   └── zookeeper/              # one directory per operator, shaped like that operator's repo
│       ├── jig.yaml            # config, where test-definition.yaml sits upstream
│       └── zk-smoke/           # ZooKeeper smoke test
├── examples/demo/              # Self-contained demo (no CRDs needed)
├── examples/failing/           # Cases that fail on purpose, for reading the failure UX
├── docs/reference.md           # The language reference
├── docs/plans/                 # Design docs and implementation plans
└── dump/                       # Reference materials (gitignored)
```

## Build & Test

```bash
cargo build                     # build everything
cargo test                      # run all unit tests (no cluster needed)
cargo run -- render --case zk-smoke --test-directory tests/zookeeper   # dry-run render + validate
cargo run -- run --case zk-smoke --test-directory tests/zookeeper      # run against cluster
cargo run -- list cases --test-directory tests/zookeeper               # list test cases
```

**Run the deliberately-failing examples after touching anything that renders output.** The commands
are in [the reference](docs/reference.md#seeing-the-failure-output-without-breaking-something); each
fails in 15-30s and needs a cluster but no CRDs. The failure report accumulated four separate
defects — a path split on `.`, whole files dumped instead of diffed, repeated parent keys, missing
colour — and every one was found by running a broken test and reading the result. None were visible
from the code.

## The language

It is in **[docs/reference.md](docs/reference.md)** — `jig.yaml`, the scenario file, steps,
assertions, `$jig/` directives, templating, cluster facts and every CLI flag. Not repeated here: two
copies of a language reference is how one of them starts lying.

The rest of this file is what you need to *change* jig.

## Code Values

These values guide all code decisions, in priority order:

1. **Readability** — Code is read far more than written. Prefer clear, obvious code over clever code. A human should understand what code does without needing to trace through abstractions. Three similar lines are better than a premature abstraction.

2. **Maintainability** — Keep coupling low and modules focused. Follow established patterns in the codebase. When adding new code, look at how similar things are already done and be consistent. Don't introduce new patterns without good reason.

3. **Correctness** — Handle edge cases and errors explicitly. Use the type system to make invalid states unrepresentable. Prefer `anyhow::Result` with `.context()` over bare `.unwrap()`. Every `?` should add enough context for debugging.

4. **Simplicity** — Do the simplest thing that works. Don't build for hypothetical futures (YAGNI). Don't add abstractions, configuration, or indirection until there's a concrete need. Don't add features, refactor code, or make "improvements" beyond what was asked.

5. **Testability** — The architecture exists to make testing easy. The `Reactor` trait means the entire executor can be tested without a cluster. Keep pure functions pure. Keep side effects at the edges.

### What NOT to do

- Don't write "smart" code that saves lines but costs readability
- Don't add abstractions for single-use code
- Don't add error handling for scenarios that can't happen
- Don't add comments that restate what the code does — only explain *why*
- Don't add type annotations, docstrings, or comments to code you didn't change
- Don't refactor surrounding code when fixing a bug
- Don't over-engineer: a `match` is fine, you don't need a visitor pattern

## Conventions

### Writing or migrating a test case

Never write one blindly, and never port one 1:1. Two things are expected alongside the test itself:

- **Which jig features this test wanted and did not have.** Judge it on how nice the test is to
  *write* and, weighted higher, how nice it is to *read* — a test is read far more often than
  written, usually by someone debugging a failure who did not write it. The reliable signal is
  shell: every `run:` step is either legitimately imperative (exec into a pod, run a
  product-specific script) or a missing feature. Record findings in the work list with the test that
  motivated them; a feature request with a concrete test attached gets built, an abstract one does
  not.

  **Flag it, do not work around it, and do not talk yourself out of it.** The goal is the best
  Kubernetes testing tool that exists, and there is no upstream to copy from: five years of doing
  this at Stackable's scale means almost nobody else has hit these problems, so a gap found while
  writing a test is a gap in the state of the art rather than a local inconvenience. "The shell here
  is honest" and "one test wants it, so not yet" are the two ways this rule gets quietly broken —
  both are judgements about *priority*, which is Lars's call, not reasons to leave the finding
  unrecorded. Write down what the test wanted; let the ranking happen afterwards.
- **Whether the test is any good.** Does it check behaviour or only object shape? What would still
  pass if the product were badly broken? For each dimension, which assertion actually distinguishes
  its values? These findings usually belong upstream in the operator repo, not only here.

Full procedure and worked examples: [docs/migrating-an-operator.md](docs/migrating-an-operator.md).

### Rust

- Error handling: `anyhow::Result` with `.context()` for meaningful errors
- Async: tokio runtime, `async-trait` for the Reactor trait
- Testing: `MockReactor` for unit tests, real cluster for integration tests
- No `unsafe`, no `unwrap()` in production paths

### Adding a New Step Type

1. Add variant to `Step` enum in `config.rs`
2. Update `Step::deserialize` to parse the new key
3. Add `execute_<type>_step` method in `executor.rs`
4. Call it from `execute_task`
5. Add relevant events to `events.rs` if needed
6. Update `EventFormatter` in `output.rs`
7. Document it in `docs/reference.md` under Steps
8. If it creates something teardown has to remove, record it in `AppliedLog` — that log is walked in
   reverse, which is how ordering between a fixture and what depends on it comes out right
9. **Say what `jig lint` can check about it, in `lint.rs`'s `check_step`.** That match is exhaustive
   on purpose, so this cannot be skipped — the crate will not compile until the new variant is
   handled. "Nothing is checkable" is a valid answer and wants the empty arm with a comment saying
   why, the way `patch:` does

### Adding a New Assertion Feature

1. Modify `match_fields` / `compare_values` in `assertion.rs`
2. Add tests in `crates/jig-core/tests/assertion_tests.rs`. There is no `#[cfg(test)]` module in
   `assertion.rs` — every test in this crate is an integration test against the public API
3. If it is a `$jig/` directive, guard it in `manifest.rs::validate_directives` too, and validate
   anything that can be malformed at *parse* time. A pattern that only fails at match time polls to
   the task deadline before it reports
4. Update `render_diff` if the diff output needs changes, add a case to
   `crates/jig-core/tests/diff_tests.rs`, and add a deliberately-failing example under
   `examples/failing/tests/` so the failure UX can be read without a cluster round-trip
5. Document it in `docs/reference.md` under Assertions or Matchers and directives

### Adding a New Cluster Fact

1. Add the name to `KNOWN_FACTS` and a detector in `facts.rs`. Detection takes the API group list
   rather than a live client, so it stays a pure function
2. Add a test in `crates/jig-core/tests/facts_tests.rs`
3. Add a row to the fact table in `docs/reference.md`

### Adding a New Event

1. Add variant to `Event` enum in `events.rs`
2. Add formatting in `EventFormatter::format` in `output.rs` — this is the `--progress plain` view
   and the whole of what a non-TTY run, meaning CI, gets. An event that has nothing to say there
   returns `String::new()`; `LiveDisplay::log` swallows an empty line rather than printing it
3. **Add it to the live view too, which is a separate path.** `live.rs`'s `apply_step_event` and
   `apply_task_event` build the unit's step/task subtree, and the `detail` match in `main.rs` sets
   the row header that says what a unit is doing *right now*. Both of those matches have a
   catch-all, so nothing will fail to compile — `helm:` shipped invisible this way
4. **Map it in `telemetry.rs`'s `observe`.** Decide whether it is a span (it has a duration and a
   matching finish event) or a span event (it is an instant). Along with `output.rs` and
   `eventlog.rs` this match has no catch-all, so the crate will not compile until all three are
   handled — step 3 is the only one you can forget
5. Emit it from `executor.rs` at the right point
6. Update `output_tests.rs`, `live_tests.rs` and `telemetry_tests.rs`

A new `MatrixEvent` variant is different: `main.rs`'s printer loop matches those exhaustively, so
the combination-level events cannot ship invisible the way `helm:` did.

A long-running step wants the header, not a pane line: the header answers "what is it doing", and a
"started" line in the pane costs a row to say what the completion line says with an outcome attached.
