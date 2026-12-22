# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added

- `jig describe` prints a suite as one JSON document: its cases with their combination counts and default combinations, dimensions, presets, operators, const names and `jig run`'s flags, for a tool that builds command lines. It only parses the files under the test directory, so it can run on a pull request nobody has reviewed.
- `jig run` takes `--case` more than once and runs exactly the named cases in one run, with one startup and one set of reports, in the suite's order. Each runs the combinations it runs when named alone. An unknown name, a name given twice and a preset with `cases:` are refused before anything runs.
- A case's `known_defect:` names a product defect that makes it fail, optionally for the combinations an `if:` selects and for one task's failure only. Such a combination that fails is an expected failure and leaves the run green, and one that passes fails the run with a message to remove the marker. The reports record both, and `jig describe` lists the marker.
- `jig lint` warns about a declared dimension value that neither `--all` nor any preset runs, such as one every case narrows away with `last`. The warning names the dimension, the value and why, and fails lint only under `--deny-warnings`. A preset's `others:` value that a dimension of one of its cases does not have is an error.

### Changed

- `--report-json`'s `schema` is `2`, since a combination's `outcome` can be `expected_failure` or `unexpected_pass`, with the defect under `known_defect`.
- `jig run --help` names what `--set`, `--add`, `--image`, `--fact`, `--operator`, `--case`, `--preset`, `--parallel` and the duration flags take, such as `--operator <NAME=VERSION>` and `--timeout <DURATION>`.
- When stackablectl exits 0 but jig cannot read its JSON, or the JSON has a changed format, the error names the command and quotes its output, cut at 20 lines or 2 KiB. Before the first case this stops the run with exit 3, and a failed suite install keeps its own error beside it.

### Fixed

