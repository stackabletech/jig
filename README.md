# jig

Point jig at a directory of test cases and it runs them against a real Kubernetes cluster.
Each case is a graph of tasks that apply manifests, wait for the cluster to reach a declared state, and run commands.
When something fails, jig tells you which field of which object was wrong.

It replaces [kuttl](https://kuttl.dev) for testing the Stackable Data Platform (SDP) operators.

## Installing

Download the binary for your platform from the [latest release](https://github.com/stackabletech/jig/releases/latest), check it against the `.sha256` next to it, and put it on `PATH` as `jig`:

```bash
gh release download jig-0.1.0 --repo stackabletech/jig --pattern 'jig-x86_64-unknown-linux-musl*'
sha256sum -c jig-x86_64-unknown-linux-musl.sha256
install -m 0755 jig-x86_64-unknown-linux-musl ~/.local/bin/jig
```

On macOS, check the checksum with `shasum -a 256 -c` instead of `sha256sum -c`.

Each release has binaries for Linux (static, musl) and macOS on x86_64 and aarch64, each with a CycloneDX SBOM, and the image `oci.stackable.tech/sdp/jig:<version>` with jig, kubectl, helm and stackablectl, built from [docker/Dockerfile](docker/Dockerfile).
[RELEASE.md](RELEASE.md) says how a release is cut.

To build from source instead, which needs a Rust toolchain:

```bash
cargo install --locked --git https://github.com/stackabletech/jig.git --tag jig-0.1.0 jig-cli
```

That installs `jig` into `~/.cargo/bin`.
To work on jig, clone it and use `target/release/jig` from `cargo build --release`.

How an operator repository runs jig in CI is in [docs/operations.md](docs/operations.md#running-jig-in-ci).

jig runs other command-line tools rather than talking to them as libraries, so these have to be on `PATH`:

| Tool | Needed for |
| --- | --- |
| `bash` | every `run:` and `check:` step |
| `kubectl` | `program:` steps, which copy a file into a pod and execute it, and `http:` steps, which run `curl` in a pod |
| `helm` | `helm:` steps |
| `stackablectl` | a suite whose `jig.yaml` lists `operators:`, and cases with `operators:` |

A kubeconfig pointing at the cluster to test against is the only other requirement.
jig reads it once, at its current context or the one `--context` names, and stays on that cluster until the run ends.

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
jig docs upgrade test                                       # the reference, as built into this jig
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
- **Eight step types.** `manifests:`, `run:` (once), `check:` (until it passes or the deadline), `helm:`, `patch:`, `delete:`, `operators:` to move a case's operators to another SDP release, and `operator:` to stop an operator for part of a task.
  `patch:` with `subresource: status` writes an object's status.
- **More than shell commands.** `run:` and `check:` take a shell command, a program to run in a pod, an `http:` request sent from a pod and judged by its status, headers and body, or a `log:` read of lines a container's log has or lacks.
  `bind:` keeps a value a command printed for later steps, and a secret one is redacted from the output.
- **Claims that something is refused.** `rejected:` says an apply, a patch, a command or a request has to be refused, and with what text.
  `control:` says the same request, or the same command, has to succeed first, so a step that fails for an unrelated reason does not pass as refused.
- **Several namespaces and identities.** `namespaces:` gives a case more namespaces, `pod: <name>/<pod>` runs a program or a request in a pod of one of them, and `as:` runs a step as a ServiceAccount.
- **Four kinds of assertion.** `match` waits for one object to match, `absent` for one to be gone, `all` for every object of a kind carrying the given labels to match, and `any` for an Event to match.
  `jig.stackable.tech/count` makes `all` claim exactly that many objects, and `"0"` claims that none is left, or with `any` that no such Event exists.
- **Lists matched by key** where the schema declares list-map keys, and otherwise whole, so an element more or less is a mismatch.
- **A dimension matrix.** A suite declares what it varies (a product version, a TLS flag) and a case declares which of those it uses.
  `--all` runs every combination, each in its own namespace, and `--set` pins a dimension to one value or replaces a string const for one run.
- **The operators a suite needs.** `jig.yaml`'s `operators:` lists them as an operator repository's `tests/release.yaml` does, and `jig run` installs those the cluster lacks before the first case, as `scripts/run-tests` does.
  `--release 26.11` tests the suite against an SDP release, `--operator zookeeper=0.0.0-pr123` installs a pull request's build, and `--skip-release` tests against what the cluster runs.
- **Cases that change the cluster for everyone.** A case with `operators:` installs an SDP release before its first task and removes it afterwards.
  `exclusive: true` keeps every other jig run off the cluster while such a case runs.
- **Cluster facts.** Whether the target is OpenShift is detected, and can be used as a `fact` in tests.
- **Matchers, for values a test cannot know in advance.** `$jig/regex`, `$jig/contains`, `$jig/lines`, `$jig/notEmpty`, `$jig/exact`, `$jig/fromFile`, `$jig/sameAs`, `$jig/absent`, `$jig/gt` / `$jig/ge` / `$jig/lt` / `$jig/le` / `$jig/between` for numbers, `$jig/metric` for a sample in Prometheus text, and `$jig/xml` / `$jig/yaml` / `$jig/json`.
- **Failure output as a product.** A field-level diff rather than two objects to compare by eye, the Kubernetes events that explain it, and the exact command that reproduces that one combination.
  `--pause-on-failure` stops before a failed combination's teardown, so its namespace can be inspected as the failure left it.
- **Control over a long run.** `--fail-fast` stops at the first failed combination, `--shard i/n` splits a run over several clusters, and `--repeat` runs each combination several times to measure a flaky failure.
  Ctrl+C tears down what is running and ends with the list of combinations and the counts.
- **Machine-readable results.** `--report-json` for a retry harness, with each step's start and duration, `--report-junit` for a CI test view, `--report-markdown` for a pull request comment, and `--otlp` for OpenTelemetry spans.

## What jig does that kuttl 0.28 does not

The comparison is against kuttl 0.28 with beku and `scripts/run-tests`, which expand the matrix for it in the operator repositories.
Configured with collectors, `reportGranularity: test`, CEL assertions and `.gotmpl.yaml` namespace templating, kuttl 0.28 also gets pod logs and events on failure, one JUnit row per test with its duration, comparisons between objects and per-namespace names, so none of those are listed here.

- **The matrix is typed and checked.** Dimensions are declared in `jig.yaml`, and `--set zookeepr_version=3.9.5` is refused before anything reaches the cluster.
  kuttl has no matrix, and beku ignores a patch naming a dimension that does not exist.
- **`jig lint` checks every case without a cluster**, rendered under its dimensions' default values.
  It reports a manifest that does not render or parse, with file, line and column, a missing file, a `needs:` naming no task, and a dimension `jig.yaml` does not declare.
  kuttl has no lint.
  beku renders the Jinja of every combination without a cluster, but kuttl parses a test's files, `.gotmpl.yaml` included, only when it starts that test on the cluster.
- **Isolation is enforced.** A cluster-scoped object whose name lacks `{{ namespace }}` is refused unless `cluster_scoped:` lists it.
  kuttl can template the namespace into a name but does not require it, and two tests sharing a fixed SecretClass name fail each other.
- **`all` with a count.** `jig.stackable.tech/count: "3"` requires exactly three Pods with the labels, every one ready.
  An unnamed kuttl assert passes when one object matches, and an errors file over the same selector passes when there are none.
  kuttl asserts a number only where one object has it as a field, such as a StatefulSet's `readyReplicas`, because CEL reads named objects only.
- **A hold.** `remains: 30s` fails when a paused cluster scales back up within the 30 seconds after its assertion first matched.
  kuttl has no hold.
- **Diffs of the asserted fields only, lists matched by key.** `env` matches by `name` from the schema's `x-kubernetes-list-map-keys`, and `conditions[type=Ready]` selects one element.
  kuttl diffs the whole object with unasserted fields of 10 lines or more elided, and a list has to match in length and order.
- **Matchers inside embedded documents.** `$jig/xml` diffs one property of a `hive-site.xml` in a ConfigMap.
  kuttl compares that value as one string: an assert matches it whole, and CEL searches its text with `contains` or `matches`.
- **An early stop on a missing image.** An assertion stops 45 seconds after a pod's image pull fails with "not found", naming the pod and the image.
  kuttl waits out the step timeout.

kuttl has what jig does not:

- `--parallel` across test cases.
  jig's `--parallel` runs the combinations of one case at once.
- An errors file over a state an object must not reach.
  jig's `absent` and an `all` with a count of `"0"` claim that no object is there, by name or by labels, and take no other fields.
- `kuttl assert` and `kuttl errors` against a live cluster.
- A kubeconfig per step, for tests across clusters.
  jig's `as:` changes the identity a step uses, not the cluster.
- `crdDir`, `manifestDirs` and commands for the whole suite, and `startKIND` or `startControlPlane` to create the cluster.

## Documentation

- **[docs/reference.md](docs/reference.md)**, the language: every config key, step type, directive, template variable and CLI flag.
  Start with [How a run is put together](docs/reference.md#how-a-run-is-put-together), which defines the terms the rest uses.
- **[docs/operations.md](docs/operations.md)**: what a run leaves on the cluster, exit codes, reports and traces.
- **[AGENTS.md](AGENTS.md)**: working on jig itself.

## Licence

Apache-2.0.
See [LICENSE](LICENSE).
