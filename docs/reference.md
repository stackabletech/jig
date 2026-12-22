# jig language reference

Everything you can write in a jig test, and every flag you can pass.

Running jig in CI, teardown, exit codes and traces: [operations.md](operations.md).
Working on jig itself: [AGENTS.md](../AGENTS.md).
A first case, written and run end to end: [the README](../README.md#a-first-test).

- [How a run is put together](#how-a-run-is-put-together)
- [Layout](#layout)
- [`jig.yaml`](#jigyaml)
- [The scenario file](#the-scenario-file)
- [Steps](#steps)
- [Assertions](#assertions)
- [Matchers and directives](#matchers-and-directives)
- [What jig puts on the objects it touches](#what-jig-puts-on-the-objects-it-touches)
- [Templating](#templating)
- [Cluster facts](#cluster-facts)
- [Command line](#command-line)
- [Reading the output](#reading-the-output)
- [Testing a demo or stack](#testing-a-demo-or-stack)
- [Writing an upgrade test](#writing-an-upgrade-test)
- [Quoting a selector value](#quoting-a-selector-value)

## How a run is put together

These nest, and everything else in this reference is about one of them.

```text
test directory          tests/trino/            one operator's tests
└── case                smoke                   a directory with a scenario file; what you run
    └── combination     trino_version=483       one set of dimension values, one namespace
        └── task        install-postgres        a node in the case's DAG, with needs: and a timeout
            └── step    helm postgresql         one action: apply, run, check, patch, delete, install a chart
                └── assertion  ConfigMap/x      one labelled document inside a manifests: step
```

- A **case** is a directory containing `<dirname>.yaml`.
  `jig run --case smoke` runs one, and `jig run --case smoke --case logging` runs those two.
- A **dimension** is something the run varies: a product version, a bool.
  A case declares which ones it uses.
- A **combination** is one set of dimension values.
  A case using a 3-value and a 2-value dimension has six, each in its own namespace, each passing or failing on its own.
  A case with no dimensions has exactly one.
  The line that ends `jig run` counts combinations as passed, failed or skipped.
- A **task** is a node in the case's DAG.
  It has `needs:`, a timeout, an optional `if:`, and steps.
  The live view and the failure report mark each task as passed, failed or skipped.
- A **step** is one action inside a task, and runs in order with its siblings.
- An **assertion** is a labelled document inside a `manifests:` step.
  One step commonly holds many.

Four more terms appear before their own sections:

- A **const** is a fixed value from `jig.yaml` or the scenario file, read in templates as `{{ consts.<name> }}`.
  See [`consts:`](#consts).
- A **fact** is something jig detects about the cluster, such as whether it is OpenShift, read as `{{ facts.cluster.<name> }}`.
  See [Cluster facts](#cluster-facts).
- A **preset** is a named way to run the suite, declared in `jig.yaml` and selected with `--preset`.
  See [`presets:`](#presets).
- A **directive** is a mapping key starting with `$jig/`, such as `$jig/regex`, that changes how an assertion compares a value or how an applied value is built.
  See [Matchers and directives](#matchers-and-directives).

Two of these collapse in the common case, which is why they get confused.
A case with no dimensions, or a plain `jig run` without `--all` or `--preset`, has a single combination, so "the case ran" and "the combination ran" are the same sentence.
They come apart in a **matrix run**, which is what `--all` or an explicit `--preset` makes.

The live view shows two levels at a time.
In a plain run the rows are **tasks** and a running task expands into its **steps**.
In a matrix run the rows are **combinations** and a running one expands into its **tasks**, the same list you would see at the top level of a plain run, one level in.
The namespace to `kubectl -n` into is on the summary line of a plain run, and on the first line under a running combination, where it stays through teardown.
Neither is left in scrollback once the run ends.
The failure report names the namespace a failed run keeps.

## Layout

```text
tests/jig/                    # --test-directory, searched for without it
├── jig.yaml                  # --config, defaults to <test-directory>/jig.yaml
└── zk-smoke/                 # one directory per case
    ├── zk-smoke.yaml         # the scenario file, named after the directory
    ├── zookeeper.yaml        # manifests and assertions
    ├── setup/
    │   └── limit-range.yaml
    └── test_zookeeper.py     # a program a step runs
```

An operator repository keeps its suite in `tests/jig`, next to its kuttl tests while those exist.

A directory is a test case if it contains `<dirname>.yaml`.
There is no list to register it in.

**Every relative path in a case is relative to the case directory.** `manifests:`, `program:`, and a shell command's own paths: `run: ./check.sh` runs the script sitting next to the scenario file, and `run:` and `check:` execute with the case directory as their working directory.

Each combination gets its own namespace, `jig-<case>-<random>`, labelled `app.kubernetes.io/managed-by=jig`.
The random part is 12 characters, so a case name can have at most 46 before the namespace passes the 63 Kubernetes allows, and `jig lint` reports one that is longer.
[Teardown and kept namespaces](operations.md#teardown-and-kept-namespaces) says when it is left behind and how to delete it.

### Sharing a file between cases

A file two cases both need goes in the test directory, next to `jig.yaml`, and steps reach it as `{{ test_dir }}`:

```yaml
- check: "{{ test_dir }}/check_workers.sh {{ namespace }} 3"
```

The path is absolute, so it does not depend on where you started jig, and it survives the case moving into an operator repo where `tests/trino/` becomes `tests/`.
Quote the string: a YAML scalar starting with `{` is otherwise read as a flow mapping.

The scope is one operator.
Two operators' cases live in directories that become separate repos, so a file both want gets copied, not shared.

## `jig.yaml`

The suite's configuration: the SDP operators it needs, the dimensions a run can vary, the consts every case can read, the labels on each generated namespace, the named ways to run the suite, the exceptions to jig's safeguards, and whether teardown is part of the test.
It sits in the test directory, and `--config` points elsewhere.
Every key is optional, and an unknown key is an error.

```yaml
operators:
  commons: 0.0.0-dev
  secret: 0.0.0-dev
  listener: 0.0.0-dev
  zookeeper: 0.0.0-dev

consts:
  test_namespace_quota: "4"

dimensions:
  zookeeper_version:
    type: image
    values: ["3.9.4", "3.9.5"]
    default: "3.9.4"
  use_server_tls:
    type: bool
  client_security:
    values: ["none", "tls", "tls_auth"]
    default: "none"

presets:
  nightly:
    set:
      zookeeper_version: last
  smoke_latest:
    cases: [zk-smoke]
    others: last

default_preset: nightly
```

Declaring the same name as both a const and a dimension is an error.
Templates reading `consts.<name>` would ignore the dimension, so every combination would render identically and pass.

### `consts:`

Static data the templates read, as `{{ consts.<name> }}`.
Values are any YAML: a scalar, or a table to iterate.
A case can add its own in the same namespace.
See [the scenario's `consts:`](#consts-1), which is where a table about one case belongs.

Not the same thing as a dimension.
A const is fixed.
A dimension is what the run varies.
A string const can still be replaced for one run with `--set`.
See [Replacing a const for one run](#replacing-a-const-for-one-run).

A const or dimension name cannot contain a hyphen.
[Templating](#templating) says why.

### `dimensions:`

What the run varies.

| Form | For | Values |
| --- | --- | --- |
| `type: bool` | a flag | `false`, `true`, in that order, so `last` is `true`. Default `false`, or whatever `default:` declares |
| `type: image` | a product version | from `values:`. `default:` required |
| `values:` alone | anything else | from `values:`. `default:` required |

A value is a string or `true`/`false`.
A number is refused, because YAML has already reshaped it by the time jig sees it: unquoted `3.10` is the number `3.1`, and the dimension would test a version nobody wrote.
Quote it.
Mapping values mean an image dimension, so they want `type: image`.

`default:` must be one of `values:`, written out.
A default outside them is the one combination a plain run tests and `--all` never covers, which makes `jig run` and `jig run --all` disagree about what the suite is.
`last` is not accepted here: it means the last declared value rather than being one, and the three places that take it are a case's own `dimensions:`, a preset's `set:` and a preset's `others:`.

An image dimension is read as two fields, not one string:

```yaml
zookeeper_version:
  type: image
  values:
    - "3.9.4"
    - version: "3.9.5"
      custom_image: "oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev"
  default: "3.9.4"
```

```yaml
image:
  productVersion: "{{ dimensions.zookeeper_version.version }}"
{% if dimensions.zookeeper_version.custom_image %}
  custom: "{{ dimensions.zookeeper_version.custom_image }}"
{% endif %}
```

`custom_image` is always present and `null` when not declared, so a template can test it without a defined-check.
A single `"3.9.5,oci.stackable.tech/..."` string, the form kuttl test definitions use, is rejected rather than split.

`default:` names a version and picks up whatever that entry declares, so a plain run and `--set zookeeper_version=3.9.5` are the same combination rather than two that differ by a null `custom_image`.
Declare a custom image in `values:`, never on the `default:`.

Keep `values:` in version order.
`last` is positional, not a semver comparison.

### `namespace:`

Labels for the namespace jig generates, applied before any task runs:

```yaml
namespace:
  labels:
    - name: pod-security.kubernetes.io/enforce
      value: privileged
      if: facts.cluster.openshift
```

| Key | |
| --- | --- |
| `name:` | required |
| `value:` | required: rendered like every other string in a config, so it can read a dimension |
| `if:` | optional: the same expression as a task's `if:`. Absent means unconditional |

jig applies what is declared and decides nothing, so a case needing `baseline` writes `baseline`.

A value that no label can hold is still a value jig applies.
Unlike its [own provenance labels](#what-jig-puts-on-the-objects-it-touches) these are the config's claim, so a malformed one is the API server's error to report rather than jig's to quietly drop.

### `presets:`

A named way to run the suite.

| Key | |
| --- | --- |
| `set:` | pin dimensions to values |
| `cases:` | only run these cases |
| `others:` | an expression for every dimension a case uses that `set:` does not name |

```yaml
smoke_latest:
  cases: [zk-smoke]
  others: last        # pin everything to its newest value
```

In a matrix run, dimensions the preset does not pin expand across all their values unless `others:` says otherwise.
`last` is the only expression.

`default_preset:` names one to use when `--preset` is absent.
It pins dimensions, and does not turn a plain `jig run` into a matrix run.
Only `--all` or an explicit `--preset` does that.

### `cluster_scoped:` and `unserved_kinds:`

Every cluster-scoped object a case applies needs `{{ namespace }}` in its name, such as `name: nifi-users-{{ namespace }}`, or the run is refused.
`cluster_scoped:` exempts an object owned elsewhere, as described in [`cluster_scoped:`](operations.md#cluster_scoped).
Keep the part before `{{ namespace }}` short where an operator builds a name from the object's: an LDAP bind SecretClass is mounted as the volume `<name>-bind-credentials` and a CA SecretClass as `<name>-ca-cert`, and a volume name has at most 63 characters, the namespace included.
`unserved_kinds:` lets a kind the cluster does not serve at startup past the startup check, for a run that installs it in a way jig cannot see.
See [`unserved_kinds:`](operations.md#unserved_kinds).

### `teardown:`

```yaml
teardown: best_effort
```

Whether a failed teardown fails the combination.
`must_succeed`, the default, fails it: the namespace was still there at `--cleanup-timeout`, or teardown stopped before deleting it, which usually means a finalizer nobody removes.
`best_effort` reports the same and leaves the verdict to the tasks, for a suite whose teardown is not what it tests.
A case's own `teardown:` overrides this one.
A delete teardown carries on past is a warning under both, and a run that keeps the namespace has no teardown to fail.
What a combination failed by teardown looks like is in [A namespace that will not delete](operations.md#a-namespace-that-will-not-delete).

### `operators:` (the SDP operators the suite needs)

```yaml
operators:
  commons: 0.0.0-dev
  secret: 0.0.0-dev
  listener: 0.0.0-dev
  zookeeper: 0.0.0-dev
```

`jig run` installs those the cluster lacks with stackablectl before the first case, waits until each runs its version, and leaves them installed when the run ends.
It is the content of an operator repository's `tests/release.yaml`: each operator as stackablectl names it, such as `spark-k8s`, and its version, where `0.0.0-dev` is the build from `main` and `0.0.0-pr<n>` the build of a pull request.

```text
install        secret=0.0.0-dev, zookeeper=0.0.0-pr123 (--operator) on k3d-test
install        ready after 48s, installed already: commons=0.0.0-dev, listener=0.0.0-dev
```

- **Only the missing operators are installed**, with `stackablectl operator install <name>=<version>... --no-cache`.
  An operator `stackablectl operator installed` reports at its version is left alone, so a second run installs nothing.
- **An operator installed at another version refuses the run**, with [exit code 2](operations.md#exit-codes) and nothing installed.
  jig never upgrades or uninstalls an operator, because whoever installed it may still be using it.
  Uninstall it, or run with one of the flags below: on a cluster with an SDP release installed, `--release <that release>` tests against it and `--skip-release` against whatever it runs.
- **An operator whose CRDs a Service in another namespace serves refuses the run** when stackablectl does not report it.
  `--skip-operator` tests against it.
  A local build Tilt deploys into `stackable-operators` is not caught this way, since Tilt applies the chart without a Helm release: the install fails, and the failure names `--skip-operator`.
- **An operator stackablectl reports at its version whose pods run another build refuses the run**, such as a build Tilt deployed over an installed release, because waiting would not change it.
  `--skip-operator` tests against that build.
- **jig waits until each operator runs its version**, as [`operators:` on a case](#operators) does: every running pod behind its `<name>-operator` Service has logged that `pkg_version`.
  The kubelet rotates the log of an operator that has run for hours, and the startup line naming its version goes with it, so for a container whose log no longer names a `pkg_version`, jig reads the tag of its `<name>-operator` image instead: `oci.stackable.tech/sdp/zookeeper-operator:26.11.0` runs 26.11.0.
  Every running operator container has to be at the version, by its log or by its tag, so in a rolling update an old pod whose log rotated holds the wait until it is gone.
  A logged version always wins over the tag, because the log names the build that runs, and a build Tilt deployed runs an image Tilt tagged, which no release version matches.
  The operators of SDP 25.11 and older serve no conversion webhook, so while a Stackable CRD on the cluster has none, an operator no webhook leads to is judged by the running pods of its Helm release, `app.kubernetes.io/instance=<name>-operator` in `stackable-operators`, its CSI node driver included.
  A pull request build logs `0.0.0-pr<n>`.
  The wait ends after 10 minutes, and an install that fails or runs out stops the run with [exit code 3](operations.md#exit-codes).
- **`--release <sdp-release>`** installs every listed operator at the version that SDP release names, as `stackablectl release describe <sdp-release>` reports it, rather than the version `jig.yaml` gives: `--release 26.11` tests the suite against 26.11, and on a cluster with 26.11 installed installs nothing.
  An operator the release does not contain is an error, unless `--operator` or `--skip-operator` names it.
  The install line, `--report-json` (`"release"`), every JUnit `<testsuite>` (the property `jig.stackable.tech/release`) and the Markdown setup line name the release.
  A suite whose `jig.yaml` lists no `operators:`, such as [a demo suite](#testing-a-demo-or-stack), takes `--release` too: jig installs nothing, checks that stackablectl knows the release, and templates read it as [`{{ release }}`](#templating).
- **`--operator <name>=<version>`** installs another version of a listed operator, such as `--operator zookeeper=0.0.0-pr123`, also on top of `--release`.
  **`--skip-operator <name>`** leaves one to whatever the cluster runs, and **`--skip-release`** installs none of them.
  Each flag naming an operator `operators:` does not list is refused.
- **A run that needs other versions than one still running refuses to start.** Each run records the versions it needs on its [Lease](operations.md#the-operators-a-suite-installs), and refuses when another run's live Lease records a different version of one of them.
- **A suite with `operators:` cannot have a case with its own [`operators:`](#operators)**, which needs a cluster without Stackable CRDs.
  Such a case goes in a suite of its own, as `tests/upgrade` is.
  `jig lint` and `jig run` both refuse it.
- **stackablectl has to be an executable file on `PATH`**, unless the run is given `--skip-release` or skips every operator.

The install comes before the startup block, since the startup checks need the CRDs the operators install, and before them jig has taken the run's Lease.
What it leaves on the cluster is in [The operators a suite installs](operations.md#the-operators-a-suite-installs).

## The scenario file

```yaml
dimensions:
  - zookeeper_version: last     # this case only wants the newest
  - use_server_tls              # every value

tasks:
  - id: install
    timeout: 10m
    steps:
      - manifests: zookeeper.yaml

  - id: verify
    needs: [install]
    if: facts.cluster.openshift
    vars:
      server: {apiVersion: v1, kind: ConfigMap, name: test-zk, field: data.ZOOKEEPER_HOSTS}
    steps:
      - run: kubectl -n {{ namespace }} get pods
```

Eight top-level keys, `dimensions:`, `consts:`, `teardown:`, `exclusive:`, `known_defect:`, `namespaces:`, `operators:` and `tasks:`.
An unknown key is an error.
`teardown:` overrides [`jig.yaml`'s](#teardown) for this case.

### `consts:`

Data this case's templates read, in the same `consts.` namespace as `jig.yaml`'s.
Values are any YAML, so a case can declare a **table** and iterate it:

```yaml
consts:
  rolegroups:
    - {name: coordinator-default, cpu_max: "2",   memory: 4Gi, heap: 3276}
    - {name: worker-from-role,    cpu_max: 600m,  memory: 3Gi, heap: 2457}
```

```yaml
{% for row in consts.rolegroups %}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: trino-{{ row.name }}
  labels:
    jig.stackable.tech/assertion: match
data:
  jvm.config:
    $jig/lines: ["-Xms{{ row.heap }}m", "-Xmx{{ row.heap }}m"]
{% endfor %}
```

The table is visible everywhere the renderer reaches, which includes `run:` steps, so a shell script can be handed the same rows rather than keeping its own copy:

```yaml
- run: >
    ./check_heap.sh {{ namespace }}
    {% for row in consts.rolegroups %}trino-{{ row.name }}-0:{{ row.heap }} {% endfor %}
```

A name declared both here and in `jig.yaml`, or both here and as a dimension, is an error.
Neither is resolved silently: the first would make a template's meaning depend on a file you are not reading, and the second would make every combination render identically and pass.

**A table is not a dimension.** A dimension multiplies runs: three versions means three namespaces, each passing or failing on its own.
A table describes what exists inside *one* run: four rolegroups in one cluster, asserted together.
The test is whether the rows could be run in separate namespaces without losing the claim.
For `resources` they could not: a role's config, a rolegroup's override and a `podOverride` have to coexist without leaking into each other, which is unobservable one at a time.

The other tell is selectability.
`--set` picks a dimension value.
Nothing picks a table row, because rows are not alternatives.

### `dimensions:`

Which of the config's dimensions this case expands over.
A case naming none runs once.

An entry is a bare name, or a name with `last` so the case can narrow a dimension the config declares once to its last declared value:

```yaml
dimensions:
  - zookeeper_version: last
```

Any value other than `last` is an error, not a silent "take everything".
A `--set` on the command line beats it.

A `--set` is checked against the config, on every subcommand that takes one.
A key naming neither a declared dimension nor a const is an error, and so is a value the dimension does not declare: either would otherwise select nothing, run the default, and report a pass for a test of something else.
A key naming a const [replaces it](#replacing-a-const-for-one-run).
That matters most for the paste-a-combination workflow below: renaming a dimension makes every stale paste in a CI job or a runbook fail loudly instead of quietly testing the wrong thing.
A dimension named by two `--set`s is refused too, even with the same value twice, because a `--set` pins one value.
`jig run --all` without that `--set` runs every value.

### `exclusive:`

```yaml
exclusive: true
```

Mark a case that changes what every other test on the cluster depends on: it installs, upgrades or stops operators, or removes the Stackable CRDs, as a demo's uninstall does.
The default is `false`.

- **Its combinations run one at a time.** A run that includes it is refused with `--parallel` above 1, before it connects to the cluster.
- **No other jig run shares the cluster with it.** It does not start while another `jig run` is active on the cluster, and no other run starts while it runs, its teardown included.

Both are enforced with a Lease per run in `kube-system`, which [An exclusive case](operations.md#an-exclusive-case) describes with the refusals and their exit codes.
Every run needs [permission for its Lease](operations.md#the-leases-permissions), and one with an exclusive case is refused without it.
Nothing stops a `kubectl` or `helm` command run by hand.

### `known_defect:`

```yaml
known_defect:
  ref: https://github.com/stackabletech/trino-operator/issues/<number>
  reason: with internal TLS the nodes still announce http:// URIs
  if: dimensions.use_internal_tls
  task: check-internal-tls
```

Mark a case that fails because of a defect in the product, so a run stays green while the defect is there and turns red once it is fixed.

| Key | | |
| --- | --- | --- |
| `ref` | required, not empty | the issue URL or another name the defect is tracked under, printed with every expected failure |
| `reason` | required, not empty | one line on what fails |
| `if` | optional | which combinations the defect covers, in the language of a [task's `if:`](#tasks), so it reads dimensions, consts and facts. Every combination when absent |
| `task` | optional | the task the defect fails, a task of the case. Without it, any failed task is the expected failure |

- **A covered combination in which a task fails is an expected failure, and counts as passed.** With `task:`, only that task may fail: every other task has to pass, or be skipped behind it. The run exits `0` for it, `--fail-fast` and `--pause-on-failure` do not stop at it, `--dump-dir` saves nothing for it unless `--dump-on always` is given, and `--cleanup on-success` deletes its namespace.
- **A covered combination in which every task passes fails**, with `every task passed, so the defect <ref> may be fixed: remove known_defect`.
- A combination the `if:` does not cover, one in which another task than `task:` failed, one that errored, one that failed for [a reason outside the test](operations.md#a-failure-that-is-not-the-tests) and one that was interrupted are judged as without the marker, and a teardown that fails under [`teardown: must_succeed`](#teardown) still fails a covered one.

Name the task whenever the case has an install or a control before the claim, so a failure there stays red rather than reading as the defect.
Without `task:`, any failed task makes an expected failure.
A misspelt name in `if:` fails the combination before its namespace is created, and `jig lint` reports it.
What each report records is in [A known defect](operations.md#a-known-defect).

### `namespaces:`

```yaml
namespaces: [tenant]
```

More namespaces for the case, for a claim that needs two of them: that a reference does not reach across namespaces, or that an identity confined to one namespace is refused in another.
Each is named `<run namespace>-<name>` and read in templates as `{{ namespaces.<name> }}`.
`{{ namespace }}` stays the run's own.

- **A name is 1 to 8 lowercase letters and digits, starting with a letter**, and none repeats.
  A longer name would push the namespace past the 63 characters Kubernetes allows, which [`jig lint`](#jig-lint) checks per case, since the case name takes its share.
- **They are created after the run's namespace, with the same labels**, the [`namespace:` labels](#namespace) included, so `jig cleanup --run` finds them, and torn down before it, each with the same [ordered teardown](operations.md#teardown-and-kept-namespaces).
- **They are kept and deleted together with the run's namespace.** Under `--cleanup on-success`, a failed combination counts as empty only when every one of them is.
- **An object goes where its `metadata.namespace` says**, on a `manifests:` document, an assertion, a `patch:` and a `delete:`.
  Any of the case's namespaces is accepted, and any other is an error.
  A cluster-scoped object keeps its ownerReference to the run's namespace.
- **A `program:` or an `http:` request runs in a pod of one of them as `pod: <name>/<pod>`**, such as `pod: tenant/client`, described [under `run:` and `check:`](#a-pod-in-another-of-the-cases-namespaces).
  `pod:` and [`as:`](#as-run-a-step-as-a-serviceaccount) take the short name, `tenant`, and a template takes the full one, `{{ namespaces.tenant }}`.
- **The live view shows the run's namespace only.** The plain output prints a line per namespace, and the failure footer, `--report-json` and `--otlp` name every one.

### `operators:`

```yaml
exclusive: true
operators:
  release: "{{ consts.from_release }}"
  install: [commons, secret, listener, zookeeper]
  release_file: "{{ test_dir }}/releases.yaml"
```

Install the SDP operators of a release before the case's first task, for a case whose subject is the operators themselves, such as [an upgrade](#writing-an-upgrade-test).
Teardown removes them again, so the cluster is left with no SDP operators and no Stackable CRDs.

- **`release`** is a release stackablectl knows, from its own list or from the release file.
  It is rendered.
- **`install`** names the operators as stackablectl does: `zookeeper`, `spark-k8s`.
- **`release_file`** is optional, rendered, and relative to the case directory.
  It is passed to every stackablectl call of the case as `--release-file`, which is how a release that is not published, such as `dev`, is named.
- **`timeout`** is optional and defaults to `10m`.

It becomes a task named `install-operators`, which every task without a `needs:` needs, so a task of that name is an error.
The task runs `stackablectl release install <release> -i <operator>... --no-cache`, then waits until each operator runs the version `stackablectl release describe` gives it: every running pod behind the Service its CRDs' conversion webhook names, `<operator>-operator`, has logged that `pkg_version`, which is the version a build from `main` logs as `0.0.0-dev`.
A pod whose log no longer names its version, because the kubelet rotated it, is judged by its image tag, as for [the suite's `operators:`](#operators-the-sdp-operators-the-suite-needs).
An operator of SDP 25.11 or older, which serves no webhook, is judged by the running pods of its Helm release instead, as for [the suite's `operators:`](#operators-the-sdp-operators-the-suite-needs).
A task that fails there names what each operator runs, such as `zookeeper-operator: 26.3.0, waiting for 26.7.0`.

- **The cluster has to start without Stackable CRDs.** The install fails, before it runs stackablectl, while any `*.stackable.tech` CRD exists, and names them.
  Every Stackable CRD on the cluster is then the case's, which is what lets teardown delete them all.
- **Teardown removes the operators after the namespace.** Once the namespace is gone, it runs `stackablectl operator uninstall`, deletes every webhook configuration calling a Service in `stackable-operators`, such as the restarter webhook commons-operator creates itself, deletes every `*.stackable.tech` CRD, and deletes `stackable-operators` and waits for it to go, so the next case's install does not meet it terminating.
  The pods go first because their volumes are unmounted by the secret and listener operators.
- **A failed combination keeps its operators with its namespace**, under the default `--cleanup on-success` and under `--cleanup never`, to be looked at together.
  A failed combination whose namespace holds nothing still counts as holding the operators.
  A namespace that does not go leaves the operators installed too.
- **The install is recorded before stackablectl runs**, on `stackable-operators` as the label `jig.stackable.tech/installed-by: <run id>` and the annotation `jig.stackable.tech/operators: <operator>,...`, which jig creates for stackablectl to install into.
  A jig killed before its teardown, by a second Ctrl+C, the forced exit or SIGKILL, leaves the record, and [`jig cleanup --run <id>`](operations.md#jig-cleanup-and-the-lease) removes the operators from it.
  The record goes with the namespace once teardown has removed the operators.
  A run refuses to start, with [exit code 2](operations.md#exit-codes), while `stackable-operators` carries the record, naming the run and its `jig cleanup --run <id>`, because the Lease of a killed run expires after 60 seconds and the next case's install would meet the operators and CRDs it left.
- **Kept operators keep the run's Lease**, so no jig run starts on the cluster until `jig cleanup --run <id>` has removed the namespace, the operators, the CRDs and the Lease.
  See [A failed case that installed operators](operations.md#a-failed-case-that-installed-operators).
- **The case has to be `exclusive: true`**, or it does not parse.
- **The suite's `jig.yaml` cannot list [`operators:`](#operators-the-sdp-operators-the-suite-needs)**, whose install leaves Stackable CRDs on the cluster.
- **stackablectl has to be an executable file on `PATH`.** A run that selects such a case is refused before it connects to the cluster, with [exit code 2](operations.md#exit-codes), rather than failing the install with 127.
- **The startup block cannot name these operators**, as [The operators a run used](operations.md#the-operators-a-run-used) does, since they are not installed when the run starts.
  The `install-operators` task's output names the version of each.

### `tasks:`

A DAG.
`needs:` decides what may run, and a task whose dependency failed is skipped.

**Tasks do not run in parallel.** One task runs at a time: whichever unblocked task comes first in the file, after which the unblocked set is worked out again, so a task that the one just finished unblocked takes its declared place immediately rather than waiting for a whole batch.

Two independent tasks are therefore ordered as they are written, not by their names.
Don't rely on that either: write the `needs:` if the order matters.
`--parallel` is about dimension combinations, not tasks.

| Key | | |
| --- | --- | --- |
| `id:` | required | unique within the case |
| `needs:` | list of task ids | default empty |
| `timeout:` | duration | default `--timeout`, `5m` |
| `if:` | Tera expression | the task runs when it is truthy |
| `vars:` | map | values read from the cluster before the steps run |
| `steps:` | list | required |

A duration is digits with a unit, concatenated: `30s`, `10m`, `1h30m`.
A bare number is an error.

The task timeout is the deadline for everything inside it: every assertion, every retry, every `remains:` window.
A step's own `timeout:` can only shorten it.

`if:` is the body of a Tera `{% if %}`, so it sees the whole template context.
Most often a fact: `if: facts.cluster.openshift`.
A task skipped by its condition does **not** skip its dependents.
A task that fails does.
A condition that cannot be evaluated, such as `dimensions.nosuch | length > 0`, fails its task, and teardown follows `--cleanup` as for any other failure.
A dimension, const or fact that does not exist fails its task, and `jig lint` reports it, so a misspelt name cannot skip a task: `if: dimensions.use_tsl` names the closest declared name, `use_tls`.

The output says which way the condition went, both ways: `Skipped: condition '...' is false`, or `running: condition '...' is true`.

### `vars:` (read a value from the live cluster)

A task declares what it needs to read.
Its steps get it as `{{ vars.<name> }}`.

```yaml
- id: check-znode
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

| Key | |
| --- | --- |
| `apiVersion:` | required, as on an assertion |
| `kind:` | required |
| `name:` | required |
| `field:` | required: a path into the resource |

Each of the four is a template, rendered with everything a step sees except `vars`, because a task's bindings are read before any of them is bound.
`name: "{{ namespace }}-zk"` reads a different object in each namespace, and `jig lint` reports a binding that does not render.

The field path is the syntax jig's diffs print: dotted, a quoted segment when it contains a dot, `[n]` for an array index.
So `data."zoo.cfg"` and `status.ingressAddresses[0].address`.
A path copied out of a failure pastes straight into a binding.

`[field=value]` reads the list element whose `field` holds `value`, as the [list selector](#selecting-a-list-element) in an assertion does: `status.conditions[type=Available].message`.
The value is compared as text, so `ports[containerPort=8080]` finds the number.
`[containerPort=8080,protocol=TCP]` needs both pairs to hold, as in an assertion.
A selector matching no element or several leaves the field unreadable, and the error names the values the list holds or shows each element that matched.
A key that itself contains `[` is read by quoting it.

Each binding polls until the field is readable, bounded by the task deadline.
A missing field names the keys that are there.
Every bound value is printed.

Bindings are per task and don't carry to the next one.
Declare them again.
Re-reading is usually what you want anyway, since the pod in between may have been recreated.
A value a later task has to compare with what was there before is a [`bind:`](#bind-a-value-a-command-printed), which carries.

### `bind:` (a value a command printed)

A `run:` or `check:` step hands what its command printed to the steps after it and to the tasks that need its task.

```yaml
- id: queue-flow-files
  steps:
    - run:
        program: flow.py
        pod: python
        args: ["run"]
      bind:
        queued_before: stdout
- id: check-flow-files
  needs: [upgrade-nifi]        # which needs queue-flow-files
  steps:
    - check:
        program: flow.py
        pod: python
        args: ["check", "{{ vars.queued_before }}"]
```

`stdout` is the only source: the command's whole standard output, less one trailing newline.
A command that exits 0 and prints nothing fails its step, because an empty value is never what a later step meant to compare with.
A `check:` binds the output of the attempt that passed.
To wait for a value rather than fail on an empty one, make the command fail until it prints something, as a trailing `| grep .` does.

A bound name is read as `{{ vars.<name> }}`, the same spelling as a [`vars:`](#vars-read-a-value-from-the-live-cluster) binding:

- in the later steps of the same task
- in every task that `needs:` the binding task, directly or through another task, including in its `if:` and `vars:`

A value is passed on as text, so a multi-line one templated into a shell string breaks at the first quote it contains.
Hand such a value to a `program:` as one of its `args:`, which jig quotes.

Each of these is an error when the scenario is parsed, or under `jig lint` for a read in a manifest or values file:

- a name bound twice in a case, or bound by `bind:` and declared under `vars:`
- a read in a task that does not need the binding task, or in the binding step or one before it
- `bind:` on a step other than `run:` and `check:`, or with `remains:` or `rejected:`, or on an `http:` request, which has no stdout

A task skipped by its `if:` binds nothing.
A task that reads the value then fails, naming the skipped task.
One that does not read it runs as usual.

The binding step prints `bound queued_before = 1342`, a multi-line value as its first line and `…`.
A task reading a value another task bound prints `read queued_before = 1342 from task queue-flow-files` before its first step, and the failure report keeps that line under the task if it fails.

#### Secrets

```yaml
bind:
  token: {from: stdout, secret: true}
```

No template renders a secret, and `{{ vars.token }}` is an error.
A secret is for `bearer:` and `password:` of an [`http:`](#http-a-request-from-a-pod) request, which read it as `{var: token}`.

From the moment it is bound, jig replaces the value with `<secret token>` in everything it prints or keeps: the plain and live output, the failure report, `--report-json`, `--report-junit`, `--report-markdown`, `--otlp`, and the files under `--dump-dir`.
That covers a command that prints the value later, with or without the whitespace around it, and the binding command's own output.
A binding step that fails shows `<withheld: secret token>` as its stdout, since it bound nothing to replace.
Each line of 8 characters or more that the binding command printed on stdout, in any attempt and whether or not it passed, is replaced as well, so a script traced with `set -x` that repeats the value on stderr does not print it there.
A secret has to be one line, so that a later output holding only part of it cannot be printed, and a command printing more fails its step.
It has to be at least 8 characters, because a shorter value such as `true` occurs in ordinary output, where `<secret token>` in its place gives it away.
Only the value as printed is replaced, not an encoded form of it such as base64.
What the binding command never printed on its stdout is not covered, such as a value a traced script printed only on stderr before it failed, and neither is anything printed before the binding step ran.
`bind:` with a secret takes no other name, since every name of one step binds the same stdout.
The binding step prints `bound token (secret)`.

## Steps

A step has exactly one of `manifests:`, `run:`, `check:`, `helm:`, `patch:`, `delete:`, `operators:` or `operator:`, plus optional `timeout:` and `remains:` on any but an `operators:` or `operator:`, `recreated:` on a `delete:`, [`subresource:`](#subresource-status-write-the-status) on a `patch:`, `rejected:` on any but a `helm:`, `delete:`, `operators:`, `operator:` or [`log:`](#log-lines-in-a-containers-log), [`bind:`](#bind-a-value-a-command-printed) on a `run:` or `check:`, [`as:`](#as-run-a-step-as-a-serviceaccount) on a `manifests:`, `patch:`, `delete:`, and a `run:` or `check:` with a shell command, and `control:` on an [`http:` request](#control-the-same-request-has-to-get-through-first) or [beside a command's `rejected:`](#control-on-a-command-the-same-command-has-to-succeed-first).
Steps run in order.

```yaml
steps:
  - manifests: app.yaml
  - manifests: paused.yaml
    remains: 30s
  - run: kubectl -n {{ namespace }} delete pod test-zk-server-default-0
  - check: kubectl -n {{ namespace }} exec test-zk-server-default-0 -- bin/zkCli.sh ls /
```

### `manifests:`

Apply every document in the file that is not an assertion, poll every document that is.
Apply and assert documents take effect in the order they appear in the file, so a file can say "apply this, wait for it, then apply the next thing".

A namespaced object is applied into the run's namespace, so `metadata.namespace` can be left out.
Written, it has to be one of the case's namespaces, `{{ namespace }}` or one of [`namespaces:`](#namespaces), and the object is applied there.

A file that renders to no document fails the step, since a step that applies and asserts nothing is almost always a file emptied by mistake.
To skip a file for some combinations, put the step in a task with an [`if:`](#tasks), not the whole file inside a `{% if %}`: the file then renders to nothing and fails the step, and `jig lint`, which renders only the default dimensions, does not see it coming.

A document whose kind the cluster does not serve yet is held until it is served.
That is what lets a case apply a `CustomResourceDefinition` and then an object of its kind: the API server serves the kind only once the CRD is `Established`, a moment after the apply returns.
The wait runs to the step's deadline for a kind the run expects to appear: one a CRD applied earlier in the same combination serves, or one listed under [`unserved_kinds.allow`](operations.md#unserved_kinds), such as a kind an operator registers once a previous task has deployed it.
Any other kind gets 30 seconds, then fails the step naming the kind, so an `apiVersion` with a typo does not hold the step to its deadline.
A held document says so, with the kind and how long it may wait, and says again once the kind is served.

### `run:` and `check:`

`run:` executes once.
Exit 0 passes.
`check:` retries until it exits 0 or the deadline passes, or until a Job in the namespace fails, as [described for assertions](#when-an-assertion-stops-before-its-deadline).

A failed command's error is its exit code and the last line it wrote to stderr, such as `exited with code 1: AssertionError: No events were sent`, which is the line [the end of a run](#the-end-of-a-run) shows for it.
`command terminated with exit code N`, which `kubectl exec` appends, is skipped, and so are the frames of a Java stack trace (`at ...(File.java:12)`, `... 3 more`), so a Java client is named by its exception.
The command's whole stdout and stderr are under the task's error in [the failure report](#when-a-task-fails), and in the task's `output` in `--report-json`.
In the log and in an error, a multi-line command such as a `run: |` block is quoted by its first line and `…`.

A command still running at the deadline is ended, with every process it started.
jig sends its process group SIGTERM and SIGKILL five seconds later if anything in it is still running, so a script's `trap … EXIT` gets to clean up.
The step fails as timed out either way.
The failure says how long it had run and shows what it had written by then.
A `check:` with an earlier attempt that finished shows that attempt's output instead, because it is complete, and its exit code.

Both run with the case directory as the working directory, under `bash -euo pipefail`.
So a script next to the scenario file is `./check.sh`, and one shared with a sibling case is `{{ test_dir }}/check.sh`.

Both take a shell command as a string, or a mapping to run a program inside a pod, an [`http:`](#http-a-request-from-a-pod) request, or a [`log:`](#log-lines-in-a-containers-log) read:

```yaml
- check:
    program: test_zookeeper.py     # relative to the case directory, like manifests:
    pod: zk-test-helper-0
    container: zookeeper           # only when the pod has more than one
    args: ["-n", "{{ namespace }}"]
```

| Key | |
| --- | --- |
| `program:` | required, rendered, then resolved against the case directory, so `"{{ test_dir }}/check.py"` reaches a [shared file](#sharing-a-file-between-cases) |
| `pod:` | required. `<name>/<pod>` for a pod in one of the case's [`namespaces:`](#namespaces), as [below](#a-pod-in-another-of-the-cases-namespaces) |
| `container:` | only when the pod has more than one |
| `args:` | list, default empty |

jig copies the file in, marks it executable and runs it.
The kernel picks between a shebang and an ELF header, so a compiled binary works as well as a shell script.
Nothing reads the file's contents.
The only check is that it exists, which `jig render` makes too.

jig owns the path inside the pod.
`args` is a list, so shell quoting never comes up.
The copy happens on every run.
A failed copy and a failed program report differently.
Under `check:` the copy is repeated before every attempt, so a pod that is replaced while the check retries, or does not exist yet, counts as not passing yet rather than failing the step.
A `remains:` hold copies before every attempt too, but a copy that fails there breaks the hold like a failed run of the program.
The copy is a `kubectl cp`, so the image needs `tar` and `chmod`.

When the deadline or Ctrl+C ends a program, it ends inside the container too, together with whatever it started there.
Ending `kubectl exec` alone would not do that, because Kubernetes does not signal the process it started, so jig runs the program under the pod's `sh`, which sends SIGTERM to the program's process group once the exec stream closes, and SIGKILL five seconds later if the program is still running.
Those five seconds run inside the pod after the local `kubectl exec` has exited, so jig does not wait for them.
The SIGKILL uses `sleep` from the image.
Without it, SIGKILL follows SIGTERM at once.
A program that moves itself into a new process group or session is out of reach.
In a container without `sh`, which jig recognises from the container runtime's "executable file not found" error, the program runs directly and keeps running after the deadline, until it exits or the pod is deleted.
The same is true of a `kubectl exec` written into a shell `run:` or `check:`, which jig cannot reach into: put it in a `program:`, or bound it with `timeout` inside the container.

Data files alongside the program are not supported.
A program needing one has to `kubectl cp` it itself.

#### A pod in another of the case's namespaces

```yaml
namespaces: [tenant]
tasks:
  - id: from-the-tenant
    steps:
      - check: {program: zkcli.sh, pod: tenant/client, args: ["zk-server.{{ namespace }}.svc.cluster.local:2282", get, /data]}
```

`pod: <name>/<pod>` names a pod in the namespace [`namespaces:`](#namespaces) declares as `<name>`, on a `program:` and on an [`http:`](#http-a-request-from-a-pod) request, which is how a client in a namespace of its own, such as an attacker's, reaches a server in the run's.
It is the form [`as:`](#as-run-a-step-as-a-serviceaccount) takes, `tenant/intruder`, so a step's pod and the ServiceAccount that created it read alike.
The part before the first `/` is a namespace only when `namespaces:` declares it, and is not rendered.
The pod's name after it is rendered.
On an `http:` request, a kind `kubectl exec` finds a pod of before the `/` is a workload in the run's namespace, as `daemonset/<name>` is, and `tenant/daemonset/<name>` is one in `tenant`: `pod`, `deployment`, `statefulset`, `daemonset`, `replicaset`, `replicationcontroller`, `job` and `service`, in their plural and short forms, with or without the API group.
A namespace the case does not declare is an error when the case is parsed, and so in [`jig lint`](#jig-lint), so a step reaches the case's own namespaces and nothing else on the cluster.

jig copies the program in, runs it and sends the request there with its own identity, as in the run's namespace.
The pod runs as its own `serviceAccountName`, which is the identity under test.
A pod a ServiceAccount created with [`as:`](#as-run-a-step-as-a-serviceaccount) is still exec'd into by jig.
A `log:` step reads the run's namespace only.

A resource's condition is an assertion, not a `kubectl wait`: `status.conditions[type=Available]` [selects it](#selecting-a-list-element).
A `kubectl wait` kept for something no assertion can say takes `--timeout=0`.
`check:` already owns the retrying and the deadline, and two deadlines can disagree.

### `http:` (a request from a pod)

A third form of `run:` and `check:`: one HTTP request, sent from inside a pod, so it reaches what the pod reaches and uses the certificates mounted there.

```yaml
- check:
    http: https://test-opensearch.{{ namespace }}.svc.cluster.local:9200/_plugins/_security/authinfo
    pod: checks-0
    ca: /stackable/tls/ca.crt
    basic: {user: integrationtest, password: {secret: opensearch-credentials, key: password}}
    response:
      status: 200
      body: {$jig/json: {user_name: integrationtest}}
```

`run:` sends the request once and passes when the answer matches `response:`.
`check:` sends it until the answer matches or the deadline passes, printing `not yet:` with what came back, such as `GET https://…/authinfo: status is 503, expected 200` or `GET https://…/authinfo: connection refused`, and stops early when a Job fails, as a command's `check:` does.
`remains:` on a `check:` keeps sending it for the window, each answer having to match.

| Key | |
| --- | --- |
| `http:` | the URL, `http://` or `https://`, rendered. One with credentials in it, `user:password@`, is an error, since the URL is printed |
| `pod:` | required. Also takes a workload, `daemonset/<name>`, `deployment/<name>` or any other form `kubectl exec` resolves, since nothing is copied into it, and `<name>/` before either for one in [another of the case's namespaces](#a-pod-in-another-of-the-cases-namespaces) |
| `container:` | only when the pod has more than one |
| `method:` | default `GET` |
| `headers:` | a mapping. Names are sent lower case |
| `json:`, `form:`, `body:` | at most one: a value sent as JSON with `content-type: application/json` unless `headers:` sets one, a mapping sent form-encoded, or a string sent as it is |
| `basic:` | `{user, password}` |
| `bearer:` | a token, sent as `authorization: Bearer <token>` |
| `ca:` | a CA file in the pod to verify an `https` server against |
| `cert:`, `key:` | a client certificate and its key, files in the pod, both or neither |
| `insecure: true` | an `https` request that verifies nothing. Not together with `ca:` |
| `response:` | what the answer has to be, required unless the step has `rejected:` |

An `https` URL needs `ca:` or `insecure: true`.
`ca:`, `cert:`, `key:` and `insecure:` are ignored for an `http` URL, so one step serves a dimension that switches TLS on and off.
Every string is rendered, so the URL, the headers, the body and every value in `response:` can read `{{ namespace }}`, `{{ dimensions.* }}` and `{{ vars.* }}`.
The request gets 10 seconds to be answered, connecting included, within the step's deadline.
Redirects are not followed, so a 302 is matched as `status: 302` with its `location` header.

#### `response:`

```yaml
response:
  status: 403
  headers:
    www-authenticate: {$jig/regex: 'Negotiate.*'}
  body: {$jig/contains: "no permissions for [indices:data/read/search]"}
```

The answer is a document of three keys, `status`, `headers` and `body`, matched as an [assertion](#assertions) matches: only what is declared, with every [matcher](#matchers-and-directives).
`status` is required.
Header names are lower case, and a header sent more than once is its values joined by a comma and a space.
`body` is the body as a string, so `$jig/json`, `$jig/yaml`, `$jig/xml`, `$jig/lines`, `$jig/contains` and `$jig/regex` apply to it as they apply to a ConfigMap value, and a plain string has to be the whole body.

An answer is a `response:`, however much it refuses: a 401 is `status: 401`.
A failed match prints the answer as an assertion diff, with the start of the body when the body is not what differs:

```text
Response to GET https://test-opensearch…:9200/test-index/_search (in checks-0)  (- actual, + expected)

  -   status: 200
  +   status: 403
  body: {"took":3,"timed_out":false,"hits":{"total":{"value":1}…
```

#### `rejected:` on an `http:` request

`rejected:` is for a request that gets no answer at all, and takes jig's name for how:

| `rejected:` | what happened |
| --- | --- |
| `connection refused` | nothing listens on the port: the host refused the connection, on every address it has |
| `host not found` | the name does not resolve |
| `timed out` | no answer within the request's 10 seconds |
| `certificate not trusted` | the server's certificate does not verify against `ca:` |
| `certificate name mismatch` | it verifies, but not for the host in the URL |
| `TLS alert <name>` | the server ended the handshake with this alert, by its RFC name, such as `certificate_required`, `bad_certificate`, `unknown_ca` or `handshake_failure` |
| `not TLS` | an `https` request to a port that speaks plain HTTP |
| `TLS only` | an `http` request to a port that speaks TLS |

A string has to be one of these names whole, so `TLS alert` alone is an error, and so are a name jig does not have and an alert RFC 8446 does not define.
`{$jig/regex: 'TLS alert (certificate_required|handshake_failure)'}` matches one of several: TLS 1.3 reports a missing client certificate as `certificate_required`, and TLS 1.2 as `handshake_failure`.
`rejected:` together with `response:` is an error.

An answer fails the step at once, `run:` or `check:`, since the request got through.
A `check:` retries a failure with another name, and fails at the deadline saying which it got: `GET https://… (in checks-0) got no answer, but not with "certificate not trusted": timed out (curl: (28) …)`.
A failure jig has no name for is reported with curl's own line, and fails every `rejected:`.
A host that cannot be reached, such as an address nothing answers for, is one of those, and so is an answer that started and then stalled or broke off, which is no `timed out`.
curl 8 does not say why it could not connect, so jig sends a request it could not connect for once more with `--verbose`, without credentials or a body, and names it by the reason that run gives.

#### `control:` (the same request has to get through first)

```yaml
- run:
    http: https://derby-druid-broker-default-headless.{{ namespace }}.svc.cluster.local:8282/status/health
    pod: checks-0
    ca: /stackable/tls/ca.crt
  rejected: TLS alert certificate_required
  control:
    cert: /stackable/tls/tls.crt
    key: /stackable/tls/tls.key
    response: {status: 200, body: "true"}
```

`control:` changes some of the request's keys and says what answer that request has to get.
jig sends the control first, on every attempt, and only then the request, so a refusal and its control reach the same server, and differ in what the step says they differ in.
A control that does not get its answer is retried by a `check:`, and fails the step naming the control.

It changes `method`, `headers`, `json`, `form`, `body`, `basic`, `bearer`, `ca`, `cert`, `key` and `insecure`, and needs its own `response:`.
The URL, the pod and the container stay the request's.
Keys that go together are replaced together: a control setting `basic:` drops the request's `bearer:`, and one setting `cert:` and `key:` replaces both.
`json:`, `form:` and `body:` are one key, and so are `ca:` and `insecure:`.
`null` removes a key, so `cert: null` sends the control without the request's certificate.

`control:` goes beside any `http:` request, not only a refusal, such as a wrong password's 401 beside the right password's 200.
Beside a shell command or a `program:` it takes [other keys](#control-on-a-command-the-same-command-has-to-succeed-first).
`jig lint` warns about an `http:` request with `rejected:` and no `control:`, because `rejected: connection refused` passes against any closed port, and any other name against any server that fails the same way.

#### Credentials

`password:` under `basic:` and `bearer:` take a string, or:

- `{secret: <name>, key: <key>}`, a key of a Secret in the run's namespace, read by jig on every attempt, so a Secret created or rotated while a `check:` waits is read as it is then.
  A missing Secret or key fails the attempt
- `{var: <name>}`, a value a [`bind:`](#bind-a-value-a-command-printed) bound, typically a secret one, under the rules a `{{ vars.<name> }}` read follows, except that a secret is allowed

Credentials, the headers and the body go to curl on stdin, as its config, so they are not on the command line jig prints, in the failure report or in the pod's process list.
A value read from a Secret is replaced with `<secret <name>/<key>>` in everything jig prints or keeps from then on, as a [secret binding](#secrets) is, when it is at least 8 characters long.
A shorter one is not, since replacing it would give it away.
jig does not warn about a shorter one, at run time or in `jig lint`, which cannot read the Secret: a value that short is a password a test chose, such as `admin`, and curl reads it on stdin, so it is printed only where a server echoes it back.
A literal `password:` in the scenario is not replaced: it is in the scenario already.

#### How it is sent

jig runs `curl -q --config -` in the pod with `kubectl exec -i`, and reads the status, the headers and the body back from curl's output.
`-q` keeps an image's `.curlrc` out.
The image needs `curl`: `oci.stackable.tech/sdp/testing-tools` has it, and so do the Airflow webserver and the OPA user-info-fetcher images.
The headers are read from `--dump-header`, so an older curl in a product image works too: the fixtures pin 7.76.1 from the HBase image beside 8.12.1.
A pod curl cannot run in, such as one that does not exist yet, fails the attempt with what `kubectl exec` said.
The names above are read from curl's exit code and its error line, which `crates/jig-core/tests/fixtures/curl` pins against what curl 8.12.1 with OpenSSL 3.5 in `testing-tools` printed.
`TLS only` takes a second request: an `http` request that got something other than HTTP back, an empty reply or a reset connection, is followed by a `GET /` to the same port as `https`, without verification, credentials, headers or body, and a port that completes a handshake or sends an alert is TLS only.
So a request with a body still reaches the server once.
`jig render` prints each request and its control with the `response:` they have to get.

### `log:` (lines in a container's log)

A fourth form of `run:` and `check:`: lines a container's log has to have, or must not have, read through the Kubernetes API.

```yaml
- check:
    log: {labels: {app.kubernetes.io/instance: derby-druid}}
    container: druid
    contains:
      - Password incorrect for LDAP user integrationtest
      - "User not found: nosuchuser"
    lacks: [{$jig/regex: '.*FlowSynchronizationException.*'}]
```

| Key | |
| --- | --- |
| `log:` | a pod's name, a workload as `job/<name>`, `deployment/<name>`, `statefulset/<name>`, `daemonset/<name>` or `replicaset/<name>` (and kubectl's short names, such as `deploy/` and `sts/`), or `{labels: {<key>: <value>}}`. Rendered |
| `container:` | only when the pod has more than one. May name an init container. Rendered |
| `contains:` | lines that have to be in the log |
| `lacks:` | lines that must not be in the log |

At least one of `contains:` and `lacks:` is required, and neither may be an empty list.
An entry is matched as [`rejected:`](#rejected-the-request-has-to-be-refused-for-this-reason) matches its text: a string is a fixed substring of a line, and `{$jig/regex: '<pattern>'}` has to match one whole line, so a pattern for a line that only contains something is `.*<something>.*`.
An entry is not rendered.
An empty string, an entry with a newline in it and a pattern that does not compile are parse errors, and so are `rejected:` and `bind:` on the step.

`run:` reads once.
`check:` reads until every `contains:` line is there or the deadline passes, printing `not yet: log of <pod>/<container> has no line containing "…"`.
A `lacks:` line fails the step at once, `run:` or `check:`, since a written line does not go away.
`remains:` on a `check:` keeps reading for the window, and fails on a `lacks:` line written during it.

**Which pods.** A pod name reads that pod.
A workload reads every pod its `spec.selector.matchLabels` selects, and `labels:` every pod carrying all the labels.
A workload selecting with `matchExpressions` is an error: name the labels instead.
Each pod has to have every `contains:` line, and no pod may have a `lacks:` line.
A name or selector that matches no pod yet is not yet under `check:`, and fails at the deadline naming it: `pods with labels spark-role=driver selects no pod`.
Under `run:` it fails at once.
A terminating pod is read as long as the API server still returns it.

**Which instance.** The current container's whole log, as `kubectl logs` reads it.
A container that restarted between two reads is read afresh, which is right for `contains:`.
With `lacks:` the step fails instead, naming the restart, because what the earlier instance wrote is out of reach, and a crash that wrote the forbidden line would otherwise pass.
That holds for a container whose `restartCount` is above 0 at the step's first read too, and for a pod replaced by one of the same name during the step.
So does a pod the step read that has left the selection at a later read, such as a Deployment's pod replaced under a new name, since what it wrote between the two reads was never read.
A test that restarts a container on purpose and claims what the next one wrote reads a pod created after the restart, as Airflow's `cluster-operation` does by stopping and restarting the cluster before its `lacks:` read.
There is no `since:` or `previous:`, and a pod that is gone cannot be read.

**A negative claim needs a moment.** An empty log is not yet for `lacks:` under `check:`, and fails it under `run:`, since a container that wrote nothing proves nothing by not writing the line.
A log of a few lines passes, though the container may not have got to the point yet.
Pair it with a `contains:` line that proves the container got past the point, or put the step after one that proves it.
`jig lint` does not warn about `lacks:` alone, because the proof is often the step before.

**Size.** jig reads at most 16 MiB of each container's log per read.
A log that goes on past that fails a `lacks:` claim, since the rest cannot be checked, and a `contains:` line not in the first 16 MiB, instead of polling on.
The kubelet rotates a log at its `containerLogMaxSize`, 10 MiB by default, and the API returns only the current file, so a `lacks:` claim cannot see what was rotated away.

The log is decoded as UTF-8, a byte that is not valid becoming `�`, and colour codes and other escape sequences are stripped from each line before matching.
An escape sequence a container leaves open ends with its line, so it hides no line after it, and a `lacks:` entry is looked for in the line as written too.
A [secret binding](#secrets) is replaced in everything a failure shows.

A failure names the pod and the container.
A missing line shows how many lines were read and the last five:

```text
log of airflow-wrong-cert-dagprocessor-default-0/git-sync-0-init has no line containing "SSL certificate problem" (212 lines read). It ends with:
  208 | …
  212 | …
```

A forbidden line shows the line before it and its number, for the first three in each log, then how many more there are:

```text
log of test-nifi-node-default-1/nifi has a line matching '.*FlowSynchronizationException.*', line 4182:
  4181 | …
  4182 | …
```

The log is read with the API's log endpoint, so the pipe a `kubectl logs | grep --quiet` builds, which fails at random under `pipefail` when grep exits at its first match, does not come up.
`jig render` prints the pods and container each step reads, with its entries.

### `helm:`

Install a chart into the test namespace.

```yaml
- helm:
    release: vector-aggregator
    chart: vector
    repo: https://helm.vector.dev
    version: "0.52.0"
    values: vector-aggregator-values.yaml
```

| Key | |
| --- | --- |
| `release:` | required |
| `chart:` | required |
| `repo:` | chart repository URL. Omit for a chart already on disk |
| `version:` | **required when `repo:` is set** |
| `values:` | a values file, relative to the case directory |

Always `helm upgrade --install`, so re-running a case is safe and there is no separate upgrade mode to choose.

**The values file is a template**, rendered exactly like a manifest, so it can read `{{ namespace }}`, `{{ dimensions.* }}` and the rest of the context.
It is piped to helm on stdin, so nothing is written to disk.
`jig render` prints the rendered values, which is the only way to see what helm will actually be given.

**`version:` is required with `repo:`** because an unpinned chart makes the test irreproducible: the fixture moves under you and a green run goes red with no commit to blame.

**It never waits.** Assert what the chart produced in a following step, so the deadline and the error message are the same ones every other readiness claim uses.

At teardown the release is uninstalled at its reverse position among everything else the run created, so a chart standing up a dependency is removed after whatever depended on it.

### `patch:`

Change fields on an object that already exists.
The document is both the target and the change: `apiVersion`, `kind` and `metadata.name` say what to patch, everything else is what to set.

```yaml
steps:
  - patch:
      apiVersion: trino.stackable.tech/v1alpha1
      kind: TrinoCluster
      metadata:
        name: trino
      spec:
        clusterOperation:
          stopped: true
          reconciliationPaused: false
```

It is sent as a JSON merge patch, so a `null` deletes a field and an array is replaced whole rather than merged.
Nothing else in the object is touched, which is the difference from `manifests:`: that applies a whole object and owns every field it sends.

The object has to exist.
A patch that names something absent fails rather than creating it, so a typo in the name is a failure and not a second object.

The object is looked for in the run's namespace, or in the one `metadata.namespace` names, which has to be one of the case's.

Missing `apiVersion`, `kind` or `metadata.name` is a parse error, caught before the run starts rather than after its fixtures are up.

#### `subresource: status` (write the status)

```yaml
- patch:
    apiVersion: zookeeper.stackable.tech/v1alpha1
    kind: ZookeeperZnode
    metadata: {name: evil, namespace: "{{ namespaces.attacker }}"}
    status: {znodePath: /znode-elsewhere}
  subresource: status
  as: attacker/mallory
```

On a kind with a status subresource, which built-in kinds with a status and most custom resources have, the API server drops `status` from an ordinary patch and the step passes having written nothing of it.
`subresource: status` sends the same merge patch to the status subresource instead, as `kubectl patch --subresource=status` does, to stand in for a controller that writes the status, or for an identity that should not be able to.

- **`status` and the object's identity only.** The status subresource drops every other field without an error too, so `spec`, or `metadata` beyond `name` and `namespace`, beside it is a parse error, and so is a body without `status`.
- **A kind without a status subresource** answers `404`, which fails the step as a missing object does.
  Patch its `status` without `subresource:`.
- **RBAC grants it separately**, as `<resource>/status`, so `as:` with `rejected: forbidden` claims that an identity cannot write the status, in the authorizer's `cannot patch resource "zookeeperznodes/status"`.
- The step is named `patch ZookeeperZnode/evil/status` in every output.

`jig lint` warns about a `patch:` declaring `status` without `subresource: status`.
`status` is the only subresource it takes.

### `delete:`

Delete objects in the run's namespace, and optionally require each to come back.
The document says which objects: `apiVersion` and `kind`, and under `metadata` a `name`, `labels`, or both.

```yaml
steps:
  - delete:
      apiVersion: policy/v1
      kind: PodDisruptionBudget
      metadata:
        labels:
          app.kubernetes.io/instance: test-zk
        ownerReferences:
          - kind: ZookeeperCluster
            name: test-zk
            controller: true
    recreated: 30s
```

`metadata.labels` is a label selector, so the step deletes every object of the kind carrying those labels.
`metadata.ownerReferences` narrows that to objects with the owners declared: each entry is found among an object's owners by its `kind` and `name`, which it must have, and its other fields must match.
That is how a sweep leaves out what another controller derives from the operator's objects, such as the Service listener-operator creates for a Listener, which carries the Listener's labels but has the Listener as its owner.
Labels, owners and name are all matched the way an [assertion](#assertions) matches.

A step that matches nothing fails, naming every labelled object it passed over and why.
A typo in an owner or a label would otherwise delete nothing and pass.
That is a floor per kind only: an object that loses its labels or its owner drops out of the selection unnoticed while another of its kind still matches.
A sweep that has to reach every object asserts them by name first, as each `cluster-operation` case's `owned-assert.yaml` does.
`metadata.name` without labels deletes that one object, and fails if it is absent or does not match the owners declared.
Without either, the step is an error, so a missing key cannot delete every object of a kind.
Other keys and a cluster-scoped kind are errors too.
A `metadata.namespace` selects in that namespace, which has to be one of the case's, and is matched as a field like the rest.

**It never waits**, not even for the objects to go, since a finalizer can hold one for as long as it likes.
Assert `absent` in a following step when the claim is that they went.
The propagation is the API server's default, so a deleted StatefulSet's pods are removed by garbage collection after it.

An object jig applied stays in the record teardown works from.
Teardown deleting it again is not an error when it is gone, and removes it when something has put it back.

#### `recreated:` (the deleted object has to come back)

```yaml
- delete: {apiVersion: v1, kind: ConfigMap, metadata: {name: test-zk}}
  recreated: 30s
```

Each object the step deleted has to exist again within the window: under the same name, with a `metadata.uid` other than the one it was deleted with, and still matching the target, owners included.
So an object an operator recreates without its controller reference fails, because garbage collection would no longer remove it with its owner.
The UIDs come from the step itself, read before it deletes, so nothing else in the case has to record them.

This is how a test shows that an operator watches a kind: the deletion has to set off a reconcile that recreates the object.
A reconcile already running or due, set off by something else, recreates it whether or not the operator watches the kind, so it is the case's job to start each deletion from a quiet operator.
[`tests/zookeeper/cluster-operation`](../tests/zookeeper/cluster-operation/cluster-operation.yaml) waits for the StatefulSets to roll out and five seconds more before every kind.

The window is the claim and is kept short: an object coming back after a minute was more likely recreated by a reconcile that was due anyway.
Checks run every second, or at `--poll-interval` when that is shorter.
A task deadline that ends inside the window fails the step and says so, since the claim was never tested in full.
A failure names each object that did not come back and what is there instead: nothing, the object that was deleted, with its deletion pending or not, or a new one with a diff against the target.
`recreated:` is an error on any other step, and `remains:` is an error on a `delete:`.

### `operators:`

```yaml
- id: upgrade
  needs: [pause]
  timeout: 10m
  steps:
    - operators:
        release: "{{ consts.to_release }}"
```

Move the operators the case's [`operators:`](#operators) installed to another release, with `stackablectl release upgrade <release> --no-cache`, passing the case's `release_file`.
`release` is rendered, and is the only key.
A case without a case-level `operators:` does not parse with this step, since there would be nothing to move.

The step then waits, within its deadline, until each operator runs the version the release names, as the install does, and fails naming what each one runs, such as `zookeeper-operator: 26.7.0, waiting for 0.0.0-dev`.
An operator whose old pod is still running beside the new one is not there yet.

`{{ operators.version }}` is the version the operators run: the install sets it, and each `operators:` step sets it again, for the steps after it in its task and for every task that starts after it.
Tasks run one at a time, so a task that does not need the step's task reads whichever value was set when it started.
One that reads the version should need the step's task.
A release that names more than one operator version among the installed ones leaves it unset, and a template reading it fails.

**After the step, a Warning Event about a Stackable object fails the task.** The task of the step, and every task that needs it directly or through another task, fails once its steps have passed if the run's namespace or one of the case's [`namespaces:`](#namespaces) holds a Warning Event whose object is of a `*.stackable.tech` kind and that is newer than the moment the step found every operator at the release, naming each one:

```text
the operators reported a Warning Event about a Stackable object after task 'upgrade' changed them:
  ZookeeperCluster/simple-zk ReconcileError: ...
```

An operator built on operator-rs reports a reconcile it failed as such an Event, while the object's status can still say what the old operator wrote, so an `Available` condition alone passes on an operator that cannot reconcile.
Events about pods are left out, since a pod rolling to the new image has failing probes on the way.
Events during the swap are left out too: the old operator reconciles until its pod is gone, and a new one can start before the operators it calls, so both report errors that go away by themselves.
A reconcile that keeps failing reports again on its next attempt.
It is checked when each task ends rather than while its assertions poll, so an Event after the last such task goes unseen, and a reconcile error operator-rs does not report as an Event is not seen at all.

### `operator:` (stop an operator for part of a task)

```yaml
exclusive: true
tasks:
  - id: change-without-restarter
    needs: [install]
    timeout: 5m
    steps:
      - operator: {stop: commons-operator}
      - patch: {apiVersion: v1, kind: ConfigMap, metadata: {name: config}, data: {foo: baz}}
      - manifests: not-restarted-assert.yaml
        remains: 20s
      - operator: {start: commons-operator}
      - manifests: restarted-assert.yaml
```

Stop an SDP operator that is already on the cluster, to show what happens, or does not, while it is not reconciling, and start it again.
`stop:` scales the operator's Deployment to 0 and waits until none of its pods is left, terminating ones included.
`start:` restores the replica count it had and waits until the Deployment has seen the change and that many replicas are available.
Both wait within the step's deadline.

**Whatever the task does, an operator it stopped is started again when the task ends**: passed, failed, past its deadline, or cancelled by Ctrl+C or SIGTERM.
That happens before the next task and before teardown, under every `--cleanup` mode, also when the namespace is kept for debugging, so the namespace a failed task leaves has seen the operator run again after the failure.
The failure report and the output name it: `restored commons-operator (1 replica) after the task failed`.
After an interrupt, jig only sends the patch and does not wait for the rollout.
A second Ctrl+C sends it too before it exits.
A run refuses to start while another run has an operator stopped, or left one stopped when it was killed.
A start at the task's end that fails stops the run with [exit code 3](operations.md#a-failure-that-is-not-the-tests), because every combination still to run would run without the operator.

- **The name is the Service the operator's conversion webhook names**, as the startup block prints it under `operator`, such as `commons-operator` or `zookeeper-operator`.
  jig looks through the conversion webhooks of every `*.stackable.tech` CRD on the cluster, not only of the kinds the case applies, then follows the Service's pods to their ReplicaSet and its Deployment.
  An operator that serves no webhook, as those of SDP 25.11 and older do, is the one Deployment in `stackable-operators` labelled `app.kubernetes.io/instance=<name>`, the Helm release stackablectl installed it as.
  A name neither leads to, a Service with no pod behind it, as for an operator run from a local build, and pods that do not all belong to one Deployment are refused, so a typo never stops an unrelated Deployment.
  The name is not rendered.
- **The case has to be `exclusive: true`**, or it does not parse: every namespace on the cluster depends on the operator.
- **A stop lasts until its task ends.** A `start:` of an operator no earlier step of the same task stopped does not parse, nor does a second `stop:` of one the task already stopped.
  A case that needs a longer window puts it in one task.
- **The stop is recorded on the Deployment**, as the label `jig.stackable.tech/stopped-by: <run id>` and the annotation `jig.stackable.tech/replicas` with the count, in the same patch that sets `spec.replicas: 0`.
  A jig killed while an operator is stopped leaves both, and [`jig cleanup`](operations.md#an-operator-a-killed-run-left-stopped) starts it again from them.
- **A Deployment scaled to 0 already, or stopped by another run, is refused.**
- **If something else changes `spec.replicas` while it is stopped**, such as a Helm upgrade, the start leaves that count and only removes jig's label and annotation, and says so.
- **Stop and start only.** There is no scaling to another count.

While the operator is stopped, its webhooks do not answer, for every namespace on the cluster.
commons-operator's restarter webhook has `failurePolicy: Ignore`, so a StatefulSet created meanwhile is created without what the webhook would add.
An operator whose webhook fails closed makes the API server refuse what it intercepts.
An object of a CRD whose conversion webhook is down cannot be read at a version other than its storage version.

### `timeout:`

Shortens the deadline for this step.
The task deadline still applies.

### `remains:` (the claim has to keep being true)

An ordinary assertion polls until it matches, which proves a state was reached.
`remains:` proves it stayed.

```yaml
- manifests: paused-assert.yaml
  remains: 30s
```

On a `manifests:` step it holds every assertion in the file at once: for the next 30 seconds, all of this stays true.
On a `check:` step the command has to keep exiting 0.
It is rejected on a `run:` step, which executes once, on a `helm:` or `patch:` step, which apply once, on a `delete:` step, whose claim is `recreated:`, and beside `rejected:`.

Running out of the task deadline mid-window is a failure, not a pass.
The message says which happened: `held for 10.0s of 20.0s, then stopped matching` with the diff from the moment it broke, or a message naming the task deadline.

It samples, it does not observe.
Checks run at `--poll-interval`, so a regression that persists is caught and one shorter than the interval is caught only by luck.

You need it when an assertion's expected value is unchanged from the previous step's.
`replicas: 0` after a step that already set replicas to zero matches on the first poll and passes before the operator could have acted.
An operator ignoring `reconciliationPaused` entirely would pass it.

### `rejected:` (the request has to be refused, for this reason)

```yaml
- manifests: internal-topic.yaml
  rejected: topics starting with __ are internal to Kafka
- patch: {apiVersion: kafka.stackable.tech/v1alpha1, kind: KafkaTopic, metadata: {name: orders}, spec: {topicName: null}}
  rejected: topicName is immutable
- check: {program: hdfs_as.sh, pod: hdfs-client-0, args: [alice, -ls, /bob]}
  rejected: OPA denied the request
```

The step passes when the request is refused and the refusal shows the text.
It fails at once when the request goes through, and when it is refused with other text, so a refusal for an unrelated reason, such as a webhook that cannot be reached, does not pass for the one the test means.
Where the text is looked for depends on the step:

| step | refused by | the text has to appear in |
| --- | --- | --- |
| `manifests:`, `patch:` | the API server: schema validation, a CEL rule, an admission webhook, or RBAC for a step with [`as:`](#as-run-a-step-as-a-serviceaccount) | the `message` of the `Status` it answered with |
| `run:`, `check:` with a shell command or `program:` | the command, exiting non-zero | a line of its stdout or its stderr |
| `run:`, `check:` with [`http:`](#http-a-request-from-a-pod) | the connection, before any HTTP answer | jig's [name for the failure](#rejected-on-an-http-request), whole |

A string is a fixed substring of that text, as `grep --fixed-strings` reads it.
`{$jig/regex: '<pattern>'}` has to match one whole line of it, as a [`$jig/regex`](#matchers-and-directives) matches a whole value, which is how alternatives such as `certificate_required|bad_certificate` are written.
An empty text, a pattern that matches an empty line, such as `.*`, and a pattern that does not compile are parse errors.
`jig lint` warns about a pattern that matches any line, such as `.+`, on every step.

`forbidden` is the one string that is a name rather than a substring: the authorizer refused the request, as RBAC does.
It needs a `403 Forbidden` whose message has the authorizer's sentence, `User "…" cannot <verb> resource "…"`, and on a command a line of the output with that sentence, which `kubectl` prints after `Error from server (Forbidden)`.
PodSecurity admission, a ResourceQuota, an OpenShift SCC and a namespace being deleted answer `403 Forbidden` and `is forbidden` too, and do not match it.
Claim one of those by its own text: `violates PodSecurity`, `exceeded quota`, `unable to validate against any security context constraint` or `because it is being terminated`.
So is RBAC's escalation check, which refuses a Role or binding granting more than its author holds with `is attempting to grant RBAC permissions not currently held`, and is claimed by that text.
The API server writes the sentence whichever authorizer refused, a webhook such as OPA included, and only appends the authorizer's reason, so it holds on OpenShift too.

On `manifests:` the file has to render to exactly one document to apply, and no assertion, since a refused object is not there to assert on.
An accepted object exists, so it fails the step and stays in the record teardown works from.
On `patch:`, the merge patch is what has to be refused, and a patch naming an object that does not exist fails as it does without `rejected:`.
A request that gets no answer, such as one past the deadline, fails as it would without `rejected:` too.

On `run:` the command runs once, and passes on a non-zero exit with the text.
On `check:` an attempt that exits non-zero without the text is retried until the deadline, which is how a client waits out a server that is still starting.
An attempt that exits 0 fails the step at once: what had to be refused got through and may have changed something, a deleted topic or a written file, so a later refusal proves nothing.
Wait for a policy that is still loading with a check that has to pass before the refusal, not by retrying the refusal.
A command the deadline ends is no refusal, whatever it printed.

A failure says which way it went:

```text
KafkaTopic/__consumer_offsets was accepted, where a rejection with "topics starting with __ are internal to Kafka" was expected
KafkaTopic/__consumer_offsets was rejected, but not with "topics starting with __ are internal to Kafka":
500 InternalError: Internal error occurred: failed calling webhook "kafkatopics.kafka.stackable.tech": … connection refused
check command 'hdfs_as.sh alice -ls /bob' exited 0, so what it sent got through, where a rejection with "OPA denied the request" was expected
failed without "OPA denied the request": exited with code 1: ls: Call From hdfs-client-0 to hdfs:8020 failed on connection exception: Connection refused
```

A command's failure carries its output, as any failed command's does.

The text has to be one only this refusal prints.
A client pointed at a dead port fails too, with its connection error, and a text that error contains passes the step for the wrong reason.
`jig lint` warns about a `run:` or `check:` text shorter than 8 characters, and about `error`, `failed`, `exception`, `denied`, `refused` and `connection refused`.
Whether a longer text is specific takes a run to tell: point the step at a closed port and see it fail.

`rejected:` is an error on `helm:`, `delete:` and `log:`, and together with `remains:`.
`jig lint` reports all of these, a `manifests:` file of other than one document to apply included.

#### `control:` on a command (the same command has to succeed first)

```yaml
- run:
    program: zkcli.sh
    pod: tenant/client
    args: [plain, "zk-server.{{ namespace }}.svc.cluster.local:2282", get, /data]
  rejected: likely server has closed socket
  control:
    pod: zk-server-default-0
    container: zookeeper
    args: [tls, "zk-server.{{ namespace }}.svc.cluster.local:2282", get, /data]
```

Beside a `run:` or `check:` with `rejected:`, `control:` changes some of the command and has to exit 0.
jig runs it first, on every attempt, and only then the command, so a refusal counts only while the same command, changed in what the step says the refusal is about, gets through.
A control that exits non-zero is retried by a `check:`, and fails the step naming the control, with its exit code and last line, and its output in the failure report.

| beside | `control:` changes |
| --- | --- |
| a `program:` | `args:`, `pod:` and `container:`, each replacing the program's, `container: null` removing it, and `env:` |
| a shell command | `as:`, another ServiceAccount, or `null` for jig's own identity beside a step with `as:`, and `env:` |

`env:` is a mapping of variables set for the control only, rendered: in the pod for a program, where `env` from the image starts it, and exported before a shell command, which reads them as `$NAME`.
The program and the shell command stay the step's.
A `program:`'s target is in its `args:`, so jig cannot see that both reach the same server, as it can for an `http:` request.
Keep the server in a const both use, which a [dead-port break](#rejected-the-request-has-to-be-refused-for-this-reason) then moves for both.
A control with `as:` runs with a token of that account, requested as the step's own is.
`as:` is an error in a program's control, as it is on the program.

`control:` without `rejected:` is an error, since a command that has to succeed shows that itself, and so is a control on a `log:` step.
`jig lint` warns about a command's `rejected:` without `control:`, as it does for an `http:` request, except `rejected: forbidden` under `as:`, which only the authorizer prints, and where the [`as:` warning](#as-run-a-step-as-a-serviceaccount) asks for the account to be seen working instead.
Without `as:` nothing asks that, so `rejected: forbidden` wants a control there too.
A control that runs as the step's ServiceAccount, which one without `as:` beside a step with `as:` does, is that account seen working.
`jig render` prints the control under its command.

### `as:` (run a step as a ServiceAccount)

```yaml
namespaces: [tenant]
tasks:
  - id: intruder
    steps:
      - manifests: intruder.yaml          # the ServiceAccount, a Role on its own namespace, the RoleBinding
      - run: kubectl create configmap own -n {{ namespaces.tenant }}
        as: tenant/intruder
      - patch: {apiVersion: v1, kind: ConfigMap, metadata: {name: test-zk}, data: {ZOOKEEPER_HOSTS: elsewhere:2181}}
        as: tenant/intruder
        rejected: forbidden
```

Make a step's requests with a ServiceAccount's identity instead of jig's, for a claim about what that identity may do: that it is refused outside what its Role grants, or that an identity an operator created cannot reach another namespace.
`as: <name>` is a ServiceAccount in the run's namespace, and `as: <name>/<account>` one in the namespace [`namespaces:`](#namespaces) declares as `<name>`.
Neither is rendered.

Before the step, jig asks the TokenRequest API for a token of the ServiceAccount, valid for 10 minutes or the step's deadline and a minute more, whichever is longer.
When the API server issues a shorter token than the step's deadline needs, because of its `--service-account-max-token-expiration`, the step fails before it runs: an expired token is answered `401 Unauthorized`, which `rejected: forbidden` does not match, so the step would otherwise fail without saying why.

- **`manifests:`, `patch:` and `delete:`** make every request with the token, discovery included.
  A server-side apply needs `create` and `patch` on the kind, and a `delete:` needs `get` or `list` to find what it deletes.
- **`run:` and `check:` with a shell command** get `KUBECONFIG` pointing at a kubeconfig that holds the API server's address and CA and the token, and nothing of jig's own credentials, with the ServiceAccount's namespace as the context's namespace, as in a pod running as it.
  The file is `jig-kubeconfig-<random>` in `$TMPDIR` (`/tmp` when unset), created readable only by the user, and removed when the step ends or jig exits on a second Ctrl+C.
  A jig killed with SIGKILL leaves it, holding a token valid until it expires or [`jig cleanup`](operations.md#jig-cleanup-and-the-lease) deletes the namespace and with it the ServiceAccount.

The token is never printed: every output, the reports, `--otlp` and `--dump-dir` show `<secret token of tenant/intruder>` where it would appear, as for a [secret `bind:`](#secrets).
jig creates the namespaces and nothing else: the ServiceAccount, its Role and the RoleBinding are the test's own manifests, since what the identity was granted is part of the claim and a reader has to see it.
A ServiceAccount an operator creates is a valid `as:` too.
Objects applied as the ServiceAccount are deleted by teardown as any other, with jig's identity, and what a failure report shows, the namespace's pods, Warning events and container logs, is read with jig's identity too.

It combines with [`rejected:`](#rejected-the-request-has-to-be-refused-for-this-reason), which is how a refusal by RBAC is claimed: `rejected: forbidden` matches the authorizer's `User "system:serviceaccount:..." cannot ...`, in the API server's answer to `manifests:` and `patch:` and in what a `kubectl` command prints, and not a PodSecurity or quota refusal of a request RBAC allowed.
A step that fails to get a token fails, with or without `rejected:`: a ServiceAccount that does not exist is not a refusal.

- **Not on a `manifests:` file with an assertion.** A read the identity may not make would let an `absent` assertion pass.
  Claim a refused read with a `check:` with `as:` and `rejected: forbidden`.
- **Not on a `program:` or an `http:` request**, which run in a pod with that pod's identity, nor on a `log:` step, nor on `helm:`, `operators:` and `operator:`.
  A pod that has to act as a ServiceAccount sets `serviceAccountName`, and can sit in [another of the case's namespaces](#a-pod-in-another-of-the-cases-namespaces).
- **A step's line ends in `as tenant/intruder`** in the live view, and the plain output prints the account and its namespace when the token is in hand.
  `--report-json` lists each such step of a task under `as`, and a rejection made as one carries it as `as`.
  `--otlp` puts it on the step's span as `jig.service_account`.

`jig lint` warns about an `as:` naming a ServiceAccount no manifest of the case applies, which an operator may create, and about a `rejected:` with `as:` when no earlier step of the task or a task it needs succeeds as the same ServiceAccount: a token the API server does not accept is refused everything, so a refusal shows the Role refused only once the identity was seen to work.
Whether the Role allows what the step does is not checked, and neither is whether this cluster's authorizer says `forbidden`.

## Assertions

An assertion is a YAML document in a manifest file carrying the label `jig.stackable.tech/assertion`.
Everything else in the file is applied to the cluster.

An applied document that declares `status:` is almost always an assertion missing its label: the API server discards `status` on apply to a kind with a status subresource, so the step passes having asserted nothing.
`jig lint` warns about it, and so does a run, after the [startup block](#the-startup-block).
On a custom resource whose CRD declares no status subresource, `status` is applied as written, and the warning can be ignored.

```yaml
# Applied
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
data:
  key: value
---
# Polled. The label is stripped before matching.
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  labels:
    jig.stackable.tech/assertion: match
data:
  key: value
```

| Value | |
| --- | --- |
| `match` | poll until the declared fields match, or the deadline passes |
| `absent` | poll until the named resource is gone (kuttl's `*-errors.yaml`). For objects it cannot name, see [None left](#none-left) |
| `all` | poll until every object of the kind carrying the other labels matches, and, with `jig.stackable.tech/count`, until exactly that many do, see [Every object of a kind](#every-object-of-a-kind) |
| `any` | poll until an Event matches the declared fields, or with `jig.stackable.tech/count: "0"` until none does, see [Events](#events) |

`absent` matches on name only.
Declaring fields is an error: ignoring them silently would be a false pass.

An assertion is read from the run's namespace unless it declares one of the case's [`namespaces:`](#namespaces).
`metadata.namespace` can be left out.
Written, it has to be `"{{ namespace }}"` or `"{{ namespaces.<name> }}"`, and a cluster-scoped kind takes none.
Any other value fails the task before anything in the file is applied, and `jig lint` reports it.

Any other label under `jig.stackable.tech/` than this one and [`jig.stackable.tech/count`](#how-many-objects) is rejected.
A near-miss would otherwise be server-side applied against live resources.
The label is read from `metadata.labels` only.
Set at the document root or elsewhere in its top-level `metadata`, such as `metadata.annotations`, it is an error, because the document would be applied rather than asserted.
Deeper down, such as in a pod template, it is ordinary content.

### Every object of a kind

For objects a test cannot name, such as the ones a demo creates, `all` asserts the declared fields on every object of the kind in the run's namespace:

```yaml
apiVersion: batch/v1
kind: Job
metadata:
  labels:
    jig.stackable.tech/assertion: all
    app.kubernetes.io/instance: airflow
status:
  succeeded: 1
```

The other labels are a label selector: only objects carrying every one of them are read, and without other labels every object of the kind is.
They are plain strings.
A matcher or an unquoted `true` there is rejected at parse time.
A `metadata.name` is rejected too, since one named object is a `match` assertion.

- **Every selected object has to match**, and the assertion polls until all of them do, so an object still starting holds it rather than failing it.
  Each poll reads what exists at that moment, so an object created after the assertion passed is not checked.
  Put the assertion after whatever creates the objects.
- **No object selected fails**, naming the kind and the labels: a demo that created no Jobs is broken, not finished.
  Selecting too few fails only with [a count](#how-many-objects).
- **A failure** says how many of the selected objects do not match, shows the diff of the first three by name, names up to ten more and counts the rest.
- **One namespace of the case only**, the run's unless `metadata.namespace` names another of the case's.
  A cluster-scoped kind is rejected before the file is applied, because listing it would read every such object on the cluster.

A label selector matches every object carrying those labels, whoever made it.
The Service listener-operator creates for a Listener carries the Listener's labels, and its owner is the Listener, not the product's custom resource.
So `all` is a claim about every object labelled that way, not about every object one owner made.
To assert ownership, name the objects and declare their `ownerReferences`.

It combines with everything else an assertion takes: [`remains:`](#remains-the-claim-has-to-keep-being-true) holds every selected object for the window, including one created during it, and an empty selection or a wrong count mid-window breaks the hold.
List selectors, `$jig/exact` and the matchers apply to each object.
To say no object of the kind carrying the labels exists, give it [a count of 0](#none-left).

#### How many objects

Without a count, `all` checks the objects that exist when it polls, and not how many there should be.
A StatefulSet with `replicas: 3` creates its pods one at a time, so while only `zk-0` exists and is ready, "every pod is ready" holds, and an operator that creates too few objects passes for good.
`jig.stackable.tech/count` says how many there have to be:

```yaml
apiVersion: v1
kind: Pod
metadata:
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "3"
    app.kubernetes.io/name: zookeeper
status:
  conditions[type=Ready]:
    status: "True"
```

- **Exactly that many**, and every one of them matching.
  The assertion polls until both hold, and too many fails as well as too few.
  A rolling update's surge or terminating pods count until they are gone: a plain poll waits for that, but under `remains:` they fail the assertion.
- **Not part of the selector**, like the assertion label.
- **A whole number written as a string**, so `"3"` or `"{{ consts.replicas }}"`.
  `"0"` is [None left](#none-left).
  An unquoted `3` is rejected with a hint to quote it, and so is the count on a document that is neither an `all` nor an [`any`](#events) assertion, by `jig lint` and before a run applies the file.
- **A wrong count is reported first**, as `3 expected, 1 found`, naming the objects found, each terminating one with its `deletionTimestamp`, followed by the diffs of any of them that do not match.

There is no "at least n".
A count is a fixed replica count's claim, and a minimum would need a different design.

#### None left

`jig.stackable.tech/count: "0"` claims that no object of the kind carrying the other labels exists, for objects a test cannot name, such as a driver pod spark-submit names or a topic nobody created:

```yaml
apiVersion: v1
kind: Pod
metadata:
  labels:
    jig.stackable.tech/assertion: all
    jig.stackable.tech/count: "0"
    spark-role: driver
```

- **Polled until it holds**, as a named `absent` is, since deletion takes time.
  Under [`remains:`](#remains-the-claim-has-to-keep-being-true) the selection has to stay empty for the window, which is the claim that an operator does not recreate what was removed.
- **A terminating object is still there**, until the API server stops returning it, as for `absent` and `kubectl get`.
  For live objects only, use a positive count with `deletionTimestamp: {$jig/absent: true}`.
- **Nothing besides the labels.** The document declares only `apiVersion`, `kind` and `metadata.labels`, and `metadata.namespace` if it has to.
  Anything else is an error by `jig lint` and before the file is applied, since no object is left to check it against.
  A templated count that renders to `"0"` on a document with more is refused when the run parses it.
- **Over-matching fails, never passes.** The selector also picks objects someone else made with those labels, so a stray one fails the test rather than hiding a leftover.
- **Under-matching passes.** A mistyped label selects nothing and passes whether or not the objects are left, so assert them under the same labels before they are removed: an `all` with the same labels or more, or a `match` declaring them, earlier in the task or in a task it `needs:`.
  `jig lint` warns about a count of 0 with labels and no such assertion.
  Without labels there is nothing to mistype, and a wrong `apiVersion` or `kind`, or one the cluster does not serve, fails the poll rather than listing nothing.
- **The failure** lists what is left, one object per line, each terminating one with its `deletionTimestamp`:

  ```text
  Assertion failed: Pod/*[app=left-over], 0 expected, 2 found:
    Pod/forgotten
    Pod/slow-to-go (terminating, deletionTimestamp 2026-11-29T10:00:30Z)
  ```

No labels selects every object of the kind in the namespace.
One kind per document: "nothing of any kind carries these labels" has no form, and neither has a set-based selector such as `!app.kubernetes.io/role-group`.
A cluster-scoped kind is refused, as for every `all` assertion.

### Events

An Event has a generated name and no labels, so neither `match` nor `all` can pick the one a test means.
`any` picks it by what it says: the declared fields select, and the assertion polls until one Event in the namespace matches them.

```yaml
apiVersion: v1
kind: Event
metadata:
  labels:
    jig.stackable.tech/assertion: any
involvedObject:
  kind: TrinoCluster
  name: trino
type: Warning
message: {$jig/contains: no-such-s3-connection}
```

With `jig.stackable.tech/count: "0"` it polls until no Event matches, which under [`remains:`](#remains-the-claim-has-to-keep-being-true) is the claim that none appears for the window.

- **Either view.** The API server serves every Event as core `v1`, with `involvedObject`, `message`, `count` and `lastTimestamp`, and as `events.k8s.io/v1`, with `regarding`, `note`, `series` and `eventTime`.
  The assertion reads the view its `apiVersion` names, so its fields are that view's.
  A recorder writing either API shows up in both.
- **Only fields an Event has.** A top-level field the view does not have, the other view's name for one included, and a field of `involvedObject`, `regarding` or `related` that an object reference does not have are parse errors, since no Event would match them and a count of `"0"` would pass.
- **The fields are subset-matched** like any assertion's, with the matchers.
  Say what makes the Event the one meant: the object, the `type`, the `reason`, and a `message` with `$jig/contains` or `$jig/regex`.
- **Not `metadata.name` and no labels**, which are errors, and nothing beside `metadata` is an error too.
- **A repeated Event is one object.** A recorder folds the same Event into the one it wrote before, counting up `count` or `series.count`, and client-go's, after ten similar Events within ten minutes, writes one whose message starts with `(combined from similar events):` and a space.
  So a count other than `"0"` would count objects and not occurrences, and is an error.
  Assert `count` itself for how often.
- **Events expire.** The API server deletes each about an hour after it was last seen, by its `--event-ttl`.
  An Event the test means was usually written during the run, but one older than the TTL is gone and a count of 0 then passes.
- **No time window.** Every Event in the namespace counts, whenever it was written, so a presence claim can be met by one from an earlier step.
  Make the message specific to what the step caused.
- **The run's namespace**, or the one `metadata.namespace` names.
  An Event about a cluster-scoped object is written to `default`, which the assertion cannot read.

A failure lists the Events about the object, or every Event in the namespace when the fields name none, newest last, with how often each repeated:

```text
Assertion failed: Event/*[about TrinoCluster/trino], none of the 2 Events about TrinoCluster/trino matches:
  Normal TrinoCluster/trino Applied: applied
  Warning TrinoCluster/trino ReconcileError: S3Connection other not found (x4)
```

A count of 0 lists the Events that match.
`jig lint` warns about a count of 0 on an Event about an object no earlier assertion of the task or a task it needs names with `match`, since a mistyped name passes it.

### Subset matching

Fields the live resource carries but the assertion does not declare are ignored.
Declare a field when being wrong about it would otherwise go unnoticed, not because it happens to be there.

Lists are matched by identity where Kubernetes declares one.
jig reads `x-kubernetes-list-map-keys` from the API schema, so `env` matches by `name`, and `ports` by `containerPort` and `protocol` together.
Declare one entry and its position doesn't matter, and entries the assertion does not declare are ignored.

Every other list is matched by position and whole: it has to hold exactly the declared elements, in order, and an element more or less is a mismatch.
That covers lists the schema calls atomic (`command`, `args`, RBAC `verbs`), lists in a Stackable custom resource, which carry no keys, and lists inside a [parsed document](#jigxml-jigyaml-jigjson-assert-inside-an-embedded-document).
`command: [sh, -c]` fails against `[sh, -c, echo hi]`.

An empty list, keyed or not, asserts that the live list is there and empty, such as `objectOverrides: []` in a Stackable custom resource.
The API server leaves an empty list out of a built-in kind and out of any object's `metadata`, so there `env: []` or `finalizers: []` meets a missing field and fails.
Say there are none with `{$jig/absent: true}`.
`jig lint` warns about an empty list in either place.

A keyed list is matched by key only when every declared element carries all of its key fields.
Otherwise it is matched by position, and so whole: `ownerReferences` is keyed by `uid`, which an assertion leaves out because it is random per install, so declaring one owner asserts that there is exactly one.
Where jig cannot read the schema for an API version, it knows no keys, and every list under it is matched whole.
To check one element of a list without claiming the rest, [a selector](#selecting-a-list-element) picks it.
That is how `status.conditions` of most Stackable custom resources is asserted, since their schema declares no key for it.

### Selecting a list element

`conditions[type=Available]` picks the element of `conditions` whose `type` is `Available`, wherever it sits in the list:

```yaml
apiVersion: kafka.stackable.tech/v1alpha1
kind: KafkaCluster
metadata:
  name: test-kafka
  labels:
    jig.stackable.tech/assertion: match
status:
  conditions[type=Available]:
    status: "True"
```

It is the syntax `$jig/xml` uses for [selecting an element](#jigxml-jigyaml-jigjson-assert-inside-an-embedded-document), and it works on any list of mappings.
Use it for a list whose schema declares no key, which jig would otherwise match whole, by position.
On a list the schema does key, it can select by a field other than the key, such as `containers[image=...]`.

The right-hand side is a mapping of the element's fields, matched as a subset like any other mapping.
`{}` asserts only that the element is there.
A mapping that declares the selector's own field again is rejected at parse time.
With a scalar or a matcher on the right, the key is not a selector but an ordinary key spelled with brackets, as `a[b=c]: "1"` in a config override, because a list element is a mapping.

The value is compared as text, so `ports[containerPort=8080]` finds the number `8080`.
It is matched exactly: `kubectl wait --for=condition=available` ignores case, a selector does not.

`ports[containerPort=8080,protocol=TCP]` selects by two fields, and the element has to hold both.
It is the form a diff prints for an element of a list the schema keys on two fields, so that path pastes back as a key.
To select a value holding `,`, `=`, `]` or `"`, see [Quoting a selector value](#quoting-a-selector-value).

- **No element matches:** the assertion fails, naming the selector and the values the list holds, so `[type=available]` against a list holding `Available` says so.
- **Several elements match:** the assertion fails, saying how many and what each one holds.
  A selector names one element, and comparing with whichever came first would make the result depend on an order nobody asserted.
  The same holds for a selector inside `$jig/xml`.
- **The field is not a list:** the assertion fails, saying a list was expected.

Several selectors may reach into the same list, by the same field or by different ones, and each is matched on its own.

`$jig/exact` on the mapping holding the selector counts the list as declared.
Inside the selected element it makes that element exact.
Neither says anything about the other elements of the list: `$jig/exact` does not apply to lists, and a selected list is not matched whole.

A key of the live object spelled exactly like the selector wins, since a free-form map such as a config override may hold `a[b=c]` as a key.
A key containing `[` with a mapping on the right that is not shaped `list[field=value]` is rejected at parse time, so a mistyped selector does not poll to the deadline as a missing field.
Only the assertion documents are checked.
An applied document is sent as written.

All assertions in one file are evaluated, even after one has failed.
Three typos cost one run, not three.
The first failure normally spends the deadline, so the ones after it get a single attempt.

## Matchers and directives

`$jig/` is a reserved prefix, and an unknown directive is an error.
A key starting with `$jig/` in any case counts, and so does `$jig` with a separator before a directive's name: `$JIG/regex` and `$jig.regex` are errors that name the directive meant, while `$jig_home` is an ordinary key.

A directive is always a mapping key, never a string.
A string value starting with `$jig/` is an error, because it would be applied or compared as literal text:

```yaml
data:
  key: "$jig/regex: ^abc"   # error
  key: {$jig/regex: '^abc'} # a matcher
```

Only the start of the string counts, so a script or a sentence that mentions `$jig/` further in is left alone.
A value that really starts with `$jig/` is applied with [`$jig/fromFile`](#jigfromfile-take-the-value-from-a-file) and asserted with `$jig/regex`.

Each one belongs in one kind of document.
`$jig/exact`, `$jig/regex` and `$jig/lines` say what a value must be, so they belong in an assertion.
In a document that would be applied they are an error, because they would otherwise be sent to the API server.
`$jig/fromFile` builds a value, so it is the other way round.

### `$jig/exact` (make a mapping exact)

A sibling key flagging the mapping it sits in.
Keys the resource carries but the assertion does not declare become mismatches.

```yaml
data:
  $jig/exact: true
  ZOOKEEPER_HOSTS: "test-zk-server-default:2282"
  ZOOKEEPER_CHROOT: "/znode-a1b2c3"
```

Not inherited.
A nested mapping opts in with its own sentinel.
That keeps `metadata` usable, since it carries a uid and a resourceVersion nobody wants to declare.

Does not apply to lists.
A list matched by position is whole with or without it, and a keyed list stays partial under it.
See [Subset matching](#subset-matching).

### `$jig/regex` (the value must match a pattern)

For a value only knowable at run time, where the shape is the claim:

```yaml
data:
  ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}
```

The pattern must match the whole value.
It is compiled as `^(?:<pattern>)$`, so a pattern cannot under-constrain by matching a substring.
Anchors you write yourself stay harmless.

Single-quote the pattern.
`'3\.9\.[0-9]+'` is fine.
The double-quoted `"3\.9\.[0-9]+"` is a YAML parse error, since `\.` is not a valid escape in a double-quoted scalar.

The braces are plain YAML flow style, not jig syntax.
An indented block mapping is the same document.

### `$jig/contains` (the value must contain this text)

For a claim about one piece of a longer value, such as a metric in a scraped body or the reason in a refusal:

```yaml
data:
  metrics: {$jig/contains: "zk_quorum_size 3"}
  response: {$jig/contains: "no permissions for [indices:data/read/search]"}
```

The text is fixed, read as `grep --fixed-strings` reads it: `.`, `[` and `*` are themselves, so nothing needs escaping.
It may appear anywhere, across line breaks included, which is the difference from `$jig/lines`.
Quote the text: in the braces form, an unquoted `,`, `[`, `{`, or `:` followed by a space, is YAML syntax rather than part of it.

A number or a bool is matched as its text, as `$jig/regex` does, so `{$jig/contains: "44"}` passes on `8443`.
A mapping, a list or `null` fails.
An empty text is an error, since every value contains it, and so is a text that is not a string: write `"8080"`, not `8080`.

A failure shows one line of the value, not all of it: the line holding the longest start of the text, cut to about 100 characters around it, and where that line is.
At least half the text's first line, after any leading line breaks, has to be there to count.
When several lines hold it, the shortest is shown, which in a metrics body is the value rather than its `# HELP` line.
With no such line, the start of the value is shown.

```text
-   metrics: "zk_quorum_size 1.0" (line 66 of 126, with the first 15 characters of the text)
+   metrics: contains "zk_quorum_size 3"
```

Not a substitute for `$jig/regex` where the claim is the shape of the whole value, nor for [`$jig/metric`](#jigmetric-a-prometheus-sample-with-these-labels-and-value) where it is a metric's value: `"zk_quorum_size 3"` fails on `zk_quorum_size 3.0`.

### `$jig/lines` (the value must contain these lines)

Each entry has to appear as a complete line of the value.
For a generated config file where a handful of lines are the claim and the rest moves with the product:

```yaml
data:
  jvm.config:
    $jig/lines:
      - "-Xms3276m"
      - "-Xmx3276m"
```

Order-independent, and the lines need not be adjacent.
Neither is part of the claim.

Trailing whitespace in the file is ignored.
Leading whitespace is not, since indentation is part of a line in YAML or XML.

A failure names the declared line and the nearest line the file actually has, which is usually the same key with a different value.
When exactly one line in the file has the same key before the first `=`, it counts as the near miss however short it is, so a declared `=error` names the file's `=warn`.

Not a substitute for `$jig/regex`.
A claim about the shape of a value is still a pattern.

### `$jig/notEmpty` (the value is present and has content)

For a value nobody can know in advance, where the claim is that it was generated at all:

```yaml
data:
  INTERNAL_SECRET: {$jig/notEmpty: true}
```

Written in the position the value would occupy, as the mapping's only key.

A secret generated per install has no content to assert, and omitting the key is not available under `$jig/exact`, which makes an undeclared key a mismatch.
That combination is why this exists.

Empty means: an empty or whitespace-only string, an empty list, an empty mapping, or `null`.
A number or a bool is never empty, so `0` and `false` pass: wanting a non-zero port is a different claim, `{$jig/gt: 0}`.

`true` is the only accepted payload.
`$jig/notEmpty: false` is rejected instead of being read as "assert this is empty", because that claim is already spelled `key: ""`.

### `$jig/sameAs` (the value equals another field of the same object)

For a claim that holds whatever the numbers are, where a literal would be right on one cluster only:

```yaml
apiVersion: apps/v1
kind: DaemonSet
metadata:
  name: opa-server-default
status:
  observedGeneration: {$jig/sameAs: metadata.generation}
  updatedNumberScheduled: {$jig/sameAs: status.desiredNumberScheduled}
  numberAvailable: {$jig/sameAs: status.desiredNumberScheduled}
```

`numberAvailable: 1` passes on a one-node cluster and is wrong on any other.
`observedGeneration` is what keeps the claim from passing at once: a DaemonSet its controller has not seen yet reports `desiredNumberScheduled: 0` and `numberReady: 0`, which are equal.
Pair a comparison of two status fields with it.
A StatefulSet that has rolled out is three such claims, which is what `kubectl rollout status` waits for:

```yaml
status:
  observedGeneration: {$jig/sameAs: metadata.generation}
  readyReplicas: {$jig/sameAs: spec.replicas}
  currentRevision: {$jig/sameAs: status.updateRevision}
```

The path starts at the object's root and is written the way a diff prints one: dotted keys, a quoted key when it contains a dot, `[n]`, and `[field=value]` for a list element.
Inside `$jig/xml`, `$jig/yaml` and `$jig/json` it still starts at the object, not at the parsed document, and no path reaches into a parsed document, so two of its properties cannot be compared with each other.
The values compare with their types, so `3` and `"3"` differ, and so do `3` and `3.0`.
A mapping or a list compares whole, key order aside.

Both fields have to be there.
Two missing fields do not match, so a StatefulSet scaled to 0, which leaves `readyReplicas` out, fails `readyReplicas: {$jig/sameAs: spec.replicas}`.
A path that does not parse, and one naming the field the matcher is written at, are rejected at parse time.
The diff shows the value it was compared with and where that came from: `+   readyReplicas: 3   (spec.replicas)`.

Only fields of the one object compare.
There is no comparison across two objects.

### `$jig/absent` (the key is not there)

```yaml
metadata:
  finalizers: {$jig/absent: true}
status:
  config:
    segment.ms: {$jig/absent: true}
```

A key holding `null` is there, and so is an empty list.
A missing parent leaves every key below it absent, so the second claim holds for an object with no `status.config` at all.
A sibling declaring a value still needs the parent.

Under `$jig/exact` the key counts as declared, so the mapping may not have it and it is not reported as an extra key.
Under a selector it is rejected at parse time, since `conditions[type=Degraded]: {$jig/absent: true}` names no key that could ever be there, and would always pass.
Asserting that no list element matches a selector is not supported.

`true` is the only accepted payload, as for `$jig/notEmpty`.

### `$jig/gt`, `$jig/ge`, `$jig/lt`, `$jig/le`, `$jig/between` (the value is a number in range)

For a number whose exact value is not the claim, only that it is above, below or between bounds:

```yaml
status:
  readyReplicas: {$jig/ge: 3}
data:
  partitions: {$jig/gt: 0}
  heap: {$jig/between: [1Gi, 4Gi]}
```

`gt` is above, `ge` at least, `lt` below and `le` at most.
`between` takes `[low, high]` and includes both ends.

The value may be a YAML number or a string holding one: a decimal such as `"16"` or `"0.5"`, a Prometheus sample value such as `1.0E9` or `+Inf`, or a Kubernetes quantity such as `500m` or `2Gi`.
Surrounding whitespace is ignored.
A bound is written the same ways, so `{$jig/ge: 1Gi}` passes on `1024Mi`.
Anything else fails and the diff says `(not a number)`: a word, a bool, `null`, a mapping, a list, and a number with text after it such as `3 pods`.
`NaN` fails every comparison.
Numbers compare as 64-bit floats, so integers above 2^53 lose their last digits.

A bound that is not a number, and a `between` that is not two numbers with the low one first, are errors at parse time.
A bound can be a value a task's `vars:` read, such as `generation: {$jig/gt: "{{ vars.before }}"}` for a counter that has to grow past what it was when the task started.
`jig lint` and `jig render` have no cluster to read it from, so they accept the binding's placeholder where a number goes, and the run compares the value it reads.

Inside `$jig/json`, `$jig/yaml` and `$jig/xml` they compare a value of the parsed document, XML text included.
They do not reach into a line of `$jig/lines` or `$jig/contains`, which are text.
For Prometheus text, use [`$jig/metric`](#jigmetric-a-prometheus-sample-with-these-labels-and-value), and for a number inside another line, `$jig/regex`.

An `http:` step's `response.status` takes them too: `status: {$jig/lt: 500}`.

### `$jig/metric` (a Prometheus sample with these labels and value)

For a `/metrics` body, an `http:` step's `response.body`, where the claim is about one metric:

```yaml
response:
  status: 200
  body:
    $jig/metric:
      - name: kafka_network_requestmetrics_requests_total
        labels: {request: Metadata}
        value: {$jig/ge: 1}
      - name: hadoop_datanode_blocks_read
        labels:
          host: {$jig/regex: 'hdfs-datanode-default-[0-9]+\..*'}
          port: 9866
      - {name: zk_quorum_size, value: 3}
```

The value is parsed as the Prometheus text exposition format.
An entry holds when at least one sample has its name and labels, and every sample that has them has its value.
So `{name: up, value: 1}` fails when one of several targets is down, and an entry that wants one of several samples to have the value names the label that tells it apart.
One entry may be written without the list.

- `name` is the sample's name as the line spells it, so a histogram's `_bucket`, `_sum` and `_count` are three names.
  Required.
- `labels` is a subset, matched as fields are: a label the sample has and the entry does not name is ignored, `$jig/exact: true` makes the set exact, and a label value may be a matcher, `{$jig/absent: true}` included.
  A number or a bool is read as its text, so `port: 9866` is `port="9866"`.
- `value` is a number, compared by value so `3` matches `3.0`, or one of the numeric matchers above.
  Without it, the entry claims only that such a sample is there.

This is what `$jig/contains: "zk_quorum_size 3"` cannot say: that one fails on `zk_quorum_size 3.0`, passes on `zk_quorum_size 30`, and a `$jig/regex` asserting a counter above 0 has to spell the float syntax out.

Comments, `# HELP`, `# TYPE` and `# EOF` are skipped, and a timestamp or an OpenMetrics exemplar after the value is ignored.
A line that is none of these, such as an HTML error page, fails as `Prometheus metrics` against the line that would not parse, rather than as a missing metric.
A metric name written in quotes inside the braces, which Prometheus 3 allows for names outside `[a-zA-Z_:][a-zA-Z0-9_:]*`, does not parse.

A failure is listed under the metric's name, beside up to three of the samples of that name the body has, those whose labels match first, or the nearest name when the body has none of it:

```text
  body:
    -   kafka_network_requestmetrics_requests_total: {request="Metadata",version="12"} 0.0, {request="Produce",version="9"} 4.0
    +   kafka_network_requestmetrics_requests_total: {request="Metadata"} >= 1
    -   kafka_server_brokertopicmetrics_bytesin: <missing>, nearest name: kafka_server_brokertopicmetrics_bytesin_total
    +   kafka_server_brokertopicmetrics_bytesin: a sample
```

A misspelt key, a name that is not a metric name, `labels` that is not a mapping and a `value` that is neither a number nor a numeric matcher are errors at parse time.

### `$jig/xml`, `$jig/yaml`, `$jig/json` (assert inside an embedded document)

A ConfigMap value is often a whole document in another format.
These parse it and match the declared structure against the result, so the assertion is written against the document rather than its text:

```yaml
data:
  hive-site.xml:
    $jig/xml:
      configuration:
        property[name=hive.metastore.warehouse.dir]:
          value: /stackable/warehouse/override
```

Subset matching, `$jig/exact` and the other matchers all work inside the parsed document, and a failure is a normal field diff.
A value that will not parse is reported as itself: that a generated `hive-site.xml` is not valid XML is a finding about the product, not a missing field.

Reach for this when one claim spans more than one line.
A properties file puts `connector.name=tpch` on one line, so `$jig/lines` already proves the pairing and is the simpler thing to read.
XML does not: the claim "the property named `common-var` has the value `group-value`" is about a *pairing*, and asserting the two lines exist passes when the values are swapped between properties, because both lines still occur.
That is the mistake the assertion is there to catch.

**XML** becomes mappings, sequences and strings:

| In the document | In the assertion |
| --- | --- |
| `<id>local-provider</id>` | `id: local-provider` |
| `<property name="Partitions">16</property>` | `@name` and `#text` keys |
| `<layout class="XMLLayout" />` | `layout: {@class: XMLLayout}` |
| the same element twice | a sequence |
| comments, whitespace between elements | dropped |

The root element is a key, so its name is asserted too.
A namespace prefix stays part of the name: `<log4j:configuration>` is the key `log4j:configuration`, and `xmlns:log4j` is an ordinary `@xmlns:log4j` attribute.
Text is the element's value when it has nothing else and `#text` when it also has attributes or children.

**Selecting an element.** `property[@name=Partitions]` picks the `property` whose `@name` is `Partitions`:

```yaml
  state-management.xml:
    $jig/xml:
      stateManagement:
        local-provider:
          id: local-provider
          property[@name=Directory]: /stackable/data/state
          property[@name=Partitions]: "16"
```

The field may be an attribute (`@name`) or a child element (`name`, as in the Hive example above).
A scalar on the right is a claim about the element's own text.
A mapping is a claim about its children and attributes.
Write the selector rather than the sequence: XML cannot distinguish one element from a list of one, so an element occurring once parses to a mapping and twice to a sequence, and a selector reads the same either way.
All selectors on the same element must use the same fields.

There is no positional selection.
Every repeated element in every operator's config carries its own identity, and `property[2]` would be a claim about generated ordering.

**YAML and JSON** parse straight to the same shape the matcher already walks, so none of the above applies.
There are no attributes, no text-versus-children distinction and no one-or-many coercion.
JSON keeps scalar types, so a port is `8443` and not `"8443"`.
The document may be a list or a scalar, as an HTTP body often is: `body: {$jig/json: [{n: 6}]}` matches Druid SQL's `[{"n":6}]`, and a whole list has to have the declared length.

Inside a parsed document, selectors are **XML only**.
An XML element name cannot contain `[`, so `property[@name=x]` is unambiguous.
A YAML or JSON key can contain it literally.
Sequences in those formats match whole, by position, which suits a list of Vector inputs.
A selector in a `$jig/yaml` or `$jig/json` assertion is rejected at parse time instead of being read as a key.

### Where a matcher goes

`$jig/regex`, `$jig/contains`, `$jig/lines`, `$jig/notEmpty`, `$jig/sameAs`, `$jig/absent`, the numeric matchers, `$jig/metric`, `$jig/xml`, `$jig/yaml` and `$jig/json` are written in the position the value would occupy, as the mapping's only key.
Sibling keys are rejected at parse time, since there would be nothing for them to mean.
Note the asymmetry with `$jig/exact`, which is a sibling key flagging the mapping around it.

All of them are validated when the file is parsed, so a broken pattern, an empty line list or a mistyped selector fails at load rather than polling to the task deadline first.
`jig render` catches them without a cluster.

### `$jig/fromFile` (take the value from a file)

In a document that will be applied, `$jig/fromFile` stands in for a value, as the mapping's only key.
The path is relative to the case directory, like `manifests:` and a helm values file:

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: prepared-logs
data:
  prepared-logs.airlift.json:
    $jig/fromFile: prepared-logs.airlift.json
```

Use it for a fixture too big or too awkward to inline.
A file of deliberately malformed log events stays lintable as the thing it is, which hand-escaping it into `data:` loses.

Resolved after the document is parsed, so the contents become the value whatever they contain.
Quotes, backslashes, tabs and lines starting with `-` need no escaping, and indentation is not a question that arises.

The file is read when the document is applied, and `jig render` and `jig lint` report a missing one without a cluster.
`jig render` does not print the contents: they are on disk already, and a two-kilobyte fixture inlined into a preview buries the document it belongs to.

Absolute paths and `..` are rejected: the first makes the case unrunnable on anyone else's machine, the second walks out of the directory the test is allowed to know about.

## What jig puts on the objects it touches

Every object jig creates or applies is labelled with where it came from, so it can be found again, which matters most for a cluster-scoped object, whose namespace cannot answer the question.

| Label | |
| --- | --- |
| `app.kubernetes.io/managed-by` | `jig` |
| `jig.stackable.tech/case` | the case name |
| `jig.stackable.tech/run` | one `jig run`, shared by every combination it started |
| `jig.stackable.tech/combination` | the namespace, which is already unique per combination |
| `jig.stackable.tech/dim-<name>` | one per dimension value |
| `jig.stackable.tech/task` | the task that applied it. Absent on the namespace itself |

An operator Deployment an [`operator:`](#operator-stop-an-operator-for-part-of-a-task) step stopped carries `jig.stackable.tech/stopped-by` with the run id and the annotation `jig.stackable.tech/replicas` until it is started again.
It gets none of the labels above, since jig did not create it.

```bash
kubectl get all -A -l jig.stackable.tech/run=4a4abc57      # one whole invocation
kubectl get all -A -l jig.stackable.tech/case=smoke        # every combination of one case
kubectl get cm -A -l jig.stackable.tech/dim-use_tls=true   # one side of a dimension
```

Annotations carry what a label cannot.
A label value is capped at 63 characters and admits only alphanumerics with `-`, `_` and `.`, so a value that does not fit is **left off rather than trimmed**: a label that silently became a different string still answers a selector.
The exact value is in `jig.stackable.tech/dimensions`, alongside `jig.stackable.tech/reproduce` with the `--set` flags for that combination, plus any `--add`, `--image` and `--fact` it needs, and `jig.stackable.tech/manifest` with the file the object came from.

That is also why an `image` dimension contributes its *version*: the custom image is a registry reference with `/` and `:` in it, which no label value may contain.

**A declared label wins.** A test that sets `app.kubernetes.io/managed-by` itself keeps its own value: the document is the specification and jig is only adding provenance.

**An assertion does not see jig's bookkeeping unless it asks for it.** `jig.stackable.tech/` labels and annotations, and `app.kubernetes.io/managed-by`, are stripped from the live object before matching, so `$jig/exact` on `metadata.labels` does not fail on the keys jig added.
A key the assertion declares is exempt and compared normally, which is what lets a test assert the `app.kubernetes.io/managed-by` value its operator sets.

## Templating

Manifest files are rendered with [Tera](https://keats.github.io/tera/docs/), then parsed.

| Variable | |
| --- | --- |
| `{{ namespace }}` | this combination's namespace |
| `{{ namespaces.<name> }}` | the namespace generated for an entry of the case's [`namespaces:`](#namespaces), `<namespace>-<name>`. A name the case does not declare is a render error |
| `{{ consts.<key> }}` | from `jig.yaml` and the scenario's own `consts:` |
| `{{ dimensions.<key> }}` | this combination's value. `.version` and `.custom_image` for an image dimension |
| `{{ facts.cluster.<key> }}` | detected properties of the cluster |
| `{{ vars.<name> }}` | this task's `vars:` bindings |
| `{{ operators.version }}` | the operator version the case's [`operators:`](#operators) installed, or its latest [`operators:` step](#operators-1) moved to, such as `0.0.0-dev`. `jig render` and `jig lint` show `<operators.version>` |
| `{{ release }}` | the SDP release `jig run --release` names, such as `26.11`. Without the flag it is not set, so `{{ release }}` alone is a render error and `{{ release \| default(value="dev") }}` gives the value a run without the flag uses. `jig render` and `jig lint` run without it |
| `{{ test_dir }}` | absolute path to the test directory, for files shared between cases |
| `{{ env.<VAR> }}` | the environment jig runs in. An unset variable is a render error, falsy in an `{% if %}`, and `{{ env.VAR \| default(value='x') }}` supplies a fallback |

Reading a dimension, const or cluster fact that does not exist is a render error, in an `if:` and in any `{{ }}` or `{% %}` tag, and the error names the closest declared name.
A read followed by `| default(...)` or tested with `is defined` or `is not defined` says the name may be missing, so it is not an error, and neither is anything inside `{% raw %}`.
A dimension `jig.yaml` declares counts in every case, even one that does not list it, so a file several cases share can test `{% if dimensions.use_tls %}` or read `dimensions.realm | default(value="CLUSTER.LOCAL")` and get false or the default where the case leaves it out.
A const that only some cases declare cannot be read that way.

A const, dimension or `vars:` name takes letters, digits and underscores, and does not start with a digit, because the templates read it as `consts.<name>`, `dimensions.<name>` or `vars.<name>`.
Tera reads `consts.coordinator-heap` as `consts.coordinator` minus `heap`, so a hyphenated name is an error when the file is loaded, and the error names the underscore form.

A `{% for key, value in ... %}` loop over a map runs in the order the map is written in the template or the YAML file it came from, and over `consts`, `dimensions`, `vars` and `env` themselves in key order, so a rendered manifest is the same on every run.

Scenario files are parsed as YAML **before** templating, the opposite way round from manifests.
Each step's strings are rendered individually, so a template only works where it sits inside a value:

```yaml
# Fine. The template is a value.
- run: >
    kubectl -n {{ namespace }} get pods

# A YAML parse error. The template is structure.
{% if facts.cluster.openshift %}
- run: oc adm policy ...
{% endif %}
```

Interpolation (`{{ ... }}`) and control flow (`{% ... %}`) both work inside a single value, so an argument can pick between two URLs:

```yaml
args:
  - "{% if dimensions.use_tls %}https://opa:8443{% else %}http://opa:8081{% endif %}/metrics"
```

Control flow cannot produce YAML structure, such as a step or a task.
To include a task or not, use its `if:`.

## Cluster facts

A dimension is something a run varies.
A fact is something it finds.
A run cannot choose to be on OpenShift, so that is a fact.

| Fact | Detected from |
| --- | --- |
| `openshift` | an `*.openshift.io` API group |

Read as `{{ facts.cluster.openshift }}`, most often in a task's `if:`.
Detected values are printed in the startup block.

`--fact openshift=true` overrides one, which is how the OpenShift path gets exercised without an OpenShift cluster.
The startup line says which of the two happened.
An unknown name is an error, not a silently inert flag: `--fact openshfit=true` reports `unknown fact 'openshfit' (jig knows: openshift)`.

## Command line

`--config` defaults to `<test-directory>/jig.yaml`.
Without `--test-directory`, jig uses the first of `.`, `tests` and `tests/jig` that has a `jig.yaml`, relative to the directory it is run in, and refuses the command when none has one.
So `jig run --all` needs no flags in an operator repository, whose suite is in `tests/jig`, and none inside the test directory itself.
Without `--config`, a test directory with no `jig.yaml` is refused before anything is read: one that holds test directories is refused with their paths, and a case directory with the `--test-directory` and `--case` that run it.

`jig --version` takes no subcommand and prints the version a bug report needs.

### One cluster for the whole run

`jig run` and `jig cleanup` read the kubeconfig once, when they start: the files `KUBECONFIG` lists, or `~/.kube/config`, at its current context or the one `--context <name>` names.
The API client and every command the run starts use that context until jig exits, so `kubectl config use-context` in another terminal, or a `k3d cluster create` that switches the current context, does not move a run that is going.

Every command jig starts, `run:`, `check:`, `helm:` and the stackablectl of [`operators:`](#operators-the-sdp-operators-the-suite-needs), gets `KUBECONFIG` pointing at a copy of the kubeconfig cut down to that one context, its cluster and its user, with the certificate and key files it names read into the copy.
A `tokenFile` stays a path, and an exec plugin is copied as it is, which needs nothing written back, since kubectl caches its tokens elsewhere.
The deprecated `auth-provider` is copied too, and a token it refreshes is written to the copy, not to the kubeconfig jig read.
A step sees only the run's one context: `kubectl --context <other>` fails, `kubectl config get-contexts` lists that one, and anything a step writes into its kubeconfig, such as the context a `k3d cluster create` inside a step adds, goes to the copy and is gone when jig exits.
The copy is `jig-kubeconfig-<random>` in `$TMPDIR` (`/tmp` when unset), created readable only by the user, and removed when jig exits.
A jig killed with SIGKILL leaves it, with the credential it holds.
A step with [`as:`](#as-run-a-step-as-a-serviceaccount) gets its own kubeconfig instead.
Without a kubeconfig, jig uses the in-cluster configuration and commands inherit the environment.

Creating a k3d or kind cluster switches the kubeconfig's current context, which moves every later command on the machine that does not pin one, a jig run started afterwards included.
On a machine shared with other work, give a cluster its own kubeconfig file, such as `k3d kubeconfig get <name> > <file>` read with `KUBECONFIG=<file>`, or pass `--context`, rather than `kubectl config use-context`.

The [startup block](#the-startup-block) names the context and the API server it points at.
A context the kubeconfig does not have is refused with exit code 2, naming the contexts it has.

A proxy is taken from the cluster's `proxy-url` in the kubeconfig, else from `HTTPS_PROXY` or `https_proxy`.
`http://` and `socks5://` both work.
jig does not read `NO_PROXY`, so with `HTTPS_PROXY` set a local cluster is reached through the proxy as well.
For a local cluster, unset it for the jig process.

### `jig run`

A plain `jig run` runs each case once, at its default combination, the one [`jig list cases --expanded`](#jig-list-cases) marks `(default)`.
`--all` or an explicit `--preset` runs the matrix.
See [How a run is put together](#how-a-run-is-put-together).

| Flag | Default | |
| --- | --- | --- |
| `--case <name>` | all cases | run only this case. Repeatable, to run several in one run, in the suite's order whatever the order of the flags. Each runs its default combination unless `--all` or an explicit `--preset` is given, as it would alone. Every unknown name is refused in one error, and so is a name given twice. Refused with a preset that has `cases:` |
| `--all` | | run every dimension combination |
| `--preset <name>` | `default_preset` | pin dimensions and narrow cases. Given explicitly, implies `--all` for what it does not pin |
| `--set <pairs>` | | pin dimensions, repeatable *and* comma-separated, so a whole combination from `list cases --expanded` pastes at once. One value per dimension. `last` is understood. A name that is not a dimension replaces a const, see [Replacing a const for one run](#replacing-a-const-for-one-run) |
| `--add <dim>=<value>` | | add a value `jig.yaml` does not declare to the dimension's values, see [Testing a value the suite does not declare](#testing-a-value-the-suite-does-not-declare) |
| `--image <dim>=[<version>=]<image>` | | give a `type: image` dimension a custom image, for every version or for one. Same section |
| `--context <name>` | the current context | the kubeconfig context to run against, see [One cluster for the whole run](#one-cluster-for-the-whole-run) |
| `--fact <k>=<v>` | | override a detected cluster fact, repeatable |
| `--operator <name>=<version>` | | install this version of an operator `jig.yaml`'s [`operators:`](#operators-the-sdp-operators-the-suite-needs) lists, rather than the one it names, repeatable |
| `--skip-operator <name>` | | leave an operator `jig.yaml`'s `operators:` lists to whatever the cluster runs, repeatable |
| `--skip-release` | off | install none of `jig.yaml`'s `operators:` |
| `--release <sdp-release>` | | install `jig.yaml`'s `operators:` at the versions this SDP release names, such as `26.11`, rather than those `jig.yaml` gives. `--operator` still replaces one. Templates read it as [`{{ release }}`](#templating), and the reproduce command repeats it |
| `--shard <i>/<n>` | | run only the i-th of n parts of the run, to spread it over n clusters, see [Splitting a run over several clusters](operations.md#splitting-a-run-over-several-clusters) |
| `--parallel <n>` | `1` | combinations of one case to run at once, at least 1 |
| `--fail-fast` | off | stop at the first failed combination: it runs no further task, and no further combination or case starts. Combinations already running under `--parallel` finish. Each combination not started is `skipped` with the reason `fail-fast` in the counts and every report, and in the closing list of a plain run. The live view says `fail-fast: jig did not start <n> cases` instead, since its closing list has only the failed rows |
| `--pause-on-failure` | off | before a failed combination's teardown, print its namespaces and how to inspect them, and wait for Enter or Ctrl+C. Needs a terminal and `--parallel 1`, see [Pausing at a failure](#pausing-at-a-failure) |
| `--repeat <n>` | `1` | run each selected combination n times, each in its own namespace, from 1 to 100, see [Measuring a flaky failure](#measuring-a-flaky-failure) |
| `--timeout <dur>` | `5m` | default task deadline |
| `--poll-interval <dur>` | `5s` | how often an assertion is re-checked |
| `--max-timeout <dur>` | | cap *every* task deadline, including one a case declares. For checking that something fails at all |
| `--cleanup <when>` | `on-success` | `always`, `on-success`, `never` |
| `--cleanup-timeout <dur>` | `10m` | for the ordered teardown, including waiting for the namespace |
| `--progress <mode>` | `auto` | `auto` is a live block when stdout is a terminal and one line per event otherwise. `plain` is always one line per event. Without the block, `--all` and `--preset` head each case with `=== <case> ===` |
| `--color <when>` | `auto` | `auto` respects `NO_COLOR`. `always`, `never` |
| `--verbose` | off | keep output from passing tasks in the failure report |
| `--report-json <path>` | | machine-readable results, written to a file so it cannot interleave with live output. Each step's start and duration are in it, see [How long each step took](operations.md#how-long-each-step-took) |
| `--report-junit <path>` | | the results as JUnit XML, for a CI system's test view, see [JUnit XML](operations.md#junit-xml) |
| `--report-markdown <path>` | | the results as GitHub-flavoured Markdown, to post on a pull request or an issue, see [Markdown for a pull request](operations.md#markdown-for-a-pull-request) |
| `--dump-dir <path>` | | write a failed combination's objects, events and container logs here before teardown, see [Saving a failed namespace](operations.md#saving-a-failed-namespace) |
| `--dump-on <when>` | `failure` | `failure`, `always`: which combinations `--dump-dir` saves. `always` saves passed ones too, and needs `--dump-dir` |
| `--otlp [url]` | off | export OpenTelemetry spans. No value means use `OTEL_EXPORTER_OTLP_ENDPOINT` |
| `--no-assertions` | off | demo mode: apply everything, assert nothing |
| `--config <path>` | `<test-directory>/jig.yaml` | |
| `--test-directory <path>` | the first of `.`, `tests` and `tests/jig` with a `jig.yaml` | |

The `reproduce` command in the failure report, in `--report-json`, `--report-junit` and `--report-markdown` carries `--test-directory` and `--config` when they were given, so it runs from the directory jig was run in, and every `--fact` the run was given.
It has `--max-timeout`, in whole seconds, when the run was given one, because a rerun of a deliberately broken assertion would otherwise wait out its full deadline.
A test directory jig found by searching is left out, because the same search from the same directory finds it again.
The `jig.stackable.tech/reproduce` annotation holds only the `--set`, `--add`, `--image`, `--fact` and `--max-timeout` flags.
Neither the directory nor the config is recorded on the object.

`--timeout` is only the *default*, so a task with `timeout: 20m` in the file ignores it, which is right, since the case knows how long its product takes.
`--max-timeout` is the other thing: a ceiling over all of them.
Use it when you have deliberately broken an assertion and want to know that it fails, without waiting out the full deadline to find out.

`--parallel` does not cross case boundaries.
A run of several cases finishes one before starting the next, so it only overlaps combinations within a case.

### Pausing at a failure

`--pause-on-failure` stops a combination in which a task failed before its teardown, so the namespace can be looked at as the failure left it, before teardown deletes it or restarts what the case changed:

```text
[  46.0s] Paused before teardown
  failed     check-metrics: Response to GET http://localhost:8080/metrics (in metrics-server): ...
  namespace  jig-smoke-1a2b3c4d0000
  inspect    kubectl -n jig-smoke-1a2b3c4d0000 get all,events
             kubectl -n jig-smoke-1a2b3c4d0000 describe pods
             kubectl -n jig-smoke-1a2b3c4d0000 logs <pod> --all-containers
paused: Enter deletes the namespaces and goes on. Ctrl+C keeps them and stops the run
```

The pause comes once every task of the combination has ended, after `--dump-dir` has written its state, so a task that did not depend on the failed one has run too, and no task deadline runs while jig waits.
Each failed task is listed with the first line of its error.
The full failure report follows after teardown as usual.
The case's own [`namespaces:`](#namespaces) are listed after the run's.

- Enter tears down as `--cleanup` says and goes on with the run.
  Under the default `on-success` that keeps a failed namespace anyway, so Enter only goes on.
  Under `always` it deletes it.
- Ctrl+C keeps the namespaces, as `--cleanup never` would, and stops the run like any other interrupt: the cases not reached are `skipped` as `interrupted`, the reports are written, and jig exits 130.
  The failure report names the kept namespaces.
- The end of the input, Ctrl+D, keeps the namespaces and goes on.

The live view leaves the screen for the prompt and comes back after it.

It needs a terminal on stdin, and is refused at startup without one, so a CI job given the flag fails at once rather than waiting for an Enter nobody can press.
It is refused with `--parallel` above 1 too, since the other combinations would run on, and fill the screen, while one waits.
A combination with no failed task never pauses.

- An operator an [`operator:`](#operator-stop-an-operator-for-part-of-a-task) step stopped is running again at the pause, since it is started when its task ends, failed or not.
  The namespace shows what the failure left, plus whatever that operator reconciled since.
  A cluster-wide operator left stopped for an inspection of unknown length would break every other user of the cluster.
- An [exclusive case](operations.md#an-exclusive-case)'s Lease keeps being renewed while jig waits, so a long pause does not hand the cluster to another run.
- Under `--fail-fast` no task starts after the first failure, so the pause comes right after it, and after Enter the rest of the run is skipped as `--fail-fast` says.

### Measuring a flaky failure

```bash
jig run --case logging --set zookeeper_version=3.9.5 --repeat 10 --parallel 3
```

`--repeat <n>` runs every combination the run selects n times, each attempt in its own namespace, and reports per combination how many of its attempts failed.
It does not change which combinations run: without `--all` or a preset it is still the one combination `--set` and the defaults resolve, run n times.
The attempts go into one queue with `--parallel` deciding how many run at once, every combination once before any runs a second time, so a run cut short has covered as many combinations as it could.
After the per-combination rows, the run prints one line per combination, those with a failed attempt first:

```text
  3 of 10 failed  zookeeper_version=3.9.5
```

Every attempt keeps its own outcome, namespace, failure report, `--dump-dir` directory and `reproduce` command, and the rows and failure headers name it as `…, attempt 2/10`.
Identical failures of several attempts are printed once, as with combinations.
The run exits 1 when any attempt failed.
A reproduce command runs one attempt and never has `--repeat`.

`--fail-fast` stops at the first failed attempt, which is the opposite of what measuring a flaky failure wants, so leave it off.
What `--report-json`, `--report-junit` and `--report-markdown` record for each attempt is in [A repeated run](operations.md#a-repeated-run).

What teardown deletes and keeps, how to delete what a run left behind, a namespace that will not delete and what Ctrl+C does are described in [Teardown and kept namespaces](operations.md#teardown-and-kept-namespaces).

### Testing a value the suite does not declare

```bash
jig run --all --add zookeeper_version=3.9.7
jig run --case znode --add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7
jig run --case znode --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev
jig run --all --image nifi_version=2.6.0=<image> --image nifi_version=2.9.0=<image> --image nifi_version=2.12.0=<image>
```

`--set` only selects a value `jig.yaml` declares, so a mistyped version is an error rather than a green run of the default.
`--add` is the flag for a value that is not declared: it adds the value to the dimension's values for this run, and does nothing else.
The value runs wherever the run expands the dimension, alongside the declared ones, so `--all --add zookeeper_version=3.9.7` runs every case that expands `zookeeper_version` on 3.9.7 as well.
To run only the added value, `--set` it too: `--add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7`.

A run in which no combination selects an added value is refused, because the flag would otherwise do nothing.
That covers a run without `--all` or an explicit `--preset`, which expands no dimension, and a matrix run where every case using the dimension has it narrowed to one value by a `--set`, the preset's `set:` or `others:`, or the case's own `last`.
`last` names the last value `jig.yaml` declares, never an added one, since the order of the command line says nothing about which version is newest.

`--add` is repeatable, also for one dimension.
An `--add` of a value the dimension already declares is refused, since it wants `--set`.
A bool dimension takes no `--add`, and neither does `last`.
On an `image` dimension the added value is a version with no custom image.

`--image <dim>=<image>` gives every version of a `type: image` dimension a custom image, replacing any the entry declares.
Because one image is one build of one version, a run that selects more than one version of the dimension is refused, whether one case expands it or two cases pick different versions.
Run one version with `--set`, or give each version its own image.

`--image <dim>=<version>=<image>` gives one version its image, and is repeated for the others.
A run that selects a version of the dimension with no image of its own is refused, naming the version and the cases selecting it, because that version would run its default image in a run that reads as a test of the build.
An image for a version no combination of the run selects is refused as selecting nothing.
The two forms do not mix for one dimension.
An image reference contains no `=`, so a second `=` always separates the version from the image, and the version has to be one the dimension declares or an `--add` gives it.

A build of a version the suite does not declare takes `--add` as well: `--add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7 --image zookeeper_version=<image>`, or `--image zookeeper_version=3.9.7=<image>` beside the images of the other versions.

An image reaches a case only through `dimensions.<name>.custom_image`, the selected version's.
A version a case takes from a const, such as the version an `upgrade` case starts on, cannot get one, and an image given for it alone selects nothing.

A run that would not use the image is refused, because it would pass on the default image of that version while saying it tested the custom one:

- `--image` on a dimension no selected case uses selects nothing.
- a selected case that uses the dimension but renders the same whether or not it has a custom image is refused by name.

For the second, jig renders each of the case's combinations twice, as `jig render` does, with the image and without it, and compares every manifest, patch, delete, `helm:` values file and command.
The comparison runs with undetected [cluster facts](#cluster-facts), so a template that reads `custom_image` only under a fact true on the cluster is refused too.
It counts every task whatever its `if:`, and a YAML comment as much as a field, so an image written only into a skipped task or a comment passes the check and is still not run.
An assertion on the pod's image is what proves the run used it.
A case writes the image wherever the product resource takes it, `spec.image.custom` for an SDP product.
A `patch:` that changes the version needs a second task for the image, because a template cannot leave the `custom:` key out and an empty value would be sent as an empty image: one task with `if: not dimensions.<name>.custom_image` patching `productVersion`, one with `if: dimensions.<name>.custom_image` patching both, and the next task needing both.

`--image` is repeatable, for different dimensions and, in the per-version form, for the versions of one.
Both flags are checked before anything is created: an undeclared dimension, an empty value, a value with whitespace or a comma, and `--image` on a dimension that is not `type: image` are errors.

These say which values came from the command line, so a green run is not read as coverage the suite has:

- the [startup block](#the-startup-block) prints an `added` or `custom image` line for each;
- every reproduce command, in the failure report, in `--report-json` and on the objects, carries the `--add` and `--image` flags it needs, the per-version form only for its own version;
- a `--report-json` combination running an added value has `added`, and one using a dimension given an `--image` has `images`, each mapping the dimension to the value or the image;
- the `jig.stackable.tech/dimensions` annotation marks the value, as in `zookeeper_version=3.9.7 (--add, --image oci.example.com/zk:pr-123)`;
- the failure report's header, the per-combination summary lines and the Markdown table mark a dimension given an `--image`, as in `zookeeper_version=3.9.5 (custom image)`;
- a JUnit test case names the image in its `<system-out>` and keeps its name unmarked, because CI systems key a test's history on the name.

Which build actually ran is a separate question, because a tag can move: `--report-json` has `pod_images`, the `imageID`s the namespace's containers ran.
[The images a combination ran](operations.md#the-images-a-combination-ran) says what it misses.

`--otlp` spans carry the dimension values without saying where they came from.

`jig render` takes both flags, and refuses an `--add` its combination does not select, as a plain run does.
`jig list` takes neither, since it takes no `--set` either and lists only what `jig.yaml` declares.

### Replacing a const for one run

```bash
jig run --case kerberos --set opa_version=1.16.2,zookeeper_version=3.9.5
```

A `--set` whose name is not a dimension replaces the const of that name for this run, whether `jig.yaml` or the case declares it.
Use it when a pinned version has no image on the cluster at hand, instead of editing the file.
Unlike a dimension, a const takes any value, since there is no list of values to check it against.

A case that does not declare the const runs unchanged, so one run can replace a const only some of its cases declare.
The run is refused when the name is neither a dimension nor a const that `jig.yaml` or one of the run's cases declares, because the flag would otherwise do nothing, so a misspelt name is an error.
Only a string const can be replaced: `--set` gives a string, and a template's `if` reads the string `false` as true.
A table, a bool or a number is refused, and so is `last`, since a const has one value.

A replaced const appears as a `const` line in the [startup block](#the-startup-block), as a `# const` line at the top of `jig render`'s output, in every reproduce command of a case that declares it, and as `consts` on each of that case's combinations in `--report-json`.

### `jig cleanup`

Removes what earlier runs left on the cluster: their namespaces and the cluster-scoped objects jig created, found by the labels it puts on both.

```bash
jig cleanup --run 4a4abc57 --dry-run   # list what run 4a4abc57 left
jig cleanup --run 4a4abc57             # remove it
jig cleanup --all --dry-run            # list everything jig created on the cluster
jig cleanup --all --yes                # remove it
```

| Flag | Default | |
| --- | --- | --- |
| `--run <id>` | | the run whose leftovers to remove. The id is in the [startup block](#the-startup-block) and on the last line of the run |
| `--all` | | everything labelled `app.kubernetes.io/managed-by=jig` |
| `--yes` | off | confirms `--all` |
| `--dry-run` | off | lists what would be removed and removes nothing |
| `--cleanup-timeout <dur>` | `10m` | how long to wait for the namespaces to go |
| `--context <name>` | the current context | the kubeconfig context to clean up, see [One cluster for the whole run](#one-cluster-for-the-whole-run) |
| `--color <when>` | `auto` | `auto` respects `NO_COLOR`. `always`, `never` |

One of `--run` and `--all` is required.
`--all` also removes the namespaces of a run still going, on a shared cluster someone else's, so without `--dry-run` it is refused unless `--yes` is given.

First it starts every operator an [`operator:`](#operator-stop-an-operator-for-part-of-a-task) step of those runs left stopped, as [An operator a killed run left stopped](operations.md#an-operator-a-killed-run-left-stopped) describes.
The namespaces are torn down at the same time, each the way a run's teardown removes it, waiting up to `--cleanup-timeout` for them to go and naming what holds one that does not.
The cluster-scoped objects are deleted after the namespaces and not waited for.
They carry an ownerReference to their run's namespace and are mostly gone by then.
A labelled cluster-scoped object without that ownerReference is one a run applied under [`cluster_scoped.allow`](operations.md#cluster_scoped), such as an operator's CRD, which other runs use too: it is listed as `left` and not deleted.

The run's [Lease](operations.md#jig-cleanup-and-the-lease) in `kube-system` is deleted with them, and listed as `lease` under `--dry-run`.

It exits `1` when anything could not be removed, or when a cluster-scoped kind could not be listed and so may still hold something of the run's.

### `jig render`

```bash
jig render --case zk-smoke --test-directory tests/zookeeper
```

The cluster-free check on a case.
It renders the templates, then puts every manifest through the same parser `run` uses.
That catches a malformed assertion label, an `absent` assertion declaring fields, an unknown or broken `$jig/` directive, a manifest or helm values file that cannot be read, and a `program:` that does not exist.
It stops at the first bad file rather than collecting every error, since each rerun is instant.

It cannot tell you whether the fields you declared match a live object.
That needs a cluster.

Takes `--case` (required), `--set`, `--add`, `--image`, `--config`, `--test-directory`.

### `jig lint`

Everything checkable without a cluster, across every case, reported at once.

```bash
jig lint --test-directory tests/trino
```

```text
bad-needs
  error  task 'second' depends on 'first' which does not exist
jig.yaml, preset 'broken'
  error  selects case 'does-not-exist', which does not exist
missing-file
  error  task 'applies-nothing' applies 'not-here.yaml', which does not exist
jig.yaml
  warning  dimension 'never_used' is declared and used by no case
lazy-pattern
  warning  config.yaml, ConfigMap/demo: pattern '.*' matches any value, so the assertion only
           claims the field exists: declare nothing, or say what it must be

3 errors, 2 warnings across 4 cases
```

`render` stops at the first problem, which is right for a command whose output you are about to read.
This collects, because the question is whether the *suite* is sound before anyone spends a cluster run.
Errors come before warnings.

**Errors** mean the suite cannot work:

| |
| --- |
| a `needs:` naming a task nothing declares, or a cycle |
| a `manifests:`, `program:`, helm `values:` or `$jig/fromFile` file that is not there |
| a scenario using a dimension `jig.yaml` does not declare |
| a manifest that does not render, or does not survive the parser, including a `$jig/` directive written as a string |
| a manifest that renders to no document |
| a step string that does not render, such as a `run:` command, a `program:`'s `args:` or a helm `values:` file |
| an assertion declaring a namespace other than one of the case's, `{{ namespace }}` or `{{ namespaces.<name> }}` |
| a const, dimension or `vars:` name a template cannot read, such as `coordinator-heap` |
| a `jig.yaml` that does not load, reported alone, since no case can be checked without it |
| a preset selecting a case that does not exist, or pinning a dimension that is not declared or to a value it does not have, or an `others:` value a dimension of a case it runs does not have |
| a `default_preset` naming a preset that is not declared |
| a case name longer than 46 characters, which makes its namespace longer than Kubernetes allows |
| a [`namespaces:`](#namespaces) entry that makes its namespace longer than 63 characters with this case name, `jig-<case>-<12 characters>-<name>` |

**Warnings** mean it works and says less than it looks like:

| |
| --- |
| a dimension declared in `jig.yaml` and used by no case |
| a declared value of a dimension some case lists that neither `--all` nor any preset runs, such as one every such case leaves out by narrowing the dimension with `last`. Checked only once `jig.yaml` has no error and every case loads and expands, since the broken part may be what runs the value |
| a `$jig/regex` matching any value, which claims only that the field exists |
| a `$jig/regex` of `.+`, which `$jig/notEmpty` says directly |
| a [`log:`](#log-lines-in-a-containers-log) entry pattern of `.*` or `.+`, which matches any line |
| a `match` assertion declaring `metadata.generation`, `metadata.resourceVersion`, or an `observedGeneration` anywhere under `status` |
| an applied document declaring `status:`, which is [an assertion missing its label](#assertions) |
| a [count of 0](#none-left) under labels no earlier assertion found objects under, in the same task or a task it needs |
| a `rejected:` without `control:`, on an [`http:` request](#control-the-same-request-has-to-get-through-first) or [a command](#control-on-a-command-the-same-command-has-to-succeed-first), other than `rejected: forbidden` under `as:` |

Warnings do not fail: a suite that works is not broken because one pattern is lazy.
`--deny-warnings` disagrees, which is usually what CI wants.

The cluster advances those counters on its own schedule: `generation` goes up whenever anything rewrites the spec, including a controller that restarts pods by annotating their template once a mounted ConfigMap or Secret settles.
A pinned value then passes or fails by timing.
Assert what the rewrite produced instead.
A value from the task's [`vars:`](#vars-read-a-value-from-the-live-cluster) is not reported: it is the counter as it was when the task started, so it claims that nothing has written the object since.
`uid`, `creationTimestamp` and `selfLink` are not reported, because a pinned value fails on every run, and neither is `managedFields`, which can be a deliberate claim about who wrote a field.

What it deliberately does **not** do is judge whether an assertion is *meaningful*.
The cases worth catching are not statically visible (a shell script that greps for a string, an assertion on a field that is always present) and proving an assertion can fail wants a mutation against a real cluster, which is not lint.
The visible slices are the pattern and counter checks above.

One limit worth knowing: with no cluster there are no [cluster facts](#cluster-facts), so a task or a namespace label conditioned on one takes its false branch.
That bounds what lint can see.
It is not a claim the branch is dead.

Each case is rendered under its dimensions' default values only, without `default_preset`, so a manifest or path that only another value reaches is not checked.

A `program:`, helm `values:` or `$jig/fromFile` path is rendered before it is checked, as the run renders it.
A task's `vars:` render as a placeholder naming the binding, as in `jig render`.
A path is not checked when it renders differently depending on the cluster facts, the namespace or a task's `vars:`, or does not render at all, as with an environment variable lint's process does not have.
The run reports what it resolves to.

Takes `--deny-warnings`, `--color`, `--config`, `--test-directory`.

### `jig list cases`

```bash
jig list cases --test-directory tests/trino --expanded
```

```text
To run one combination, paste its line after --set:
  jig run --test-directory tests/trino --case cluster-operation --set trino_version=483

logging (3 combinations)
  trino_version=477
  trino_version=481
  trino_version=483  (default)
tls (6 combinations)
  client_security=none,trino_version=483,use_internal_tls=true
  ...

7 cases, 19 combinations
```

`--expanded` is how you find out what a case costs before paying for it, and whether a case's `last` or a preset narrowed anything.
`(default)` marks the combination a plain `jig run` picks.

Each combination is printed as **exactly one `--set` value**: comma-separated `name=value` pairs, no spaces, so a line pastes after `--set` with nothing to transform and no shell quoting.
The example in the hint is the *default* combination, which is the only place the defaults appear as flags rather than as a marker in a list.
Without `--expanded` the listing is case names and the same hint, one level simpler.

Takes `--case`, `--expanded`, `--preset`, `--config`, `--test-directory`.

### `jig list dimensions`

What the suite varies, before you go looking for a case that varies it.

```bash
jig list dimensions --test-directory tests/zookeeper
```

```text
use_client_auth_tls
    true
    false  (default)
  used by  zk-smoke
use_server_tls
    true
    false  (default)
  used by  zk-smoke
zookeeper_version
    3.9.5  (default)
    3.9.6
  used by  cluster-operation, delete-rolegroup, logging, zk-smoke, znode

3 dimensions
```

`used by` is read from each case's own `dimensions:` list, so a dimension declared in `jig.yaml` and used by **no case** says so, which is the only way to notice one that has gone stale.
An `image` dimension shows its custom image beside the version when it has one.

Takes `--config`, `--test-directory`.

### `jig describe`

The suite as one JSON document, for a tool that offers its options and builds `jig run` command lines from them, such as a form that starts a run.

```bash
jig describe --test-directory tests/zookeeper
```

It reads only `jig.yaml` and each case's scenario file under the test directory, renders no template, runs no command, reads no manifest or `$jig/fromFile` file, opens no network connection, and nothing in the environment changes what it prints.
So it can be run on a branch or a pull request nobody has reviewed.
It refuses, with exit code 2 and nothing on stdout:

- a scenario file or the default `jig.yaml` that resolves outside the test directory, as a symbolic link can;
- a file larger than 1 MiB;
- a case with more than 10000 combinations under `--all`, counted from the values of its dimensions before any is built;
- a suite with more than 20000 combinations under `--all` in all its cases, counted the same way;
- YAML whose aliases expand past the parser's limit.

A `--config` file is read wherever it is, without the containment check, so a caller running describe on a suite it does not trust must not take that path from the suite.

The document has these fields:

- **`schema`**: the version of this shape. It rises when a field is removed or changes meaning, and not when one is added.
- **`jig_version`**, **`test_directory`**.
- **`operators`**: `jig.yaml`'s [`operators:`](#operators-the-sdp-operators-the-suite-needs), each a `name` and `version`.
- **`dimensions`**: each a `name`, a `type` (`image`, `bool` or `plain`), its `values` in declared order, which is the order `last` counts in, its `default`, the `custom_images` an `image` dimension declares by version, and the cases it is `used_by`.
- **`presets`**: each a `name`, the dimensions it `set`s, its `others`, and its `cases`, with **`default_preset`** beside them.
- **`consts`**: the names of `jig.yaml`'s consts, which `--set <name>=<value>` replaces for one run.
  Their values are left out, since a const may hold a credential a fixture needs.
- **`cases`**: each a `name`, its `dimensions` with any `selector` such as `last`, whether it is `exclusive`, its own `consts` by name, and its `combinations`:
  - `plain`, `all` and `presets` say how many combinations a plain `jig run`, `--all` and each `--preset` run;
  - `default_combination` is the one a plain run picks, `""` for a case without dimensions and `null` when a plain run does not run the case;
  - `all_combinations` lists every combination `--all` runs.

  Each combination is the exact value `--set` takes to select it, as [`jig list cases --expanded`](#jig-list-cases) prints it, except that a case without dimensions has `""` where the listing shows `(no dimensions)`.
- **`run_flags`**: every `jig run` flag, read from its definition: `long`, `value_name` (`null` for a switch), whether it is `repeatable`, its `default`, its `possible_values`, its `help` and the `heading` `jig run --help` groups it under.

Takes `--config`, `--test-directory`.

### `jig docs`

This reference and [the operations page](operations.md), as built into the binary, so they describe the jig that runs rather than the one in a checkout.

```bash
jig docs                    # the ## and ### headings of both pages
jig docs reference          # a whole page: reference or operations
jig docs upgrade test       # every section whose heading contains both words, in any order
```

A search matches a heading that contains every word, in any order and ignoring case, and prints each such section down to the next heading of the same or a higher level, headed by where it sits, such as `[reference > Writing an upgrade test]`.
Without words, as with `jig docs " "`, it prints the index.
A section inside another match is printed once, as part of it.
Words no heading contains exit with code 2 and list the headings that share the most words with them.
Links stay as they are in the Markdown, relative to `docs/` in the jig repository.
A link's text names the heading it points to, so `jig docs <words from the link text>` opens it, as `jig docs exit codes` opens what [Exit codes](operations.md#exit-codes) links to.

### Exit codes

`0` is a pass, `1` a red result, `2` a run that refused to start, `3` a run the environment stopped and `130` an interrupt.
What each covers is in [Exit codes](operations.md#exit-codes).

## Reading the output

### The startup block

What the run decided before it started:

```text
cluster        k3d-jig (https://0.0.0.0:37967/)
run            jig.stackable.tech/run=4a4abc57
cluster facts  openshift=false (detected)
operator       zookeeper-operator  oci.stackable.tech/sdp/zookeeper-operator:26.7.0 (sha256:51d2b4f64be6), version 26.7.0
directory      tests/jig (found jig.yaml)
plan           6 cases, 13 combinations
```

An `operator` line names what serves each CRD the run applies: the image its pod runs, the digest it resolved to, and the `git_version` it logged when it started.
`not running in the cluster` means no pod is behind the operator's Service, which is how an operator run from a local build looks, so the line never reports a scaled-down image as the one that ran.
When the Service itself does not exist, as for the CRDs a removed operator left behind on the cluster, the line says `Service <namespace>/<name> does not exist` in place of `no pod behind Service`.
How operators are found, and what is recorded in `--report-json`, is in [The operators a run used](operations.md#the-operators-a-run-used).

`directory` is the test directory, marked `(found jig.yaml)` when jig searched for it rather than being given `--test-directory`.

`run` is the label selector for everything the run creates, which is how to [delete what it left behind](operations.md#teardown-and-kept-namespaces).

`plan` is what the run is about to do, after `--case`, `--set`, `--preset` and each case's own `last` have been applied.
It appears even when it says `1 case, 1 combination`, because the question it answers is whether your narrowing did what you meant.
Under `--shard` it counts this shard's part, and a `shard` line says which part of how much: `shard          2/4 of 7 cases, 43 combinations`.

An `added` line appears for each `--add` and a `custom image` line for each `--image`, since a value the suite does not declare is a run of something the suite does not cover.
A `const` line appears for each const a `--set` replaced, for the same reason.

`preset`, `assertions` and `cleanup` lines appear only when they are not the default, since those three change what a green run means.
Cluster identity is unconditional and first, being the one that makes a run destructive in the wrong place.

After the startup block the run is refused if it applies a kind the cluster does not serve, as described in [A kind the cluster does not serve](operations.md#a-kind-the-cluster-does-not-serve).
A `warning:` line follows for each applied document that declares `status:`, once per document whatever the number of combinations, as [Assertions](#assertions) describes.

### While an assertion is still waiting

An assertion polls until it matches or its task deadline passes.
While it waits, jig prints what is wrong rather than only what it is waiting for:

```text
[   0.0s] [never-ready] assert StatefulSet/doomed
[   0.0s] [never-ready]   not yet: StatefulSet/doomed: status.readyReplicas is <missing>, expected 1
```

Nothing has failed at that point: the assertion may still come true.
The line is repeated only when the reason *changes*, so a value converging shows as progress (`<missing>`, then `1, expected 2`) and a stuck one says itself once.

In the live view the same text replaces `waiting for StatefulSet/…` on the step, since the resource being waited on is already the step's label.

This does not shorten the wait.
An assertion that can never pass still runs to its task deadline (jig cannot know a mismatch is final, because an object often sits unchanged for minutes while something converges behind it, a pod pulling an image being the common case.)

### When an assertion stops before its deadline

Two things end the wait early.
The first is a pod in the run's namespace whose container, init or main, has been in `ErrImagePull` or `ImagePullBackOff` for 45 seconds with the registry answering that the image does not exist (`not found` or `NotFound` from containerd, `manifest unknown` from CRI-O).
The assertion is checked once more, and if it still does not match it fails with the same diff and diagnostics as at the deadline, under a first line saying so:

```text
[  50.8s] [install] assert StatefulSet/missing FAILED
      stopped 4m 09s before the deadline: Pod/missing-0 (main) has failed for 45s to pull an image its registry does not have
      Assertion failed: StatefulSet/missing  (- actual, + expected)
        status:
          -   readyReplicas: <missing>
          +   readyReplicas: 1
      pods that are not ready:
        Pod/missing-0 (main) ImagePullBackOff: Back-off pulling image "oci.stackable.tech/sdp/zookeeper:9.9.9-does-not-exist": ErrImagePull: rpc error: code = NotFound desc = …: not found
```

The 45 seconds start when jig first sees the failure, and start over whenever the container is seen in any other state, so the kubelet's two retries in that time have to fail the same way.
The pod does not have to be one the assertion is about: any pod in the namespace with an image that does not exist ends the wait.
The remaining assertions of the same file are then checked once each rather than waited for.

Every other pod trouble waits for the deadline, because it can clear before it: a crash loop, a refused credential, a rate limit, an unresolvable registry host or a dropped connection.

The second is a Job in the run's namespace that fails while a `manifests:` or `check:` step waits, which ends the wait with no grace period: its `Failed` condition is final, set once the Job has reached its `backoffLimit` or `activeDeadlineSeconds`, and the Job starts no pod after it.
A failed pod the Job retries sets no condition and stops nothing, so a Job that succeeds on a later attempt is waited for.
The first line names the Job and the condition's reason and message:

```text
stopped 9m 51s before the deadline: Job/client has failed: BackoffLimitExceeded: Job has reached the specified backoff limit
```

The Job does not have to be one the step is about.
A Job that had already failed when the step began counts only for an assertion that names it, such as `kind: Job` with `name: client` expecting `succeeded: 1`, which then stops at its first look rather than its deadline.
Any other Job failed before does not count, so a test can make one fail on purpose and go on waiting for something else, and neither does one a `check:` waits for, since jig cannot tell which Job a command is about.
An assertion is checked once more, so one waiting for the failure itself still matches.
A Job that an assertion of the same file names and matches as it is once failed ends no wait in that file, so a step claiming a Job fails can wait in the same file for what the failure should lead to, such as an application's phase:

```yaml
apiVersion: batch/v1
kind: Job
metadata:
  name: spark-pi-submit-fails
  labels: {jig.stackable.tech/assertion: match}
status:
  conditions[type=Failed]: {status: "True"}
---
apiVersion: spark.stackable.tech/v1alpha1
kind: SparkApplication
metadata:
  name: spark-pi-submit-fails
  labels: {jig.stackable.tech/assertion: match}
status:
  phase: Failed
```

The order of the two does not matter.
An assertion naming the Job that does not match it failed, such as one expecting `succeeded: 1`, leaves the early stop as it is, and so does an `all` assertion on Jobs, which names none.
A `check:` attempt running when the Job fails is not cut short, since it may be waiting for exactly that.
The check stops after the next attempt that fails, with that attempt's error and output.

### What a failure says about the cluster

A failed assertion, `check:`, `run:` or `helm:`, and a `delete:` whose objects did not come back within `recreated:`, append two things, and only when there is something to say.
These are the failures that waited on something running in the namespace: a chart's hooks run there, and so do the replicas a controller recreates.
A manifest that fails to apply, a failed `patch:` and a `delete:` that fails before its `recreated:` wait append nothing: the API server or an operator's webhook outside the namespace refused it, or the target matched nothing, and its error already says which.
So does a `helm:` that could not reach its chart repository, which [stops the run](operations.md#a-failure-that-is-not-the-tests) instead.
Each of the two reads below waits at most 10 seconds, so an API server that stopped answering says so in the section rather than holding up the failure.

- **`pods that are not ready`**, read off each pod's `containerStatuses`.
  Current state, so it cannot go stale.
  That matters because the kubelet backs an image pull off to five minutes, and a pod stuck for ten has no recent events at all.
  A pod the scheduler could not place has no container statuses, so its line carries the scheduler's verdict instead, such as `Unschedulable: 0/4 nodes are available: 3 Insufficient cpu…`, cut to 200 characters.
  A container that is running again after a crash and is not ready is listed as well, as `Running: not ready, restarted 4 times (last: Error, exit code 1)`, because a crash loop spends part of every round running and a deadline can fall there.
  One that is ready again is left out, however often it restarted.
  A container that exited 0 shows as `Completed` and is left out, unless it is started again, which makes the exit a crash: a main container of a pod with `restartPolicy: Always`, or a native sidecar (an init container with `restartPolicy: Always`) in any pod.
  An exit 0 after the pod's delete request is the exception, because deleting a pod stops every container and that exit is the shutdown.
  One from before the request is still listed.
  A container that has stopped gets the last 10 lines of the log that says why under its line: the previous instance's while it waits in `CrashLoopBackOff` or runs again, its own once it has exited.
  Lines of `bash -x` trace, those starting with `+` and a space, are left out of the 10 unless the log has nothing else, because a wrapper script traces its own exit after the product has said why it stopped.
  Init containers included, for at most three containers per failure, crash loops first, each line sanitized and cut to 160 characters.
  A log the kubelet has already discarded, or that cannot be read, leaves the pod's line on its own.
  A log line that differs between combinations, such as a timestamp, keeps them from counting as the [same failure](#when-a-task-fails).
- **`what the cluster reported`**: Warning events that last occurred within the past 60 seconds and no earlier than five seconds before the failed step started, or before the delete for a `delete:`, for anything the pod list does not already cover.
  A complaint repeated on every reconcile stays, however long ago it first appeared.
  An operator refusing to reconcile creates no pod, so its complaint has nothing else to point at.

Older events are dropped, and so are events about a pod already listed above.
So is an event about a pod that is Ready and last occurred before the pod's `Ready` condition turned true, because the pod has recovered from it.
A pod restarted during a step otherwise reports its startup readiness-probe failures as the cause.
An assertion fails at its deadline, [missing images](#when-an-assertion-stops-before-its-deadline) aside, so by then a namespace that came up normally carries minutes-old startup warnings, which say nothing about a field mismatch on a healthy object.
A `run:` command fails the moment it exits, so its last 60 seconds can reach back into the install before it, whose readiness warnings are not its cause once every pod is ready.
A converged namespace with a wrong value in it adds nothing here: the diff is the whole story.

Diagnostics are attached to the first failure in a file only.
They describe the namespace, not an assertion.

```text
pods that are not ready:
  Pod/crashing-0 (main) CrashLoopBackOff: back-off 40s restarting failed container=main pod=crashing-0_…
    previous log:
      starting at 23:22:42
      cannot open /config/server.properties
```

With more than 10 lines the heading says `previous log, last 10 lines:`.

### When a task fails

The log prints a failure as it happens: the failed assertion's diff or the failed command's output under the step's `FAILED` line, then a `FAILED:` line for the task with its reason.
A failed command's reason and [what the cluster reported](#what-a-failure-says-about-the-cluster) are on the task's line only, and a failed assertion's diff carries what the cluster reported.

The failure report follows each case, after teardown, and carries the same failure in full for whoever reads it without scrolling back: the task list, each failed task with its reason, then the commands, their output and the assertion diffs, then the namespace and the `reproduce` command.
A failed assertion's reason keeps only its first line there, such as `2 assertions in drifted-config.yaml never matched`, since the diffs under it name each assertion.
In the live view a run of one combination leaves its task list out of the report, because the record of the live block just above it lists the same tasks.
A combination that failed exactly as an earlier one of its case, its namespace aside, gets `same failure as [1/8]` in place of its task list and failure, and keeps its namespace and `reproduce` lines.

### The end of a run

After the failure report of each case, a run of more than one combination lists every combination, then counts them, then gives the run's id:

```text
  FAILED   15.2s  [1/2] variant=a
                  task 'check': ConfigMap/demo-config: data.variant is a, expected b
                  reproduce  jig run --case some-fail --test-directory examples/failing/tests --set variant=a
  PASSED    0.0s  [2/2] variant=b

  1 passed, 1 failed, 0 skipped of 2 combinations

  run  27749a9f
```

Failed and errored combinations come first, each with the first line of why every failed task failed and the command that runs that combination alone, and the rest follow in the order the run planned them.
A row names its case when the run has several, and its `[i/n]` when its case has more than one combination.
A failed row whose report says `same failure as [1/8]` says the same in place of its reasons and its `reproduce` command, since rerunning the first of them reproduces the failure.
A row's duration is the test's, the same as on the combination's `Scenario FAILED (15.2s)` line, and leaves out teardown, which the log shows as `Cleanup done (11.5s)`.
The live view lists only the failed rows, since the record it leaves of each case already shows every combination with its outcome and duration.
The counts are of combinations, across every case of the run.
A run of one combination has no list, and its count line carries the test's duration and, when teardown ran, how long it took: `0 passed, 1 failed, 0 skipped of 1 combination (15.1s, cleanup 11.5s)`.
An interrupted run prints both after its teardown, with every combination it abandoned or did not start as skipped, and the live view lists every row.
See [Interrupting a run](operations.md#interrupting-a-run).

### In CI

- A run stops on [a failure that is not the test's](operations.md#a-failure-that-is-not-the-tests), such as a cluster that does not answer, rather than failing every combination still to run.
- `--dump-dir` saves a failed namespace's objects, events and logs for CI to upload, and with `--dump-on always` a passed one's too.
  See [Saving a failed namespace](operations.md#saving-a-failed-namespace).
- `--report-junit` writes the run as JUnit XML.
  See [JUnit XML](operations.md#junit-xml).
- `--report-markdown` writes the run as a comment for a pull request.
  See [Markdown for a pull request](operations.md#markdown-for-a-pull-request).
- `--otlp` exports the run as OpenTelemetry spans.
  See [Traces / OpenTelemetry](operations.md#traces--opentelemetry).

### Seeing the failure output without breaking something

These cases fail on purpose, in 15-45s, `missing-image` in about 50s: except `shared-name` and `missing-crd`, which are refused at startup before anything runs.
They need a cluster but no CRDs, and they live outside `tests/` so a normal run never picks them up.
`unreachable-repo` and `failing-hook` also need `helm`.

```bash
jig run --case broken      --test-directory examples/failing/tests   # report, skips, output
jig run --case exact-drift --test-directory examples/failing/tests   # $jig/exact, two failures
jig run --case regex-drift --test-directory examples/failing/tests   # $jig/regex diff
jig run --case missing-text --test-directory examples/failing/tests  # $jig/contains on a long value
jig run --case stuck-pod   --test-directory examples/failing/tests   # cluster diagnostics
jig run --case missing-image --test-directory examples/failing/tests  # an image tag the registry does not have, stopped early
jig run --case unschedulable --test-directory examples/failing/tests  # a pod no node has room for
jig run --case crash-loop  --test-directory examples/failing/tests --dump-dir /tmp/jig-dump  # a crash loop's log, and what --dump-dir keeps
jig run --case slow-crash  --test-directory examples/failing/tests   # a crash loop found running between two crashes
jig run --case wont-hold   --test-directory examples/failing/tests   # a remains: window
jig run --case not-recreated --test-directory examples/failing/tests  # a delete: whose object stays gone
jig run --case not-rejected --test-directory examples/failing/tests  # rejected: accepted, and refused for another reason
jig run --case not-refused --test-directory examples/failing/tests  # rejected: on commands, exiting 0 and failing for another reason
jig run --case not-forbidden --test-directory examples/failing/tests  # rejected: forbidden as a ServiceAccount the Role allows
jig run --case unwritable-status --test-directory examples/failing/tests  # subresource: status on a kind without one
jig run --case failed-control --test-directory examples/failing/tests  # control: on a command, failing once and until the deadline
jig run --case wrong-answer --test-directory examples/failing/tests  # http: a response that does not match, and rejected: answered and failing another way
jig run --case wrong-number --test-directory examples/failing/tests  # numeric matchers, and $jig/metric against a /metrics body
jig run --case wrong-log --test-directory examples/failing/tests  # log: a missing line, a forbidden line and a selector with no pod
jig run --case other-namespace --test-directory examples/failing/tests  # a program: in a pod of another of the case's namespaces, and one that is not there
jig run --case stale-value --test-directory examples/failing/tests  # bind: a carried value and a redacted secret in a failure, and an empty value
jig run --case failing-hook --test-directory examples/failing/tests  # a helm: whose post-install hook never succeeds, with its log
jig run --case cut-off     --test-directory examples/failing/tests   # a check: the deadline ends
jig run --case failed-script --test-directory examples/failing/tests --all  # a script's reason, in the error and the end-of-run table
jig run --case nothing-generated --test-directory examples/failing/tests  # $jig/notEmpty
jig run --case field-drift --test-directory examples/failing/tests  # $jig/sameAs and $jig/absent
jig run --case wrong-property --test-directory examples/failing/tests  # inside a parsed document
jig run --case wrong-element --test-directory examples/failing/tests  # a list element picked by a selector
jig run --case nested-drift --test-directory examples/failing/tests  # a declared mapping or list
jig run --case whole-list --test-directory examples/failing/tests  # a list longer or shorter than declared
jig run --case one-job-fails --test-directory examples/failing/tests  # an `all` assertion, one Job of two failing
jig run --case too-few-pods --test-directory examples/failing/tests  # an `all` assertion with a count, two pods of three
jig run --case left-over --test-directory examples/failing/tests  # a count of 0, with a terminating pod
jig run --case unsaid-event --test-directory examples/failing/tests  # an `any` Event assertion: no Event says it, and one says what none may
jig run --case waits-past-a-failed-job --test-directory examples/failing/tests  # a Job the step claims fails, and the wait that goes on past it
jig run --case line-endings --test-directory examples/failing/tests  # a file differing only in CRLF
jig run --case wrong-level --test-directory examples/failing/tests  # $jig/lines on a short line
jig run --case shared-name --test-directory examples/failing/tests  # the cluster-scoped name check
jig run --case missing-crd --test-directory examples/failing/tests  # a kind the cluster does not serve
jig run --case crowded --test-directory examples/failing/tests --all --parallel 6 --cleanup always  # 30 combinations
jig run --case some-fail   --test-directory examples/failing/tests --all --parallel 2
jig run --case unreachable-repo --test-directory examples/failing/tests --all  # a failure that stops the run
```

## Writing a test that can fail

A case is finished when each of these has an answer.

- **What still passes if the product is broken?** An assertion on fields the test applied itself, or on a field the operator always writes, passes against an operator that does nothing useful.
  Claim what the product does: a value the operator derived, an answer the product gives over [`http:`](#http-a-request-from-a-pod), a line it [logs](#log-lines-in-a-containers-log), a request it refuses.
  A test that checks only object shape tests the API server.
- **Which assertion tells each dimension's values apart?** For every dimension a case uses, name the assertion that fails when the value is ignored, such as a [`$jig/xml`](#jigxml-jigyaml-jigjson-assert-inside-an-embedded-document) claim on the rendered configuration for a TLS flag.
  A dimension no assertion distinguishes multiplies the run and tests nothing more.
- **Can the claim pass before the product acts?** An assertion that already holds passes on its first poll, before the operator has done anything.
  When the claim is that nothing changes, hold it with [`remains:`](#remains-the-claim-has-to-keep-being-true).
  Otherwise assert a value only the operator's reaction produces.
- **Does every refusal have a control?** A [`rejected:`](#rejected-the-request-has-to-be-refused-for-this-reason) shows that the request failed with that text, not that the product refused it: `rejected: connection refused` passes against any closed port.
  Give it a [`control:`](#control-on-a-command-the-same-command-has-to-succeed-first), the same request that has to succeed first.
  `jig lint` warns about one without.
- **Does every absence have a presence check?** An [`absent`](#assertions) assertion or a [count of 0](#none-left) passes when the name or the labels are wrong.
  Assert the object present under the same name or labels first, earlier in the task or in a task it `needs:`.
- **Has each new assertion failed once?** Break it, by changing the expected value or the step before it, run the case with [`--max-timeout 30s`](#jig-run) so it does not wait out its deadline, read the failure, and put it back.
  An assertion never seen failing may be unable to.

### Porting a kuttl test

Port what a kuttl test claims, not its files.
Its asserts often repeat what it applied, its waits are `sleep`, and its checks grep in shell, and each of those carries over as the same weak claim.

Every `run:` step is one of two things.
Either it is imperative by nature, such as exec into a pod or run a product's own script, or it stands in for a jig feature that is missing.
For the second kind, write down beside the step what the test wanted, and raise it in the jig repository with the test attached, rather than working around it in shell.

## Testing a demo or stack

A demo case installs the demo with stackablectl 1.5.0 or later, the way a customer does, and checks it with assertions written next to it.
The demo itself is not rewritten as jig YAML, so the case tests what customers run, including stackablectl and the demo and stack files.
`tests/demos/` holds the demo cases.

```yaml
tasks:
  - id: install
    timeout: 20m
    steps:
      - run: stackablectl demo install airflow-scheduled-job --no-cache --release {{ release | default(value="dev") }} --namespace {{ namespace }} --assume-yes

  - id: stacklets-ready
    needs: [install]
    timeout: 30m
    steps:
      - manifests: stacklets-assert.yaml

  - id: uninstall
    needs: [stacklets-ready]
    timeout: 15m
    steps:
      - run: stackablectl demo uninstall airflow-scheduled-job --no-cache --release {{ release | default(value="dev") }} --namespace {{ namespace }} --assume-yes
```

A stack works the same way with `stackablectl stack install` and `stackablectl stack uninstall`.

- **`--namespace {{ namespace }}`** puts the demo into the combination's namespace.
  A demo whose `supportedNamespaces` in `demos-v2.yaml` lists fixed namespaces, such as `argo-cd-git-ops`, cannot run in it.
- **`--assume-yes`**, so stackablectl never waits for an answer to a prompt.
- **`--no-cache`**, because stackablectl otherwise reads the demo and stack files from `~/.cache/stackablectl` for up to an hour, so a `dev` run tests an older `main`.
- **stackablectl 1.5.0 or later**, which the uninstall needs.
  An older one fails only at the uninstall, after the rest of the case, so `tests/demos/` checks `stackablectl --version` in a first `run:` step.
- **The install returns before anything is ready.** It applies the manifests and exits, so readiness is the assertions' job, with deadlines sized for image pulls.
- **The case cannot name what the demo creates**, or a name it lists goes stale when the demo changes, so it asserts with [`all`](#every-object-of-a-kind): every StatefulSet ready, every stacklet `Available`, and every Job succeeded that carries `stackable.tech/demo`, which stackablectl puts on the plain manifests it applies, but not on what it installs from a Helm chart or on a Job the demo's own workloads start.
- **A pinned replica count holds only where every object of the kind has it.** jig cannot compare `readyReplicas` with `replicas`, and a Helm chart in a stack may run a workload at 0 or at 2, as JupyterHub's does in `signal-processing`.
  A Deployment's `Available` condition holds whatever its count.
  A StatefulSet has no condition, so that case names the one it needs.
- **An object created after its `all` assertion passed goes unchecked.** A stacklet's `Available` condition covers the workloads its operator creates late, since the operator sets it only once they are ready.
- **One release picks both the operators and the demo files.** Passed to stackablectl as `--release`, `dev` installs the `0.0.0-dev` operators and reads the demo from `main` of stackabletech/demos, and `26.7` installs the 26.7 operators and reads it from `release-26.7`.
  The case reads it as [`{{ release }}`](#templating) with `dev` as the default, so `jig run --release 26.7` runs the released demo.
  A demo suite lists no `operators:` in its `jig.yaml`, so jig installs nothing itself and only checks that stackablectl knows the release.
  A dimension does not fit, because two releases cannot share a cluster.
- **The uninstall is a task, not teardown.** Customers run it too, so a failing uninstall fails the case.
  After a failure it does not run, and the demo and its operators stay on the cluster to be looked at.
  It took about seven minutes for `airflow-scheduled-job` on k3d, longer than the install, so size its deadline for that.
- **No `unserved_kinds:` is needed** for the kinds the operators register: an object applied after the install passes the startup check, because a `run:` step that may run first covers every kind.

To test a branch of stackabletech/demos, `--demo-file` and `--stack-file` take raw GitHub URLs of that branch's `demos/demos-v2.yaml` and `stacks/stacks-v2.yaml`.
They replace only the index: the manifests it names carry their own URLs, which point at `main` or a release branch until rewritten, as `.scripts/update_refs.sh` in that repository does for release branches.

A demo case needs a cluster of its own, because stackablectl installs the operators cluster-wide and its uninstall removes every Stackable CRD.
See [A demo case](operations.md#a-demo-case).

## Writing an upgrade test

An upgrade case installs the operators of one SDP release with stackablectl, creates objects at the edge of what that release accepts, upgrades the operators to the next release, and checks that the existing objects are still reconciled and that the same objects can still be created.
It follows the [upgrade guide](https://docs.stackable.tech/home/nightly/guides/upgrading-sdp/) on docs.stackable.tech, so it tests what customers do, including stackablectl.
`tests/upgrade/` holds the cases, and its `jig.yaml` holds the two releases as consts:

```yaml
consts:
  from_release: "26.11"
  to_release: dev
```

```yaml
exclusive: true

operators:
  release: "{{ consts.from_release }}"
  install: [commons, secret, listener, zookeeper]
  release_file: "{{ test_dir }}/releases.yaml"

tasks:
  - id: create-before-upgrade
    steps:
      - manifests: before-upgrade.yaml

  - id: upgrade
    needs: [create-before-upgrade]
    steps:
      - operators:
          release: "{{ consts.to_release }}"

  - id: create-after-upgrade
    needs: [upgrade]
    steps:
      - manifests: after-upgrade.yaml
```

- **`from_release` is the release before `to_release`**, because skipping a release is not supported.
  `--set from_release=26.3,to_release=26.7` replays an older step for every case.
  See [Replacing a const for one run](#replacing-a-const-for-one-run).
- **`dev` is not a published release.** `tests/upgrade/releases.yaml` defines it with the `0.0.0-dev` operators, and `release_file:` passes it to every stackablectl call, so `to_release: dev` and a published release take the same commands.
- **`stackablectl release upgrade` replaces every operator it finds installed**: it uninstalls them with Helm, replaces the CRDs from the release branch's `crds.yaml` where an operator still ships one, and installs the new versions.
  An operator that maintains its own CRDs replaces them when it starts.
  `install:` is therefore the only place a case names its operators.
- **The [`operators:` step](#operators-1) waits for the new operators**, and after it a Warning Event about a Stackable object fails the step's task and those that need it.
- **Assert what only the new operator writes.** No stacklet status says which operator build wrote it, and an upgrade changes no spec, so a condition the old operator set passes.
  The image suffix of the stacklet's pods is written by the operator on each reconcile: `image: {$jig/regex: '.*/zookeeper:[0-9.]+-stackable{{ operators.version }}'}`.
- **A step the release notes require by hand is a task with an `if:`**, such as `if: consts.to_release == "26.7"` for deleting the cluster-scoped `sparkapptemplates` CRD before that upgrade.
  A task skipped by its condition does not skip its dependents, so the upgrade runs either way.
- **The product version is one both releases ship**, because the guide moves every stacklet to one before replacing the operators.
  A case keeps a table keyed by `from_release`, such as `{{ consts.zookeeper_versions[consts.from_release] }}`, and needs a row for each new release.
- **Pause reconciliation around the upgrade** where the stacklet has `clusterOperation`, as the guide does, and assert it resumed: the upgraded operator restarts the stacklet only once it is resumed.
- **A limit the new release tightens shows only on a new object.** The operator validates the object after the API server has accepted it, so a rejected one exists without a status, and a running one is often left alone.
  Create the same objects again after the upgrade.
- **A claim the old release may already fail stays out of the upgrade's `needs:`**, so a failing task before the upgrade does not skip the checks after it.
- **The cluster runs a Kubernetes version both releases support.** 26.3 supports up to 1.35.
- **Teardown uninstalls the operators** after the namespace has gone, and deletes their CRDs, so the next case starts on an empty cluster.
  A failed case keeps them, and its run's Lease keeps every other run off the cluster until `jig cleanup --run <id>`.
  See [A failed case that installed operators](operations.md#a-failed-case-that-installed-operators).

An upgrade case needs a cluster without SDP operators, which its install checks, and being exclusive it has the cluster to itself while it runs.

## Quoting a selector value

These rules apply to every `[field=value]` selector: in an assertion, in a `vars:` path and inside `$jig/xml`.

A comma separates pairs only when every comma-separated part is a `field=value` pair, so `args[value=a,b]` selects the value `a,b`.
A value in double quotes is taken whole, which is how to select one holding `=` and `,`, such as `args[value="ou=users,dc=example"]`, or a `]`.
Inside the quotes, `\"` stands for `"` and `\\` for `\`.
A diff prints a value holding `,`, `]` or `"` quoted that way, so the path it prints pastes back.
