# bbq — What it is and why it exists

> Internal overview. To write a test see [docs/reference.md](docs/reference.md); for the
> contributor guide see [AGENTS.md](AGENTS.md); for why bbq is shaped this way see
> [DECISIONS.md](DECISIONS.md). The backlog is tracked outside this repo.

## What bbq is

**bbq** ("better better kuttl") is a Rust-based Kubernetes integration-test runner. You point it
at a directory of test cases; each case is a DAG of tasks that apply manifests to a real cluster,
poll for expected state, and run shell commands — and bbq tells you, readably, what passed, what
failed, and why.

It is a from-scratch replacement for [kuttl](https://kuttl.dev), the tool Stackable currently uses
to test the Stackable Data Platform operators. kuttl is unmaintained and has a long list of
papercuts (below) that we can no longer work around.

A second goal: bbq is meant to also *run* our user-facing **demos**. Demos set up infrastructure
and execute scripts just like tests do — the only difference is that "installing a demo" is just
"running a test with the assertions ignored" (`--no-assertions`). One syntax, two uses.

## Why a new tool instead of fixing kuttl

kuttl is no longer developed, and the pain points are structural, not cosmetic. From our own
collected requests (`dump/reference/Testing Tool Improvement requests - Kuttl.md`):

- **Unreadable output.** No clear progress (how many tests done/pending, how long left), and all
  log noise is dumped regardless of relevance. Hard to find what actually went wrong.
- **No templating / matrices.** Every product-version × TLS × OpenShift combination has to be
  hand-maintained. We genuinely have a test *matrix*, not a handful of fixed configs.
- **No per-step retries**, no setup/teardown phases, no way to share a cluster across tests — so we
  spend almost all wall-clock time spinning stacklets up and tearing them down.
- **No manifest reuse.** Common artifacts get copy-pasted across test cases.
- **Weak assertions.** Can't compare partial arrays (ports, env vars); anything non-trivial becomes
  a shell script.
- **Namespace-deletion races.** Slow namespace teardown can break the test timeout and fail a
  passing test. Namespaces aren't labelled, so you can't bulk-delete with `-l`.
- **Silent false passes.** A test that matches *nothing* is reported as PASS.

We evaluated [Chainsaw](https://kyverno.github.io/chainsaw/) (actively maintained, JMESPath
queries, try/catch/finally) as an off-the-shelf alternative. bbq instead builds the pieces we
specifically want — readable output, a real matrix model, Kubernetes-aware behaviour, demo reuse,
and a testable Rust codebase — rather than adopting a general tool and bending it.

## What bbq does today

- **Task DAG.** Each test case (`tests/<name>/<name>.yaml`) is a set of `tasks` with explicit
  `needs:` dependencies and per-task `timeout:`. Cycles are detected up front.
- **Step types:** `manifests:` (apply YAML to the cluster) and `run:` (shell command, exit 0 =
  pass).
- **Co-located assertions.** Any YAML doc carrying the label `bbq.stackable.tech/assertion: exists`
  is *not* applied — it is polled against the live cluster until its fields match or the timeout
  fires. Assertions live right next to the manifests they check.
- **Templating (Tera).** `{{ namespace }}` (auto-generated per test), `{{ consts.* }}` (from
  `bbq.yaml`), `{{ env.* }}`, and `{{ dimensions.* }}`.
- **Dimensions + matrix expansion.** Dimensions (e.g. `zookeeper_version`, `use_server_tls`,
  `openshift`) with explicit defaults expand into concrete test cases. `--set k=v` pins one value;
  presets (`dev`, `nightly`, `openshift`, …) name reusable selections/overrides for CI. bbq owns
  the matrix, so `list`/`render` stay meaningful and CI doesn't reinvent expansion.
- **Conditional tasks.** `if: dimensions.openshift` skips a task when the condition is falsy (e.g.
  the OpenShift-only namespace patch).
- **Cleanup modes** (`always` / `on-success` / `never`) and `--fail-fast`.
- **Demo mode.** `--no-assertions` runs the same scenario but skips polling — i.e. just installs.
- **Testable by design.** The `Reactor` trait abstracts all Kubernetes calls; `MockReactor` lets
  the entire executor be unit-tested with no cluster.

## How that maps to the kuttl pain points

| kuttl pain | bbq |
| --- | --- |
| Unreadable output | Event-driven renderer with per-test progress and diffs |
| No templating / matrices | Tera + first-class dimensions/matrix expansion |
| Hand-maintained config combos | Dimensions with defaults + presets |
| No partial-array / smart assertions | Field-level matching with rendered diffs (CEL/matchers planned) |
| Namespace-deletion races, no labels | Auto-generated, labelled namespaces; configurable cleanup |
| Silent false passes | No-match is a failure, not a pass |
| No manifest/cluster reuse | Manifests referenced by path; shared-cluster + reusable tasks on the roadmap |

## "What can it do that Helm can't?"

This comparison is a bit apples-to-oranges, and worth being clear about: **Helm is a package
manager and templating/release tool, not a test runner.** They solve different problems, so bbq
doesn't "replace" Helm — the tool bbq replaces is kuttl.

The closest Helm feature is `helm test`: it runs a Pod annotated as a test hook and passes or fails
on the Pod's exit code. That's all it does. bbq goes well beyond that:

- **Asserts on live cluster state**, not just a single pod exit code — it polls arbitrary
  resources and field values until they match or time out.
- **Orchestrates a dependency graph** of setup/apply/verify steps with timeouts, not one hook pod.
- **Expands a test matrix** across product versions and feature flags.
- **Reports readable progress and diffs** across many tests, and labels/cleans up namespaces.
- **Reuses the same definition to install demos** (assertions off).

Where Helm *is* relevant: some products are installed via Helm charts. bbq's plan is to support
that through the existing `run:` step (call `helm` directly) and, if it earns its keep, a native
`helm:` step later. bbq drives the test; Helm remains one way to put software on the
cluster.

## Roadmap headlines

Not yet implemented but planned: true parallel execution of ready DAG tasks, CEL-based assertions,
the remaining matchers (`$bbq/greaterThan`, `$bbq/notEmpty` — `$bbq/regex` is in), partial/by-field
array matching, `exclude:` constraints and `--sample/--seed`
for the matrix, `patch:`/`helm:` step types, reusable task libraries (`uses:`/`with:`), global
`preTasks` (install operators once), cluster-state dumps on failure, JUnit output, and shared-cluster
orchestration.

## Design values

Rust, readability and maintainability over cleverness, MVP-first with capabilities added over time,
and an architecture (the `Reactor` trait, pure-functions-at-the-core) that keeps the tool itself
easy to unit-test. snake_case everywhere so Tera dot-notation works (`consts.zookeeper_version`).
