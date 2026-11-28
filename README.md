# jig

A Kubernetes integration-test runner.

You point it at a directory of test cases.
Each case is a graph of tasks that apply manifests to a real cluster, wait for the cluster to reach a declared state, and run commands.
When something fails, jig tells you which field of which object was wrong.

It replaces [kuttl](https://kuttl.dev) for testing the Stackable Data Platform (SDP) operators.

## Installing

There are no releases yet, so build it.
This needs a Rust toolchain and read access to this repository.

```bash
cargo install --git ssh://git@github.com/stackabletech/jig.git jig-cli
```

That installs a binary called `jig` into `~/.cargo/bin`.
To work on jig instead, clone it and use `target/release/jig`:

```bash
cargo build --release
```

A `jig-x.y.z` tag makes the release workflow attach a binary and a CycloneDX SBOM for Linux (static, musl) and macOS on x86_64 and aarch64, and publish a container image with jig, kubectl, helm and stackablectl, built from [docker/Dockerfile](docker/Dockerfile).
How an operator repository runs a released jig in CI is in [docs/operations.md](docs/operations.md#running-jig-in-ci).

jig runs other command-line tools rather than talking to them as libraries, so these have to be on `PATH`:

| Tool | Needed for |
| --- | --- |
| `bash` | every `run:` and `check:` step |
| `kubectl` | `program:` steps, which copy a file into a pod and execute it |
| `helm` | `helm:` steps |

A kubeconfig pointing at the cluster to test against is the only other requirement.

## A first test

This needs `jig` from [Installing](#installing), `kubectl`, and a kubeconfig pointing at a disposable cluster.
Create four files in an empty directory, and run jig from there, where it finds `tests/jig.yaml` without `--test-directory`:

```yaml
# tests/jig.yaml
consts:
  greeting: hello
```

A case is a directory holding a scenario file named after it.
Each task is a list of steps, and `needs:` orders the tasks:

```yaml
# tests/web/web.yaml
tasks:
  - id: config
    steps:
      - manifests: config.yaml

  - id: pod
    needs: [config]
    steps:
      - manifests: pod.yaml
      - check: kubectl -n {{ namespace }} exec web -- cat /config/greeting | grep -qx "{{ consts.greeting }}"
```

A manifest file holds what to apply and, labelled `jig.stackable.tech/assertion: match`, what to wait for.
An assertion is not applied: it is polled against the live cluster until the fields it declares match, or the task's deadline passes.
Only the declared fields have to match, so it leaves out `uid`, `resourceVersion` and everything else the test does not care about:

```yaml
# tests/web/config.yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: web
data:
  greeting: "{{ consts.greeting }}"
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: web
  labels:
    jig.stackable.tech/assertion: match
data:
  greeting: "{{ consts.greeting }}"
```

```yaml
# tests/web/pod.yaml
apiVersion: v1
kind: Pod
metadata:
  name: web
spec:
  terminationGracePeriodSeconds: 0   # sleep ignores SIGTERM, so teardown would wait 30s
  containers:
    - name: web
      image: busybox:1.37
      command: ["sleep", "infinity"]
      volumeMounts:
        - name: config
          mountPath: /config
  volumes:
    - name: config
      configMap:
        name: web
---
apiVersion: v1
kind: Pod
metadata:
  name: web
  labels:
    jig.stackable.tech/assertion: match
status:
  phase: Running
```

`{{ namespace }}` and `{{ consts.greeting }}` are [Tera](https://keats.github.io/tera/docs/) templates, rendered the same way in manifests and in commands.
Check the case without a cluster, then run it:

```bash
jig lint                # every case: 1 case checked, nothing to report
jig render --case web   # what the case applies and asserts, rendered
jig run --case web      # 1 passed, 0 failed, 0 skipped of 1 combination
```

The run creates its own namespace, `jig-web-<random>`, and deletes it once the case passes.
To see a failure, change `greeting` in the ConfigMap assertion in `config.yaml` and run `jig run --case web --timeout 20s`, since the default deadline is five minutes.
The report shows the field that differs, keeps the namespace for inspection and prints the command that deletes it.
[How a run is put together](docs/reference.md#how-a-run-is-put-together) names the parts of a run, and the rest of the reference covers each of them.

## Running it

[examples/demo](examples/demo) holds one case, `hello`, that needs no CRDs:

```bash
jig run --case hello --test-directory examples/demo/tests   # against a cluster
jig render --case hello --test-directory examples/demo/tests  # no cluster: render and validate
jig lint --test-directory examples/demo/tests               # no cluster: check every case
jig list cases --test-directory examples/demo/tests --expanded
```

Each combination gets its own namespace, labelled so what a run kept after a failure can be found and removed:

```bash
jig cleanup --run <id>          # the id is on the last line of the run
jig cleanup --all --dry-run     # everything jig created on the cluster
```

## What it does

- **A task graph.** `needs:` decides what may run.
  A task whose dependency failed is skipped rather than reported as a second failure.
  Cycles and unknown dependencies are refused before anything reaches the cluster.
- **Six step types.** `manifests:`, `run:` (once), `check:` (until it passes or the deadline), `helm:`, `patch:` and `delete:`.
- **Three kinds of assertion.** `match` waits for one object to match, `absent` for one to be gone, and `all` for every object of a kind carrying the given labels to match.
- **A dimension matrix.** A suite declares what it varies — a product version, a TLS flag — and a case declares which of those it uses.
  `--all` runs every combination, each in its own namespace, and `--set` pins a dimension to one value or replaces a string const for one run.
- **Cluster facts.** Whether the target is OpenShift is detected, and can be used as a `fact` in tests.
- **Matchers, for values a test cannot know in advance.** `$jig/regex`, `$jig/lines`, `$jig/notEmpty`, `$jig/exact`, `$jig/fromFile`, `$jig/sameAs`, `$jig/absent`, `$jig/xml` / `$jig/yaml` / `$jig/json`.
- **Failure output as a product.** A field-level diff rather than two objects to compare by eye, the Kubernetes events that explain it, and the exact command that reproduces that one combination.
- **Machine-readable results.** `--report-json` for a retry harness, `--report-junit` for a CI test view, `--report-markdown` for a pull request comment, and `--otlp` for OpenTelemetry spans.

## Why this and not one of the other tools

We used kuttl for years and are grateful to the maintainers for their work.
It allowed us to get started years ago.
We've since learned that we at Stackable run one of the more complicated test setups in regards to Kubernetes testing out there and we stumbled over many larger and minor issues.
Some we worked around by writing tooling around it, others we tried to get fixed upstream and some could not be solved within kuttl's architecture.

That is why we decided to take what we learned in almost six years of running kuttl and build the tool based on those learnings.
We did not find anything else out that matched what we need.

## Documentation

- **[docs/reference.md](docs/reference.md)** — the language: every config key, step type, directive, template variable and CLI flag.
  Start with [How a run is put together](docs/reference.md#how-a-run-is-put-together), which defines the terms the rest uses.
- **[docs/operations.md](docs/operations.md)** — what a run leaves on the cluster, exit codes, reports and traces.
- **[AGENTS.md](AGENTS.md)** — working on jig itself.

## Licence

Apache-2.0. See [LICENSE](LICENSE).
