# jig — AI Agent Guide

## Where things are written down

- **`docs/reference.md`** is the language.
  It covers every config key, step type, directive, template variable and CLI flag, written for someone writing a test.
  **A user-visible feature is not finished until it is in there.** This file is the contributor half and does not repeat it.
- **`docs/operations.md`** is what a run does around the test: teardown, exit codes, the JUnit report, `--dump-dir`, the OpenTelemetry names, `cluster_scoped:` and `unserved_kinds:`.
  Material a CI job or a cluster owner needs, and a test author does not, goes there, with a one-sentence pointer in the reference.
- **`crates/jig-cli/tests/reference_tests.rs`** reads both pages and enforces the documentation for directives, cluster facts, template variables, CLI flags and OpenTelemetry span, span event and `jig.*` attribute names.
  It reads each list from the code that defines it, so a new entry fails the build until it is documented.
  It checks presence, never correctness.
- **`git log` is the design record.** The reference says what a feature does.
  A commit message says why it works that way and not the obvious alternative, which option it rejected, and which tests were verified against a deliberate break.
  Read a file's history before changing how it works.
  The reasoning behind a decision is seldom restated in the code.

## Project Overview

**jig** is a Rust Kubernetes integration test runner replacing [kuttl](https://kuttl.dev) for testing the Stackable operators.
It uses a DAG of tasks with explicit dependencies, label-based assertions co-located in manifest YAML files, and Tera templating.

## Architecture

Event-driven with channels.
Four main components:

1. **Parser/Loader** (`config.rs`) — reads `jig.yaml` config and scenario files, produces typed models
2. **DAG Executor** (`executor.rs`) — walks dependency graph, emits events, drives task/step execution
3. **Reactor** (`reactor.rs` trait, `kube_reactor.rs` impl) — abstracts Kubernetes API calls.
   `MockReactor` for tests.
4. **Output Renderer** (`output.rs`) — subscribes to events, renders progress lines and diffs

Four things consume the event stream, each on its own path: `output.rs` (plain), `live.rs` (the live view), `telemetry.rs` (`--otlp`) and `report.rs` (the failure report, `--report-json`, `--report-junit` and `--report-markdown`).
Two of them match exhaustively, so a new event cannot slip past unhandled.
Check `live.rs` and `report.rs` by hand.
`live.rs` builds a row's subtree from the events it recognises and has to tolerate the rest, and `report.rs`'s `observe` keeps the rest only as failure context, through `detail_line`, so both compile either way.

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
│   │   │   ├── preflight.rs    # Checks that need a cluster but run before anything is applied
│   │   │   ├── executor.rs     # Task runner, assertion polling, run steps
│   │   │   ├── executor/http_step.rs # The `http:` step: curl from a pod, and the answer judged
│   │   │   ├── executor/log_step.rs  # The `log:` step: container logs read and judged
│   │   │   ├── http.rs         # `http:`: the step's syntax, curl in the pod, and the verdict on the answer
│   │   │   ├── log.rs          # `log:`: the step's syntax, which pods it reads, and the verdict on a log
│   │   │   ├── matrix_runner.rs# One case across every combination, several at a time
│   │   │   ├── shard.rs        # --shard: which combinations one of n jobs runs
│   │   │   ├── poll.rs         # poll-until-deadline, and the `remains:` hold
│   │   │   ├── reactor.rs      # Reactor trait
│   │   │   ├── reactor/mock.rs # MockReactor, the in-memory cluster the tests run against
│   │   │   ├── kube_reactor.rs # Real Kubernetes client (kube crate)
│   │   │   ├── cluster_status.rs # Why a pod is not ready, and an event as the report shows it
│   │   │   ├── schema_keys.rs  # Which lists a kind's OpenAPI schema keys, and by which fields
│   │   │   ├── kubeconfig.rs   # The token-only kubeconfig an `as:` step's commands get
│   │   │   ├── render.rs       # `jig render`: one combination, templated and parsed without a cluster
│   │   │   ├── teardown.rs     # Ordered teardown of what a run applied
│   │   │   ├── cleanup.rs      # `jig cleanup`: what earlier runs left, found by jig's labels
│   │   │   ├── docs.rs         # `jig docs`: the two pages compiled in, split into sections by heading
│   │   │   ├── dump.rs         # --dump-dir: a scenario's objects, events and logs before teardown
│   │   │   ├── environment.rs  # Failures that stop the run instead of failing every combination
│   │   │   ├── operators.rs    # Which operators a run depends on, and which build is running
│   │   │   ├── release.rs      # `operators:`: the SDP release a case installs with stackablectl, and its removal
│   │   │   ├── suite_operators.rs # jig.yaml's `operators:`: what a suite needs, installed before the first case
│   │   │   ├── operator_stop.rs # `operator:`: stopping and starting an SDP operator's Deployment
│   │   │   ├── exclusive.rs    # `exclusive:`: the Lease each run holds, and who may share the cluster
│   │   │   ├── facts.rs        # Cluster facts, detected from the API group list
│   │   │   ├── stamp.rs        # The labels and annotations jig puts on what it creates
│   │   │   ├── interrupt.rs    # Ctrl+C: the flag, and the process groups of running commands
│   │   │   ├── pause.rs        # --pause-on-failure: where a failed combination waits for an answer
│   │   │   ├── process.rs      # Running a shell command: its process group, pipes and deadline
│   │   │   ├── assertion.rs    # Field matching + diff rendering
│   │   │   ├── embedded.rs     # XML/YAML/JSON inside a string value
│   │   │   ├── prometheus.rs   # The Prometheus text format, for `$jig/metric`
│   │   │   ├── template.rs     # Tera rendering (namespace, consts, dimensions, facts)
│   │   │   ├── manifest.rs     # Multi-doc YAML parsing, assertion label detection
│   │   │   ├── events.rs       # Event and MatrixEvent enums
│   │   │   ├── output.rs       # Plain renderer, and `sanitize`
│   │   │   ├── live.rs         # The live status block
│   │   │   ├── telemetry.rs    # --otlp spans
│   │   │   ├── report.rs       # The failure report and --report-json
│   │   │   ├── junit.rs        # --report-junit, from the same report
│   │   │   ├── markdown.rs     # --report-markdown, from the same report
│   │   │   └── style.rs        # Colour, and whether to use it
│   │   └── tests/              # Every test is an integration test against the public API
│   └── jig-cli/                # binary crate — CLI only
│       ├── src/main.rs         # clap CLI: run, list, lint, render, cleanup
│       ├── src/printer.rs      # A case's events to the log, the live block and the report
│       └── tests/              # The binary end to end, and reference_tests.rs (see above)
├── tests/                      # Real test cases (run against cluster)
│   ├── zookeeper/              # one directory per operator, shaped like that operator's repo
│   │   ├── jig.yaml            # config, where test-definition.yaml sits upstream
│   │   └── zk-smoke/           # ZooKeeper smoke test
│   └── …                       # one per ported operator, plus demos/ and upgrade/
├── examples/demo/              # Self-contained demo (no CRDs needed)
├── examples/failing/           # Cases that fail on purpose, for reading the failure UX
├── docs/reference.md           # The language reference
└── docs/operations.md          # Teardown, exit codes, reports and traces
```

## Build & Test

```bash
cargo build                     # build everything
cargo test                      # run all unit tests (no cluster needed)
cargo run -- render --case zk-smoke --test-directory tests/zookeeper   # dry-run render + validate
cargo run -- run --case zk-smoke --test-directory tests/zookeeper      # run against cluster
cargo run -- list cases --test-directory tests/zookeeper               # list test cases
```

**Run the deliberately-failing examples after touching anything that renders output.** The commands are in [the reference](docs/reference.md#seeing-the-failure-output-without-breaking-something).
Each fails in 15-45s and needs a cluster but no CRDs.

Four separate defects reached the failure report before anyone noticed: a path split on `.`, whole files dumped instead of diffed, repeated parent keys, and missing colour.
Each was found by running a broken test and reading the result, and none of them were visible from the code.

## The language

See **[docs/reference.md](docs/reference.md)** for `jig.yaml`, the scenario file, steps, assertions, `$jig/` directives, templating, cluster facts and every CLI flag, and **[docs/operations.md](docs/operations.md)** for what a run leaves on the cluster, exit codes, the reports and traces.
None of it is repeated here, because the second copy of a reference is the one that starts lying.

The rest of this file is for *changing* jig.

## Code Values

In priority order, so you know which one yields when two of them conflict.

1. **Readability.** Someone debugging a failed test run at 5pm has to follow this code without tracing through abstractions.
   Three similar lines beat one clever generic.

2. **Maintainability.** Look at how the nearest similar thing is already done and match it.
   A new pattern needs a reason you can state.

3. **Correctness.** Make invalid states unrepresentable in the type system where you can.
   Use `anyhow::Result` with `.context()`, and put enough in each `?` to debug from the message alone.

4. **Simplicity.** No abstraction, configuration or indirection without a caller that needs it today.
   Nothing built for a hypothetical future.

5. **Testability.** The `Reactor` trait is why the executor tests run with no cluster.
   Keep pure functions pure and side effects at the edges.

### What NOT to do

- Don't write "smart" code that saves lines and costs clarity
- Don't abstract something used once
- Don't handle errors that cannot happen
- Don't add annotations, docs or comments to code you did not change
- Don't refactor the surroundings while fixing a bug
- Don't reach for a visitor pattern when a `match` will do

## Writing that outlives the session

Comments, docs and commit messages each have a reader holding only that artefact: no conversation, no diff in progress, no memory of why.
Two rules cover all three.

**Write the constraint, not the narration.** If the text says what the code or change *is*, cut it — the code and the diff already say it.
Keep what says what breaks, what is not allowed, or what a reader would otherwise get wrong.

**Delete anything that will be false in six months.** "New", "currently", "recently", "for now", "the next step is".
Nobody comes back to fix these.

**One sentence per line** in Markdown, which is the house style across Stackable.
A sentence that grows does not reflow its neighbours, so a diff shows the sentence that changed.
Long lines are expected; `.markdownlint.yaml` sets the limit to 9999 for this reason.
Hard-wrapped prose in the older documents predates the rule.

### Comments

Default to none, and match the density around you.
A comment earns its place for one of four things: a constraint the code cannot express (an invariant, an ordering requirement, a unit, ownership); a workaround with its cause named; a deliberate omission, so the next reader does not "fix" it; a toolchain annotation.

Never restate the next line or the function name.
Never explain why the change is correct — that is addressed to a reviewer and becomes noise on merge.
Never write call-site facts ("used by X", "added for the Y flow"): they rot as the code moves.
No TODO without an owner and a ticket.
No section banners.
Keep inline comments short.
Past two or three lines, the argument for the change has usually leaked in; it belongs in the commit.

A doc comment is a **contract**, not a description: write one where the signature leaves a question the caller must answer — units, failure modes, what panics, what it takes ownership of.
A doc comment restating the function name is worse than none, because it looks maintained.

**The argument for a design lives in the commit that made it, not in the code.** That is settled for this repo, and it is why `git log` is the design record.

### Docs

The reader arrived with a task: lead with what they do, then what it is.
No "simply", "just", "easy", "straightforward" — they blame the reader when it goes wrong.
Document the constraint, not the field: allowed values, interactions and what breaks earn words; a table row restating a field name does not.
One concept per section, and link rather than repeat.

Use the full name Stackable Data Platform (SDP) once in anything external, then SDP.
Bundled Apache components get their Apache names in formal prose — check first, because Trino is not one.
Never invent a version number, a roadmap item or a behaviour; say the question is open.

### Commit messages

Subject imperative and under ~72 characters, naming what changes.
Body says *why*, since the diff already shows what; if the why is in the subject, there is no body.
Do not enumerate the diff as bullets.
No session references — "as discussed", "we decided", or a person's name and what they asked: the reader was not there.
Reference issues by number.
Never a private tracker ID.

### Words to avoid

load-bearing, belt and braces, wired up, in flight, orbit, land and surface as verbs, non-trivial, meaningfully, fundamentally, robust, seamless, leverage, delve.

Also: "not X, but Y" where Y alone was the point; stacked hedges ("may potentially"); and a three-item list where one item carries the meaning.
Keep connective tissue — "because", "so", "unless", "which means" carry cause and condition, and cutting them makes the text worse.

### The test

Read it as someone arriving in a year with only that file open.
If a sentence needs context they do not have, rewrite it or cut it.

## Conventions

### Writing or migrating a test case

Never write one blindly, and never port one 1:1.
Two things are expected alongside the test itself:

- **Which jig features this test wanted and did not have.** Judge the test on how good it is to *write*, and more heavily on how good it is to *read*.
  A test is read far more often than it is written, usually by someone debugging a failure they did not write.
  Shell is the signal to watch: every `run:` step is either genuinely imperative — exec into a pod, run a product-specific script — or a feature jig is missing.
  Record what you find beside the test that motivated it.
  A feature request with a concrete test attached gets built; an abstract one does not.

  **Flag it, do not work around it, and do not talk yourself out of it.** There is no upstream to copy from here.
  Five years of this at Stackable's scale means few people have hit these problems, so a gap found while writing a test is usually a gap in the tooling everyone has, not a local inconvenience.
  Two excuses break this rule quietly: "the shell here is honest", and "only one test wants it, so not yet".
  Both are judgements about priority, and priority is Lars's call.
  Write down what the test wanted and let the ranking happen afterwards.
- **Whether the test is any good.** Does it check behaviour or only object shape?
  What would still pass if the product were badly broken?
  For each dimension, which assertion actually distinguishes its values?
  These findings usually belong upstream in the operator repo, not only here.

### Rust

- Error handling: `anyhow::Result` with `.context()` for meaningful errors
- Async: tokio runtime, `async-trait` for the Reactor trait
- Testing: `MockReactor` for unit tests, real cluster for integration tests
- No `unsafe`, no `unwrap()` in production paths

### Adding a New Step Type

1. Add variant to `Step` enum in `config.rs`
2. Update `Step::deserialize` to parse the new key
3. Add `execute_<type>_step` method in `executor.rs`, or in a file of its own under `executor/`
   when it brings its own types, as `http:` and `log:` do
4. Call it from `execute_task`
5. Add relevant events to `events.rs` if needed
6. Update `EventFormatter` in `output.rs`
7. Document it in `docs/reference.md` under Steps
8. If it creates something teardown has to remove, record it in `AppliedLog`.
   That log is walked in reverse, which puts a fixture and the thing depending on it in the right order
9. **Say what `jig lint` can check about it, in `lint.rs`'s `check_step`.** That match is exhaustive on purpose, so the crate will not compile until the new variant is handled.
   "Nothing is checkable" is a valid answer; give it the empty arm and a comment saying why, as `patch:` does

### Adding a New Assertion Feature

1. Modify `match_fields` / `compare_values` in `assertion.rs`. A new matcher is a `Directive`, and
   `matcher` and `is_matcher` match on it exhaustively, so the crate will not compile until both
   say whether it stands in for a value. Its arms in `compare_values` and `matcher_summary` have a
   catch-all and can be forgotten
2. Add tests in `crates/jig-core/tests/assertion_tests.rs`.
   There is no `#[cfg(test)]` module in `assertion.rs`.
   Tests live in `tests/` and go through the public API.
   A `#[cfg(test)]` module is only for what an integration test cannot reach: a private function such as `random_suffix`, or anything in the CLI binary, which has no library API.
   Anything reachable belongs in `tests/`
3. If it is a `$jig/` directive, guard it in `manifest.rs::validate_directives` too, and validate anything that can be malformed at *parse* time.
   A pattern that only fails at match time polls to the task deadline before it reports
4. Update `render_diff` if the diff output needs changes, add a case to `crates/jig-core/tests/diff_tests.rs`, and add a deliberately-failing example under `examples/failing/tests/` so the failure UX can be read without a cluster round-trip
5. Document it in `docs/reference.md` under Assertions or Matchers and directives

### Adding a New Cluster Fact

1. Add the name to `KNOWN_FACTS` and a detector in `facts.rs`.
   Detection takes the API group list rather than a live client, so it stays a pure function
2. Add a test in `crates/jig-core/tests/facts_tests.rs`
3. Add a row to the fact table in `docs/reference.md`

### Adding a New Event

1. Add variant to `Event` enum in `events.rs`
2. Add formatting in `EventFormatter::format` in `output.rs` — this is the `--progress plain` view and the whole of what a non-TTY run, meaning CI, gets.
   An event that has nothing to say there returns `String::new()`; `LiveDisplay::log` swallows an empty line rather than printing it
3. **Add it to the live view too, which is a separate path.** `live.rs`'s `apply_step_event` and `apply_task_event` build the unit's step/task subtree, an event that says what the running step is doing needs only an arm in their shared `running_detail`, and the `detail` match in the CLI's `printer.rs` sets the row header saying what a unit is doing *right now*.
   These matches have a catch-all, so nothing will fail to compile.
   `helm:` shipped invisible this way
4. **Map it in `telemetry.rs`'s `observe`.** Decide whether it is a span (it has a duration and a matching finish event) or a span event (it is an instant).
   This match has no catch-all, and neither does `output.rs`, so the crate will not compile until both are handled.
   Steps 3 and 6 are the ones you can forget.
   **Every attribute it carries takes its OpenTelemetry convention name where one exists**, so check `semconv` before adding a constant to `attr`: a `jig.*` duplicate of a convention is a name nobody else's tooling can query, and nothing enforces this
5. Emit it from `executor.rs` at the right point
6. **Decide what the report keeps of it**, in `report.rs`'s `observe` or `detail_line`.
   Both have a catch-all, so an event that changes a combination's outcome, its namespace or what it left on the cluster is silently missing from `--report-json` until it is handled there
7. Update `output_tests.rs`, `live_tests.rs`, `telemetry_tests.rs` and, for step 6, `report_tests.rs` or `json_report_tests.rs`

A new `MatrixEvent` variant is different.
`MatrixPrinter::handle` in the CLI's `printer.rs` matches those exhaustively, so a combination-level event cannot ship invisible the way `helm:` did.

Give a long-running step the header, not a pane line.
The header answers "what is it doing", while a "started" line in the pane spends a row saying what the completion line already says, with an outcome attached.
