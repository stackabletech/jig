# A tour of jig

Six test cases, in order, covering every feature jig has.
Each one runs on its own against any Kubernetes cluster — no operators, no CRDs, nothing to install first.

Read the case files as you go.
They are the explanation: the comments in them say why each thing is written the way it is, and the tour is arranged so that each case only uses what the ones before it introduced.

If you want the reference rather than a tour, that is [docs/reference.md](../../docs/reference.md).

## Before you start

You need a cluster you do not mind writing to, a kubeconfig pointing at it, and `jig` on your `PATH`.
`kind create cluster` or `k3d cluster create` is enough.
Nothing here deploys a product, so a two-node throwaway cluster is fine.

Everything below assumes you are at the root of this repository.
Check the setup with the two commands that need no cluster at all:

```bash
jig lint --test-directory examples/tour/tests           # every case, every problem checkable offline
jig list cases --test-directory examples/tour/tests --expanded
```

`lint` should report six cases and nothing to report.
`list cases` prints each case and how many combinations it has, which is the first thing worth understanding: **one case can be many runs.**

## The tour

Run them in order.
Each command is one case, and each takes well under a minute.

### 1. A test case at all

```bash
jig run --case 01-hello --test-directory examples/tour/tests
```

A case is a directory containing `<dirname>.yaml`.
There is no list to register it in, and no file that has to know it exists.

Open [`01-hello/01-hello.yaml`](tests/01-hello/01-hello.yaml).
It has three tasks, and `needs:` is the only thing deciding their order.
Then open [`01-hello/configmap.yaml`](tests/01-hello/configmap.yaml), which is where the idea that makes jig different lives: **an assertion is a manifest with a label on it.**

The first document in that file is applied to the cluster.
The second is not — it carries `jig.stackable.tech/assertion: exists`, so instead of being applied it is polled against the live object until every field it declares matches.
The two sit next to each other, in the same file, in the same language.

Only declared fields have to match, so an assertion never has to mention `uid`, `resourceVersion`, or the thirty fields Kubernetes filled in that the test does not care about.

[`absent.yaml`](tests/01-hello/absent.yaml) is the other kind: an assertion that an object is *not* there.

### 2. Values a test cannot know in advance

```bash
jig run --case 02-matchers --test-directory examples/tour/tests
```

A generated session id, a port the cluster picked, a config file that moves with the product.
Asserting those literally means editing the test every release, so [`02-matchers/assertions.yaml`](tests/02-matchers/assertions.yaml) asserts their *shape* instead.

- `$jig/regex` — the value matches a pattern. It must describe the whole value: jig compiles it as `^(?:…)$`, so a prefix cannot under-constrain by accident.
- `$jig/lines` — these lines are present, in order, ignoring what is between them. Use it rather than matching a whole config file, so a line added upstream does not fail the test.
- `$jig/notEmpty` — something was generated, and what it is does not matter.
- `$jig/exact` — a flag on the mapping it sits in, turning subset matching off. A key the object has and the assertion does not declare becomes a mismatch, which is the only way to catch a key appearing that nobody intended.
- `$jig/fromFile` — the one directive for a document being *applied* rather than asserted. It reads a file's bytes verbatim, so a fixture stays a file.

### 3. A document inside a value

```bash
jig run --case 03-embedded --test-directory examples/tour/tests
```

Product configuration usually arrives as one string inside a ConfigMap: an XML file, a YAML document, a JSON blob.
Comparing that as text fails on formatting nobody cares about, and comparing it line by line proves less than it looks — asserting that two lines exist still passes when the values have been swapped between them.

`$jig/xml`, `$jig/yaml` and `$jig/json` parse the string and match against the structure.
[`03-embedded/assertions.yaml`](tests/03-embedded/assertions.yaml) shows a selector picking one element out of a repeated list, and a matcher nested inside a parsed document.

### 4. One case, several runs

```bash
jig run --case 04-dimensions --test-directory examples/tour/tests --all
```

A **dimension** is something the suite varies — a product version, a TLS flag.
A **fact** is something about the cluster jig found by looking, such as whether it is OpenShift.
A case expands over the dimensions it declares and no others, so adding a dimension to `jig.yaml` does not multiply every case in the directory.

That command runs four combinations, each in its own namespace, each passing or failing on its own.
To run one of them, paste a line from the expanded listing:

```bash
jig list cases --test-directory examples/tour/tests --expanded
jig run --case 04-dimensions --test-directory examples/tour/tests --set colour=green,strict=true
```

[`04-dimensions/config.yaml`](tests/04-dimensions/config.yaml) shows a dimension changing the *shape* of a document rather than only a value, and [`04-dimensions.yaml`](tests/04-dimensions/04-dimensions.yaml) shows `if:` skipping a task — reported as skipped, not as passed.

A **preset** is a named way to run the suite. This suite has two:

```bash
jig run --preset passing --test-directory examples/tour/tests   # the five cases that pass
jig run --preset newest --test-directory examples/tour/tests    # tracks the last declared version
```

### 5. Every step type

```bash
jig run --case 05-steps --test-directory examples/tour/tests
```

[`05-steps/05-steps.yaml`](tests/05-steps/05-steps.yaml) is the reference in miniature: all five step types, plus the things that modify them.

- `manifests:` — apply a file, poll the assertions in it.
- `run:` — execute once. Exit 0 passes.
- `assert:` — execute until it exits 0 or the deadline passes. For a claim that *becomes* true.
- `helm:` — always `upgrade --install`, into the test namespace. The chart here is on disk, so the tour needs no chart repository.
- `patch:` — change fields on an object that already exists.

And around them: `timeout:` on a step as well as a task, `remains:` to hold an assertion for a while after it first matches, `vars:` to read a value out of the live cluster and use it in a later step, and `program:` to run a script inside a pod instead of a shell command on your machine.

### 6. What a failure looks like

```bash
jig run --case 06-failing --test-directory examples/tour/tests
```

**This case fails on purpose.** It is the most useful one in the tour, because failure output is what you will actually spend time reading.

Look for three things:

- a **field-level diff**, not two objects to compare by eye — three mismatches here, all three named;
- the **reproduce command** for exactly that combination, ready to paste;
- the task that never ran, reported as **skipped** rather than as a second failure.

A failure caused by the cluster rather than by a field also carries the Kubernetes events that
explain it, and the unready pods.
Nothing is wrong with the cluster here, so this case shows none — `examples/failing/tests/stuck-pod`
is the one to run for that.

The namespace is kept when a case fails, because a failure is when you want to look at the pods:

```bash
kubectl get all -l app.kubernetes.io/managed-by=jig -A
```

## Running everything

```bash
jig run --preset passing --test-directory examples/tour/tests   # green
jig run --test-directory examples/tour/tests                    # red, because of case 6
```

A bare run includes `06-failing`, so it ends red by design.
The `passing` preset exists to leave it out.

## Cleaning up

Every combination gets its own namespace, labelled so it can be found again:

```bash
kubectl delete ns -l app.kubernetes.io/managed-by=jig
```

`--cleanup always` removes them even when a case fails, and `--cleanup never` keeps them even when it passes.

## Where to go next

- [docs/reference.md](../../docs/reference.md) — every config key, step type, directive, template variable and CLI flag.
- `examples/failing/tests` — more cases that fail on purpose, one per kind of failure, for reading the output without breaking anything yourself.
- `jig lint --test-directory <dir>` on your own tests. It finds what is checkable without a cluster, including assertions that cannot fail.
