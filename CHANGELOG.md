# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

The first release of jig, a Kubernetes integration-test runner for the Stackable Data Platform (SDP) operators that replaces kuttl.
The language is described in [docs/reference.md](https://github.com/stackabletech/jig/blob/main/docs/reference.md), and what a run does to a cluster and reports to CI in [docs/operations.md](https://github.com/stackabletech/jig/blob/main/docs/operations.md).

### Added

- A case is a DAG of tasks with `needs:`, `if:`, `vars:` read from the live cluster, and a deadline per task. A task whose dependency failed is skipped, and cycles or unknown dependencies are refused before anything reaches the cluster.
- Steps: `manifests:`, `run:`, `check:` (retried until the deadline), `helm:`, `patch:` and `delete:`, plus `remains:` for a claim that has to keep holding.
- `run:` and `check:` take a shell command, or a program to copy into a pod and execute there.
- Assertions live in the manifest files as documents labelled `jig.stackable.tech/assertion`, matched as a subset of the live object, and a failure shows a field-level diff with the Kubernetes events that explain it.
- Matchers for values a test cannot know in advance: `$jig/exact`, `$jig/regex`, `$jig/lines`, `$jig/notEmpty`, `$jig/fromFile`, `$jig/sameAs` for a value that equals another field of the object, `$jig/absent` for a key that must not be there, and `$jig/xml`, `$jig/yaml` and `$jig/json` for assertions inside an embedded document.
- Tera templating with `consts:`, dimension values, `vars:` and cluster facts. The `openshift` fact is detected from the API groups and can be overridden with `--fact`.
- A dimension matrix declared in `jig.yaml`: `--all` runs every combination in its own namespace, `--set` selects one, `--preset` names a set, `--add` and `--image` test a value or an image the suite does not declare, and `--parallel` runs several combinations at once.
- `--repeat` runs each selected combination several times and reports how many attempts failed, `--fail-fast` stops on the first failure, `--max-timeout` caps every task deadline, and `--no-assertions` applies everything and asserts nothing, for demos.
- `jig render` and `jig lint` check a suite without a cluster, and `jig list cases` and `jig list dimensions` show what a run would do.
- Every namespace and object jig creates is labelled, a failed namespace is kept by default, and teardown deletes in reverse apply order. `jig cleanup` removes what earlier runs left, by run or altogether.
- The failure report ends each failed combination with the command that reproduces it.
- `--report-junit` writes JUnit XML, `--report-json` writes machine-readable results, `--report-markdown` writes a summary for a pull request comment, `--dump-dir` saves a failed namespace's objects, events and container logs (`--dump-on always` a passed one's too), and `--otlp` exports the run as OpenTelemetry spans.
- Distinct exit codes for a red result (`1`), a run that refused to start (`2`), a run the environment stopped (`3`) and an interrupt (`130`), so CI can tell a broken product from a broken cluster.