- `jig lint` and `jig render` accept a `vars:` or `bind:` value as the bound of `$jig/gt`, `$jig/ge`, `$jig/lt`, `$jig/le`, `$jig/between` and a `$jig/metric` value, which the run already compared. They refused it as text.
- Teardown, `jig cleanup` and `--dump-dir` also find a kind its API group serves only at a version other than the preferred one, such as `TrinoCluster`. `jig cleanup` stalled on such a namespace, because the operator recreated what it deleted.
- `jig run` no longer fails on `jig.yaml`'s `operators:`, `--release`, a case's `operators:` or an `operators:` step when an out-of-date stackablectl prints its update notice after the JSON ([#33]).
- `jig run` no longer fails with `failed to read Service <namespace>/<name>` when a `*.stackable.tech` CRD left behind by a removed operator names a conversion webhook Service that is gone, and no longer refuses to install that operator as if it ran in another namespace ([#34]).
- `jig run` no longer refuses a suite install, a case's `operators:` or an `operators:` step on a cluster whose operators have run for hours: once the kubelet rotates an operator's log and the version line with it, jig reads the version from the operator's image tag.

[#33]: https://github.com/stackabletech/jig/pull/33
[#34]: https://github.com/stackabletech/jig/pull/34

## [0.1.0] - 2026-12-02

The first release of jig, a Kubernetes integration-test runner for the Stackable Data Platform (SDP) operators that replaces kuttl.
The language is described in [docs/reference.md](https://github.com/stackabletech/jig/blob/main/docs/reference.md), and what a run does to a cluster and reports to CI in [docs/operations.md](https://github.com/stackabletech/jig/blob/main/docs/operations.md).

### Added

- A case is a DAG of tasks with `needs:`, `if:`, `vars:` read from the live cluster, and a deadline per task.
  A task whose dependency failed is skipped, and cycles or unknown dependencies are refused before anything reaches the cluster.
- Steps: `manifests:`, `run:`, `check:` (retried until the deadline), `helm:`, `patch:` and `delete:`, plus `remains:` for a claim that has to keep holding.
  `patch:` with `subresource: status` writes an object's status.
- `run:` and `check:` take a shell command, a program to copy into a pod and execute there, an `http:` request sent from a pod with its expected `response:` and credentials read from a Secret, or a `log:` read of lines a container's log has to contain or lack.
- `bind:` on `run:` and `check:` keeps a value the command printed for later steps, and a value bound as a secret is redacted from the output and the reports.
- `rejected:` claims that an apply, a patch, a command or an `http:` request is refused with the given text, and `control:` that the same request or command succeeds first.
- `namespaces:` gives a case more namespaces, `pod: <name>/<pod>` runs a program or an `http:` request in a pod of one of them, and `as:` runs a step as a ServiceAccount.
- A case's `operators:` installs an SDP release with stackablectl before its first task and removes it at teardown, an `operators:` step moves those operators to another release and fails on a Warning Event about a Stackable object after it, and an `operator:` step stops an operator for the rest of its task.
- `jig.yaml`'s `operators:` lists the SDP operators a suite needs, and `jig run` installs those the cluster lacks with stackablectl before the first case and leaves them installed.
  `--release <sdp-release>` installs them at the versions an SDP release names, and templates read it as `{{ release }}` (the demo suite's cases read their release from it, so `--set release=...` there is refused as an unknown name), `--operator <name>=<version>` installs another version, `--skip-operator` and `--skip-release` leave operators to whatever the cluster runs, and a run is refused when an operator is installed at another version, its pods run another build than the installed release, or another active run needs one. The operators of SDP 25.11 and older, which serve no conversion webhook, are found by their Helm release.
- `exclusive: true` marks a case that changes cluster-wide state: its combinations run one at a time, and a Lease keeps every other jig run off the cluster while it runs.
  A run whose Lease is deleted while it runs, by `jig cleanup --all` or by a run on a machine whose clock runs ahead, stops after the case running then, with exit 3.
- Assertions live in the manifest files as documents labelled `jig.stackable.tech/assertion`, matched as a subset of the live object, and a failure shows a field-level diff with the Kubernetes events that explain it.
- `all` asserts every object of a kind carrying the given labels, `jig.stackable.tech/count` requires exactly that many, and a count of `"0"` that none is left.
  `any` asserts an Event by what it says, or with a count of `"0"` that no such Event exists.
- A list is matched by the list-map keys its schema declares, and otherwise whole, so an element more or less is a mismatch.
  `conditions[type=Ready]` selects one element.
- Matchers for values a test cannot know in advance: `$jig/exact`, `$jig/regex`, `$jig/contains` for a fixed substring, `$jig/lines`, `$jig/notEmpty`, `$jig/fromFile`, `$jig/sameAs` for a value that equals another field of the object, `$jig/absent` for a key that must not be there, `$jig/gt`, `$jig/ge`, `$jig/lt`, `$jig/le` and `$jig/between` for a number in range, `$jig/metric` for a sample in Prometheus text, and `$jig/xml`, `$jig/yaml` and `$jig/json` for assertions inside an embedded document.
- Tera templating with `consts:`, dimension values, `vars:` and cluster facts.
  The `openshift` fact is detected from the API groups and can be overridden with `--fact`.
  A read of a dimension, const or fact that does not exist is an error naming the closest declared name, so a misspelt name in an `if:` fails its task rather than skipping it.
- A dimension matrix declared in `jig.yaml`: `--all` runs every combination in its own namespace, `--set` selects one, `--preset` names a set, `--add` and `--image` test a value or an image the suite does not declare, and `--parallel` runs several combinations at once.
- `--repeat` runs each selected combination several times and reports how many attempts failed, `--fail-fast` stops on the first failure, `--shard i/n` runs one of n parts of a run so it can be spread over n clusters, `--pause-on-failure` waits before a failed combination's teardown so its namespace can be inspected, `--max-timeout` caps every task deadline, and `--no-assertions` applies everything and asserts nothing, for demos.
- `jig render` and `jig lint` check a suite without a cluster, and `jig list cases` and `jig list dimensions` show what a run would do.
- `jig docs` prints the reference and the operations page as built into the binary: an index of their headings, a whole page, or the sections whose heading contains the words given.
- Every namespace and object jig creates is labelled, a failed namespace is kept by default, and teardown deletes in reverse apply order.
  `jig cleanup` removes what earlier runs left, by run or altogether.
- The failure report ends each failed combination with the command that reproduces it.
- Ctrl+C tears down every running combination and ends the run with the list of combinations and the counts, recording the cases it never reached as skipped.
- `--report-junit` writes JUnit XML, `--report-json` writes machine-readable results with each step's start and duration, `--report-markdown` writes a summary for a pull request comment, `--dump-dir` saves a failed namespace's objects, events and container logs (`--dump-on always` a passed one's too), and `--otlp` exports the run as OpenTelemetry spans.
- A run reads the kubeconfig once, at its current context or the one `--context` names, and every command it starts gets a copy pinned to that context, so a context switch elsewhere during the run does not move it to another cluster.
- Distinct exit codes for a red result (`1`), a run that refused to start (`2`), a run the environment stopped (`3`) and an interrupt (`130`), so CI can tell a broken product from a broken cluster.
