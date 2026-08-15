# bbq — AI Agent Guide

## Where things are written down

- **`DECISIONS.md`** — why bbq is shaped the way it is: the greenfield rule, what replaced kuttl
  and beku, the poll-until-deadline and teardown designs, defaults, viewer direction. Read this
  before changing anything structural.
- **This repo has no task list.** Open work, findings and new decisions are tracked outside it, as
  cross-session state rather than a team artefact — so anything a teammate needs belongs in this
  repo instead. Completed work is not kept there either; `git log` is the changelog and the commit
  messages carry the why.
- **`docs/migrating-an-operator.md`** — the repeatable kuttl+beku → bbq procedure, and the mistakes
  already made once. Read before migrating any operator repo.
- Commit messages carry the *why* of individual changes, including which tests were verified
  against deliberate breaks.

## Project Overview

**bbq** ("better better kuttl") is a Rust Kubernetes integration test runner replacing the unmaintained [kuttl](https://kuttl.dev). It uses a DAG of tasks with explicit dependencies, label-based assertions co-located in manifest YAML files, and Tera templating.

## Architecture

Event-driven with channels. Four main components:

1. **Parser/Loader** (`config.rs`) — reads `bbq.yaml` config and scenario files, produces typed models
2. **DAG Executor** (`executor.rs`) — walks dependency graph, emits events, drives task/step execution
3. **Reactor** (`reactor.rs` trait, `kube_reactor.rs` impl) — abstracts Kubernetes API calls. `MockReactor` for tests.
4. **Output Renderer** (`output.rs`) — subscribes to events, renders progress lines and diffs

## Project Structure

```
bbq/
├── Cargo.toml                  # workspace root
├── crates/
│   ├── bbq-core/               # library crate — all logic
│   │   ├── src/
│   │   │   ├── lib.rs
│   │   │   ├── config.rs       # Config + Scenario parsing, test case discovery
│   │   │   ├── dag.rs          # DAG building with petgraph, cycle detection
│   │   │   ├── executor.rs     # Task runner, assertion polling, run steps
│   │   │   ├── reactor.rs      # Reactor trait + MockReactor
│   │   │   ├── kube_reactor.rs # Real Kubernetes client (kube crate)
│   │   │   ├── assertion.rs    # Field matching + diff rendering
│   │   │   ├── template.rs     # Tera rendering (namespace, consts)
│   │   │   ├── manifest.rs     # Multi-doc YAML parsing, assertion label detection
│   │   │   ├── events.rs       # Event enum
│   │   │   └── output.rs       # EventFormatter with timestamps
│   │   └── tests/              # Unit/integration tests
│   └── bbq-cli/                # binary crate — CLI only
│       └── src/main.rs         # clap CLI: run, list, render
├── tests/                      # Real test cases (run against cluster)
│   └── zookeeper/              # one directory per operator, shaped like that operator's repo
│       ├── bbq.yaml            # config, where test-definition.yaml sits upstream
│       └── zk-smoke/           # ZooKeeper smoke test
├── examples/demo/              # Self-contained demo (no CRDs needed)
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

# See the failure UX at any time. All deliberately fail, in 15-30s, and need a cluster but no CRDs.
# Only stuck-pod pulls an image, and it attempts a pull it cannot satisfy, which is its point — so it
# works on a cluster with no registry access at all. They live outside tests/ so `bbq run` never
# picks them up.
cargo run -- run --case broken --test-directory examples/failing/tests       # report, skips, output
cargo run -- run --case exact-drift --test-directory examples/failing/tests  # $bbq/exact, 2 failures
cargo run -- run --case regex-drift --test-directory examples/failing/tests  # $bbq/regex diff
cargo run -- run --case stuck-pod --test-directory examples/failing/tests    # cluster diagnostics
cargo run -- run --case wont-hold --test-directory examples/failing/tests    # a `remains:` window

# The matrix half of the failure UX: --all gives one failing and one passing combination, so the
# report has to say which one it belongs to. Add --parallel 2 to watch both rows at once.
cargo run -- run --case some-fail --test-directory examples/failing/tests --all --parallel 2
```

Run these after touching anything that renders output. The failure report accumulated four separate
defects — a path split on `.`, whole files dumped instead of diffed, repeated parent keys, missing
colour — and every one was found by running a deliberately broken test and reading the result. None
were visible from the code.

`--config` defaults to `<test-directory>/bbq.yaml`, so it rarely needs to be passed. In an operator
repo — where the cases sit in `tests/` and there is only one operator — `bbq run --all` needs no
flags at all.

**`render` parses what it renders**, so it is the cluster-free check on a case: templating, then
every manifest through the same parser `run` uses, which catches a malformed assertion label, an
absent assertion declaring fields, and an unknown or broken `$bbq/` directive. It stops at the first
bad file rather than collecting every error, because that matches how a template error already
behaves and each rerun is instant. What it still cannot tell you is whether the fields you declared
match a live object — that needs a cluster.

## Key Concepts

### Test Case Structure

A test case is a directory under the test directory containing `<dirname>.yaml` (the scenario file):

```
tests/zookeeper/zk-smoke/
├── zk-smoke.yaml           # scenario DAG definition
├── setup/
│   └── limit-range.yaml    # manifests referenced by steps
├── zookeeper.yaml           # manifests + co-located assertions
└── test_zookeeper.py        # scripts used by run: steps
```

### Scenario YAML

```yaml
tasks:
  - id: setup
    steps:
      - manifests: setup/limit-range.yaml

  - id: deploy
    needs: [setup]
    timeout: 10m
    steps:
      - manifests: app.yaml        # apply resources + poll assertions

  - id: verify
    needs: [deploy]
    steps:
      - run: kubectl exec ...      # shell command, exit 0 = pass
      - manifests: paused.yaml     # apply + poll, then keep checking for 30s
        remains: 30s
```

### A failing file reports every mistake, not the first

Assertions in one `manifests:` file are all evaluated, even after one has failed. Stopping at the
first meant a wrong field cost one cluster round-trip *per mistake* — three typos, three runs, and
on a product that takes 30s to install that is the dominant cost of writing a test.

The first failure has normally spent the step's deadline by the time it gives up, so the ones after
it get a single attempt rather than a wait. That is the right trade: anything the cluster already
satisfies matches on that attempt, and anything that does not is a mistake you wanted to hear about.
`exact-drift` is the two-mistake demo, and it still finishes in 15s.

The task error names them all; the report replays each diff. The cluster diagnostics are attached to
the *first* failure only — they describe the namespace, not an assertion.

### What a failure says about the cluster

A failed assertion appends two things, and only when there is something to say:

- **`pods that are not ready`** — current state, read off each pod's `containerStatuses`. Cannot go
  stale, which matters because the kubelet backs an image pull off to five minutes and a pod stuck
  for ten has no recent events at all.
- **`what the cluster reported`** — Warning events from the last 60 seconds, for anything the pod
  list does not already cover. An operator refusing to reconcile creates no pod, so its complaint
  has nothing else to point at.

Events older than that are dropped, and so are events about a pod already listed above. An
assertion only ever fails at its *deadline*, so by then a namespace that came up normally is
carrying minutes-old scheduling and readiness warnings from its own startup — those were being
printed as the cause of a field mismatch on a perfectly healthy object. A converged namespace with
a wrong value in it now adds nothing to the failure, which is correct: the diff is the whole story.

### `vars:` — read a value out of the live cluster

A task declares what it needs to read; its steps get it as `{{ vars.<name> }}`.

```yaml
- id: check-znode-behaviour
  vars:
    server:   {apiVersion: v1, kind: ConfigMap, name: test-znode, field: data.ZOOKEEPER_HOSTS}
    chroot_a: {apiVersion: v1, kind: ConfigMap, name: test-znode, field: data.ZOOKEEPER_CHROOT}
  steps:
    - run:
        program: test_znode.sh
        pod: test-zk-server-default-0
        container: zookeeper
        args: ["{{ vars.server }}", "{{ vars.chroot_a }}"]
```

**The field path is the one bbq's diffs print** — dotted, a quoted segment when it contains a dot,
`[n]` for an array index: `data."zoo.cfg"`, `status.ingressAddresses[0].address`. So a path copied
out of a failure can be pasted into a binding. The quoting is not decoration: Kubernetes keys
contain dots, which is why paths are a `Vec<String>` and not a joined string everywhere in
`assertion.rs`.

Per *task*, not per scenario, because re-reading is usually correct — `cluster-operation` reads the
same discovery address before and after a restart, and the pod in between was destroyed and
recreated. A binding polls until the field is readable, bounded by the task deadline; a missing
field names the keys that *are* there. Every bound value is printed, for the same reason cluster
facts are: a run that behaves differently for a value it never mentioned is a bad debugging story.

### `program:` — run a program inside a pod

`run:` and `assert:` take either a shell command (a string, as always) or a mapping, which is a
program bbq copies into a pod and runs there. The run-once versus retry-until distinction stays
exactly where it was.

```yaml
- assert:
    program: test_zookeeper.py     # relative to the case directory, like manifests:
    pod: zk-test-helper-0
    container: zookeeper           # only when the pod has more than one
    args: ["-n", "{{ namespace }}"]
```

`program`, not `script`: it is as likely to be a compiled binary as a shell script. bbq marks the
file executable and runs it, so the kernel picks between a shebang and an ELF header — **nothing
reads the file's contents.** The only check is that it exists, which `bbq render` also makes, since
a typo'd filename is exactly the mistake render exists to catch before a cluster round-trip.

bbq owns the path inside the pod, so no test invents a `/tmp` convention. `args` is a list, so
nothing has to think about shell quoting. The copy happens on every run — `cluster-operation`
invokes the same program either side of a restart, and the pod in between is a different pod. A
failed copy and a failed program report differently, and the output names the program rather than
the `kubectl exec` that carried it.

Not part of it, deliberately: shipping extra data files alongside the program. Trino's `tls` copies
a certificate its program opens at a hardcoded path, and one case is not enough to design for.

### `remains:` — the claim has to keep being true

Every other assertion polls until it matches and then passes, which can only ever prove a state was
*reached*. It cannot express "the operator did not act", and that is a claim two of our cases make.

The instance that forced it: `cluster-operation` pauses reconciliation while setting
`stopped: false`, so the CR says run and only the pause keeps the cluster down. The assertion is
`replicas: 0` — already true from the stop in the previous step. It matched on the first poll, so an
operator that ignored `reconciliationPaused` entirely passed. Upstream Trino and ZooKeeper both
still have that hole. **The tell is an assertion whose expected value is unchanged from the previous
step's.**

`remains: 30s` on a `manifests:` step holds *every* assertion in the file at once — "for the next 30
seconds all of this stays true" — rather than each in turn, which would take three times as long
for three documents and never overlap their windows. On an `assert:` step the command has to keep
exiting 0. It is rejected on a `run:` step, which executes once, since a `remains:` that quietly did
nothing is the vacuous assertion this exists to remove.

Two things it deliberately does:

- **Running out of the task deadline mid-window is a failure**, not a pass. Asking for thirty
  seconds of evidence and accepting ten is how an assertion goes quiet. No second timeout is
  introduced — `remains:` is a duration inside the task's existing deadline.
- **The failure says which happened**: `held for 10.0s of 20.0s, then stopped matching` with the
  diff from the moment it broke, or a message naming the task deadline.

**It samples, it does not observe.** Checks run at `--poll-interval`, so a regression that persists
is caught and one shorter than the interval is caught only by luck. Catching a blip — a
`readyReplicas` that dips and recovers — needs a watch instead of a poll; the syntax would not
change, only the fidelity.

### Co-located Assertions

In a manifest file, a YAML document labelled `bbq.stackable.tech/assertion` is an assertion rather than something to apply. Two modes:

- `exists` — poll until the declared fields match, or the deadline passes.
- `absent` — poll until the named resource is gone (kuttl's `*-errors.yaml`). Matches on name only; declaring fields is an error, since silently ignoring them would be a false pass.

Anything else under the `bbq.stackable.tech/` prefix is rejected: a near-miss label would otherwise be server-side applied against live resources.

Matching is a **subset** match by default, so undeclared fields in the live resource are ignored.
`$bbq/exact: true` inside a mapping makes that mapping exact: keys the resource carries but the
assertion does not declare become mismatches. It is written in the document rather than in a label
because it is a per-subtree rule, not a fact about the document — that also means no path syntax to
invent. It is **not inherited**, so `metadata` stays subset (it carries a uid and resourceVersion
nobody wants to declare) and a nested map opts in with its own sentinel.

`$bbq/regex: '<pattern>'`, as a value's only key, asserts the *shape* of a value that is only
knowable at run time — `ZOOKEEPER_CHROOT: {$bbq/regex: '^/znode-[0-9a-f-]+$'}`, where the uid is not
the interesting part. Needed because `$bbq/exact` turns "omit the key" into a mismatch. The pattern
must match the value **whole**: it is compiled as `^(?:<pattern>)$`, so a pattern cannot
under-constrain by matching a substring. Patterns are compiled when the file is parsed, so a broken
one fails at load rather than polling to the task deadline first.

Two things about writing one. **Single-quote the pattern**: `'3\.9\.[0-9]+'` is fine, and the
double-quoted `"3\.9\.[0-9]+"` is a YAML parse error, because `\.` is not a valid escape in a
double-quoted scalar. And the braces are plain YAML flow style, not bbq syntax — a matcher is a
one-key mapping standing in for the value, so
`ZOOKEEPER_CHROOT:` with an indented `$bbq/regex:` beneath it is the same document. Note the
asymmetry with `$bbq/exact`, which is a *sibling* key flagging the mapping it sits in, where
`$bbq/regex` *is* the value. That is why a matcher may not have sibling keys: it would have nothing
to mean, so it is rejected at parse time.

`$bbq/lines: [...]`, also a value's only key, asserts that each entry appears as a **complete line**
of the value. For a generated config file where a handful of lines are the claim and the rest moves
with the product — Trino's `jvm.config` heap settings, its internal-TLS keystore paths.
Order-independent, and the lines need not be adjacent: neither is part of the claim, and the regex
spelling of this accidentally required both. Trailing whitespace in the file is ignored, leading
whitespace is not (indentation is part of a line in YAML or XML).

It exists because the regex version kept going wrong. `(?s).*\n-Xms3276m\n(.*\n)?-Xmx3276m\n.*`
is what "these two lines are in this file" used to look like, and a first attempt at it cost a
five-minute cluster round-trip by demanding a newline between two adjacent lines. A failure now
names the declared line and the nearest line the file actually has, which is almost always the same
key with a different value.

Not a substitute for `$bbq/regex`: a claim about the *shape* of a value — a uid, or "present and
non-empty" — is still a pattern.

`$bbq/` is a reserved prefix with the same guard as the label: an unknown directive is an error, and
a directive in a document *not* labelled as an assertion is an error too, since it would otherwise
be applied to the cluster.

```yaml
# Applied to cluster
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  namespace: "{{ namespace }}"
data:
  key: value
---
# Polled as assertion (label is stripped before matching)
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  namespace: "{{ namespace }}"
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key: value
```

### Templating

Tera templates with context variables:
- `{{ namespace }}` — auto-generated test namespace
- `{{ consts.key }}` — from `bbq.yaml` consts
- `{{ env.VAR }}` — environment variables (empty string if missing, falsy in conditionals)
- `{{ dimensions.key }}` — current dimension values (once dimensions are implemented)
- `{{ facts.cluster.key }}` — properties of the cluster under test, detected at startup

### Cluster facts

A dimension is something a run *varies*; a fact is something the run *finds*. `openshift` is the
second: a run cannot choose to be on OpenShift, so declaring it as a dimension made every case
expand over a value half of which could never be true. It is detected from the API group list
(`*.openshift.io`) and read as `{{ facts.cluster.openshift }}`, most often in a task's `if:`.

Detected values are printed in the startup block (see below) and `--fact openshift=true` overrides
one, which is how the OpenShift path gets exercised without an OpenShift cluster. The line says
which of the two happened. An unknown name is an error rather than a silently inert flag, so
`--fact openshfit=true` reports `unknown fact 'openshfit' — bbq knows: openshift`.

Adding a fact means `KNOWN_FACTS` and a detector in `facts.rs`, plus a test in
`crates/bbq-core/tests/facts_tests.rs`. Detection takes the API group list rather than a live
client, so it stays a pure function.

Because a skipped task is now the normal way an OpenShift-only step behaves everywhere, `if:` says
why it decided either way: `Skipped: condition '...' is false`, and `running: condition '...' is
true` when it fires. The live view carries the same reason on the skipped row, since with the block
up nothing else prints it and a passing run leaves no failure report to carry it instead.

### The startup block

Everything the run decided before it started, in one block with a blank line under it:

```
cluster        k3d-bbq (https://0.0.0.0:37967/)
cluster facts  openshift=false (detected)
```

`preset`, `assertions` and `cleanup` lines appear only when they are not the default, since those
three change what a green run means. Cluster identity is unconditional and first: it is the one that
makes a run destructive in the wrong place.

### Naming Convention

All const keys and dimension names use **snake_case** (`zookeeper_version`, `use_server_tls`). This allows dot notation in Tera templates (`consts.zookeeper_version`) instead of bracket notation (`consts['zookeeper-version']`).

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

- **Which bbq features this test wanted and did not have.** Judge it on how nice the test is to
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

### Adding a New Assertion Feature

1. Modify `match_fields` / `compare_values` in `assertion.rs`
2. Add tests in `crates/bbq-core/tests/assertion_tests.rs`. There is no `#[cfg(test)]` module in
   `assertion.rs` — every test in this crate is an integration test against the public API
3. If it is a `$bbq/` directive, guard it in `manifest.rs::validate_directives` too, and validate
   anything that can be malformed at *parse* time. A pattern that only fails at match time polls to
   the task deadline before it reports
4. Update `render_diff` if the diff output needs changes, add a case to
   `crates/bbq-core/tests/diff_tests.rs`, and add a deliberately-failing example under
   `examples/failing/tests/` so the failure UX can be read without a cluster round-trip

### Adding a New Event

1. Add variant to `Event` enum in `events.rs`
2. Add formatting in `EventFormatter::format` in `output.rs`
3. Emit it from `executor.rs` at the right point
4. Update `output_tests.rs` if needed
