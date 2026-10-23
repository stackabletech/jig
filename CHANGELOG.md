# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

The first release of jig, a Kubernetes integration-test runner for the Stackable Data Platform (SDP) operators that replaces kuttl.
The language is described in [docs/reference.md](https://github.com/stackabletech/jig/blob/main/docs/reference.md), and what a run does to a cluster and reports to CI in [docs/operations.md](https://github.com/stackabletech/jig/blob/main/docs/operations.md).

### Added

- A case is a DAG of tasks with `needs:`, `if:`, `vars:` read from the live cluster, and a deadline per task. A task whose dependency failed is skipped, and cycles or unknown dependencies are refused before anything reaches the cluster.
- Steps: `manifests:`, `run:`, `assert:` (retried until the deadline), `helm:`, `patch:` and `delete:`, plus `remains:` for a claim that has to keep holding.
- `run:` and `assert:` take a shell command, or a program to copy into a pod and execute there.
- Assertions live in the manifest files as documents labelled `jig.stackable.tech/assertion`, matched as a subset of the live object, and a failure shows a field-level diff with the Kubernetes events that explain it.
- Matchers for values a test cannot know in advance: `$jig/exact`, `$jig/regex`, `$jig/lines`, `$jig/notEmpty`, `$jig/fromFile`, and `$jig/xml`, `$jig/yaml` and `$jig/json` for assertions inside an embedded document.
- Tera templating with `consts:`, dimension values, `vars:` and cluster facts. The `openshift` fact is detected from the API groups and can be overridden with `--fact`.
- A dimension matrix declared in `jig.yaml`: `--all` runs every combination in its own namespace, `--set` selects one, `--preset` names a set, `--add` and `--image` test a value or an image the suite does not declare, and `--parallel` runs several combinations at once.
- `jig render` and `jig lint` check a suite without a cluster, and `jig list cases` and `jig list dimensions` show what a run would do.
- Every namespace and object jig creates is labelled, a failed namespace is kept by default, and teardown deletes in reverse apply order.
- The failure report ends each failed combination with the command that reproduces it.
- `--report-junit` writes JUnit XML, `--report-json` writes machine-readable results, `--dump-dir` saves a failed namespace's objects, events and container logs, and `--otlp` exports the run as OpenTelemetry spans.
- Distinct exit codes for a red result (`1`), a run that refused to start (`2`), a run the environment stopped (`3`) and an interrupt (`130`), so CI can tell a broken product from a broken cluster.
