# jig

A Kubernetes integration-test runner.

You point it at a directory of test cases.
Each case is a graph of tasks that apply manifests to a real cluster, wait for the cluster to reach a declared state, and run commands.
When something fails, jig tells you which field of which object was wrong.

It replaces [kuttl](https://kuttl.dev) for testing the Stackable Data Platform (SDP) operators.

## A test case

A case is a directory containing `<dirname>.yaml`:

```yaml
# tests/hello/hello.yaml
tasks:
  - id: config
    steps:
      - manifests: configmap.yaml

  - id: pod
    needs: [config]
    steps:
      - manifests: pod.yaml
```

Assertions live in the manifest files, beside what they describe.
A document labelled `jig.stackable.tech/assertion: exists` is not applied — it is polled against the live cluster until its fields match, or the task's deadline passes:

```yaml
# tests/hello/configmap.yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: jig-demo
  namespace: "{{ namespace }}"
data:
  greeting: "{{ consts.greeting }}"
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: jig-demo
  namespace: "{{ namespace }}"
  labels:
    jig.stackable.tech/assertion: exists
data:
  greeting: "{{ consts.greeting }}"
```

Only the declared fields have to match, so an assertion does not have to name things like `uid` and `resourceVersion` and other fields, which are not important to test.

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

There is a flake, so a nix user needs neither a toolchain nor a clone:

```bash
nix run git+ssh://git@github.com/stackabletech/jig -- list cases --test-directory examples/demo/tests
nix profile install git+ssh://git@github.com/stackabletech/jig
```

Inside a clone, `nix develop` gives a shell with rustup, prek, kubectl and helm.

Without flakes enabled, `nix-build` produces the same binary and `nix-shell` the same dev shell, through `default.nix` and `shell.nix`.

Once a `jig-x.y.z` tag is pushed, the release workflow attaches a binary and a CycloneDX SBOM for linux and macOS on x86_64 and aarch64, and installing becomes a download.

jig runs other command-line tools rather than talking to them as libraries, so these have to be on `PATH`:

| Tool | Needed for |
| --- | --- |
| `bash` | every `run:` and `assert:` step |
| `kubectl` | `program:` steps, which copy a file into a pod and execute it |
| `helm` | `helm:` steps |

A nix-built jig carries its own copies of all three, reached only when the `PATH` has none.

A kubeconfig pointing at the cluster to test against is the only other requirement.

## Running it

```bash
jig run --case hello --test-directory examples/demo/tests   # against a cluster
jig render --case hello --test-directory examples/demo/tests  # no cluster: render and validate
jig lint --test-directory examples/demo/tests               # no cluster: check every case
jig list cases --test-directory examples/demo/tests --expanded
```

Each case gets its own namespace, labelled so a failed run can be found and cleaned up:

```bash
kubectl delete ns -l app.kubernetes.io/managed-by=jig
```

## What it does

- **A task graph.** `needs:` decides what may run.
  A task whose dependency failed is skipped rather than reported as a second failure.
  Cycles and unknown dependencies are refused before anything reaches the cluster.
- **Five step types.** `manifests:`, `run:` (once), `assert:` (until it passes or the deadline), `helm:`, and `patch:`.
- **A dimension matrix.** A suite declares what it varies — a product version, a TLS flag — and a case declares, which of those it uses.
  `--all` runs every combination, each in its own namespace, `--set` selects one.
- **Cluster facts.** Whether the target is OpenShift is detected, and can be used as a `fact` in tests.
- **Matchers, for values a test cannot know in advance.** `$jig/regex`, `$jig/lines`, `$jig/notEmpty`, `$jig/exact`, `$jig/fromFile`, `$jig/xml` / `$jig/yaml` / `$jig/json`.
- **Failure output as a product.** A field-level diff rather than two objects to compare by eye, the Kubernetes events that explain it, and the exact command that reproduces that one combination.
- **Machine-readable results.** `--report-json` for a retry harness, `--log-json` for NDJSON, `--otlp` for OpenTelemetry spans.

## Why this and not one of the other tools

We used kuttl for years and are grateful to the maintainers for their work.
It allowed us to get started years ago.
We've since learned that we at Stackable run one of the more complicated test setups in regards to Kubernetes testing out there and we stumbled over many larger and minor issues.
Some we worked around by writing tooling around it, others we tried to get fixed upstream and some were just unsolvable with the current architecture of kuttl.

That is why we decided to take what we learned in almost six years of running kuttl and build the tool based on those learnings.
We did not find anything else out that matched what we need.

## Documentation

- **[docs/reference.md](docs/reference.md)** — the language. Every config key, step type, directive,
  template variable and CLI flag.
- **[AGENTS.md](AGENTS.md)** — working on jig itself.

## Licence

Apache-2.0. See [LICENSE](LICENSE).
