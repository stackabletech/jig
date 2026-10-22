# jig language reference

Everything you can write in a jig test, and every flag you can pass.

Working on jig itself: [AGENTS.md](../AGENTS.md).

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

## How a run is put together

These nest, and everything else in this reference is about one of them.

```text
test directory          tests/trino/            one operator's tests
└── case                smoke                   a directory with a scenario file; what you run
    └── combination     trino_version=483       one set of dimension values, one namespace
        └── task        install-postgres        a node in the case's DAG, with needs: and a timeout
            └── step    helm postgresql         one action: apply, run, assert, install a chart
                └── assertion  ConfigMap/x      one labelled document inside a manifests: step
```

- A **case** is a directory containing `<dirname>.yaml`. `jig run --case smoke` runs one.
- A **dimension** is something the run varies — a product version, a bool. A case declares which
  ones it uses.
- A **combination** is one set of dimension values. A case using a 3-value and a 2-value dimension
  has six, each in its own namespace, each passing or failing on its own. A case with no dimensions
  has exactly one.
- A **task** is a node in the case's DAG. It has `needs:`, a timeout, an optional `if:`, and steps.
  Tasks are what `jig run` reports as passed, failed or skipped.
- A **step** is one action inside a task, and runs in order with its siblings.
- An **assertion** is a labelled document inside a `manifests:` step. One step commonly holds many.

Two of these collapse in the common case, which is why they get confused.
A case with no dimensions, or a plain `jig run` without `--all` or `--preset`, has a single combination, so "the case ran" and "the combination ran" are the same sentence.
They come apart in a **matrix run**, which is what `--all` or an explicit `--preset` makes.

The live view shows two levels at a time.
In a plain run the rows are **tasks** and a running task expands into its **steps**.
In a matrix run the rows are **combinations** and a running one expands into its **tasks**, the same list you would see at the top level of a plain run, one level in.
The namespace to `kubectl -n` into is on the summary line of a plain run, and on the first line under a running combination, where it stays through teardown.
Neither is left in scrollback once the run ends; the failure report names the namespace a failed run keeps.

## Layout

```text
tests/                        # --test-directory, defaults to ./tests
├── jig.yaml                  # --config, defaults to <test-directory>/jig.yaml
└── zk-smoke/                 # one directory per case
    ├── zk-smoke.yaml         # the scenario file, named after the directory
    ├── zookeeper.yaml        # manifests and assertions
    ├── setup/
    │   └── limit-range.yaml
    └── test_zookeeper.py     # a program a step runs
```

A directory is a test case if it contains `<dirname>.yaml`. There is no list to register it in.

**Every relative path in a case is relative to the case directory.** `manifests:`, `program:`, and a
shell command's own paths: `run: ./check.sh` runs the script sitting next to the scenario file, and
`run:` and `assert:` execute with the case directory as their working directory.

Each combination gets its own namespace, `jig-<case>-<random>`, labelled `app.kubernetes.io/managed-by=jig`.
[Teardown and kept namespaces](#teardown-and-kept-namespaces) says when it is left behind and how to delete it.

### Sharing a file between cases

A file two cases both need goes in the test directory, next to `jig.yaml`, and steps reach it as
`{{ test_dir }}`:

```yaml
- assert: "{{ test_dir }}/check_workers.sh {{ namespace }} 3"
```

The path is absolute, so it does not depend on where you started jig, and it survives the case
moving into an operator repo where `tests/trino/` becomes `tests/`. Quote the string: a YAML scalar
starting with `{` is otherwise read as a flow mapping.

The scope is one operator. Two operators' cases live in directories that become separate repos, so
a file both want gets copied, not shared.

## `jig.yaml`

The suite's configuration: the dimensions a run can vary, the consts every case can read, the labels on each generated namespace, the named ways to run the suite, and the exceptions to jig's safeguards.
It sits in the test directory, and `--config` points elsewhere.
Every key is optional, and an unknown key is an error.

```yaml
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
    default: last

default_preset: nightly
```

Declaring the same name as both a const and a dimension is an error. Templates reading
`consts.<name>` would ignore the dimension, so every combination would render identically and pass.

### `consts:`

Static data the templates read, as `{{ consts.<name> }}`. Values are any YAML — a scalar, or a table
to iterate. A case can add its own in the same namespace; see
[the scenario's `consts:`](#consts-1), which is where a table about one case belongs.

Not the same thing as a dimension. A const is fixed; a dimension is what the run varies.

A const or dimension name cannot contain a hyphen; [Templating](#templating) says why.

### `dimensions:`

What the run varies.

| Form | For | Values |
| --- | --- | --- |
| `type: bool` | a flag | `true`, `false`; default `false`, or whatever `default:` declares |
| `type: image` | a product version | from `values:`; `default:` required |
| `values:` alone | anything else | from `values:`; `default:` required |

A value is a string or `true`/`false`. A number is refused, because YAML has already reshaped it
by the time jig sees it — unquoted `3.10` is the number `3.1`, and the dimension would test a
version nobody wrote. Quote it. Mapping values mean an image dimension, so they want `type: image`.

`default:` must be one of `values:`, written out. A default outside them is the one combination a
plain run tests and `--all` never covers, which makes `jig run` and `jig run --all` disagree about
what the suite is. `last` is not accepted here — it is a selector, and the three places that take
one are a case's own `dimensions:`, a preset's `set:` and a preset's `default:`. That last one is a
different key with the same name.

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

`default:` names a version and picks up whatever that entry declares, so a plain run and
`--set zookeeper_version=3.9.5` are the same combination rather than two that differ by a null
`custom_image`. Declare a custom image in `values:`, never on the `default:`.

Keep `values:` in version order. The `last` selector is positional, not a semver comparison.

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
| `value:` | required; rendered like every other string in a config, so it can read a dimension |
| `if:` | optional; the same expression as a task's `if:`. Absent means unconditional |

jig applies what is declared and decides nothing, so a case needing `baseline` writes `baseline`.

A value that no label can hold is still a value jig applies; unlike its
[own provenance labels](#what-jig-puts-on-the-objects-it-touches) these are the config's claim, so a
malformed one is the API server's error to report rather than jig's to quietly drop.

### `presets:`

A named way to run the suite.

| Key | |
| --- | --- |
| `set:` | pin dimensions to values |
| `cases:` | only run these cases |
| `default:` | an expression for every dimension a case uses that `set:` does not name |

```yaml
smoke_latest:
  cases: [zk-smoke]
  default: last       # pin everything to its newest value
```

In a matrix run, dimensions the preset does not pin expand across all their values unless `default:` says otherwise.
`last` is the only expression.

`default_preset:` names one to use when `--preset` is absent.
It pins dimensions, and does not turn a plain `jig run` into a matrix run; only `--all` or an explicit `--preset` does that.

### `cluster_scoped:`

Objects exempt from the two safeguards jig applies to cluster-scoped resources.
You rarely need this.

A namespaced object is isolated by the namespace jig generates per combination.
A cluster-scoped one is not: every combination that applies an `AuthenticationClass` named `nifi-users` is applying the *same* object, so the first combination to finish deletes it out from under the others still using it.
jig guards against that two ways:

- **At startup**, after the [startup block](#the-startup-block) and before any namespace is created, jig fails the run if a cluster-scoped object it would apply has a name that does not carry `{{ namespace }}`.
  Give every cluster-scoped object a per-combination name, such as `name: nifi-users-{{ namespace }}`.
  The same check warns about a cluster-scoped object that declares `metadata.namespace`: the API server discards it, so it isolates nothing and only reads as if it did.
  On an [assertion](#assertions) the same field is an error.
  Whether a kind is cluster-scoped is read from the cluster's own discovery, so this check needs a cluster and does not run under `jig lint`.
  A kind whose `CustomResourceDefinition` the case applies takes its scope from that CRD's `spec.scope`.
  Any other kind the cluster cannot resolve is reported as a warning and not checked: one the cluster does not serve yet is named as such, and says so when [`unserved_kinds.allow`](#unserved_kinds) lists it; any other discovery failure carries its reason.
  The check walks every combination each case expands to under this run's `--set` and preset, even when the run executes only the default one, and ignores `if:` conditions, so a task gated off on this cluster is still checked.
- **At apply time**, jig sets an ownerReference from the run's namespace on every cluster-scoped object it creates, and deletes the object at teardown.
  The ownerReference means deleting the namespace collects the object too, including the manual deletion you do later after a kept-failed namespace or `--cleanup never`.

A listed cluster-scoped object gets neither; the list has no effect on namespaced objects.
jig treats it as owned elsewhere: it does not check the name, attaches no owner and does not delete it at teardown, so an object a test applies under this list stays on the cluster after the run.

```yaml
cluster_scoped:
  allow:
    - kind: AuthenticationClass                            # required
      name: shared-ldap                                    # optional; omit to exempt every object of this kind
      apiVersion: authentication.stackable.tech/v1alpha1   # optional; omit to match any group and version
```

Objects created by a `helm:` step are rendered by the chart and never seen by jig, so neither safeguard covers them.
A `patch:` step is not covered either, since a patch cannot create an object.
Neither is anything a `run:` step creates, such as `kubectl apply -f clusterrole.yaml`, since jig does not see it.

A manifest file that reads `{{ vars.* }}` cannot be rendered before its task runs, because the values come from the live cluster.
The startup check reports such a file as a warning, with the render error, and does not check it.
The ownerReference is still set at apply time, but the name check is on you: carry `{{ namespace }}` in the name of any cluster-scoped object in such a file.

#### A case that installs its own CRD

A `CustomResourceDefinition` is cluster-scoped, and its name is fixed to `<plural>.<group>`, so the startup check refuses it like any other fixed name.
Deleting a CRD deletes every object of its kind in every namespace, so one combination tearing it down would take the objects of every other combination with it.
There are two ways through:

- Put `{{ namespace }}` in `spec.group`, which puts it in the name too: `name: widgets.{{ namespace }}.example.com`, `group: "{{ namespace }}.example.com"`, and `apiVersion: "{{ namespace }}.example.com/v1alpha1"` on each object of the kind.
  Each combination then has its own CRD, owned by its namespace and deleted with it.
- List the CRD under `cluster_scoped.allow`, typically an operator's real CRD whose group the test cannot change.
  Every combination applies the same CRD, nothing deletes it, and it stays on the cluster after the run.
  Combinations that render it differently overwrite each other's version.

Either way, an object of the kind applied after the CRD waits for the API server to serve it, as described under [`manifests:`](#manifests).
The CRD has to be applied before that object, in an earlier step or in a task it `needs:`; a CRD applied by a task running alongside gives the object only the 30-second wait.

### `unserved_kinds:`

Kinds the [startup check](#a-kind-the-cluster-does-not-serve) lets through although the cluster does not serve them when the run starts.
List a kind here when the run installs it in a way jig cannot see, typically an operator that a task deploys and that registers its CRDs once it is running.
An apply of a listed kind waits for it to be served up to the step's deadline, where an unlisted kind nothing in the run installs gets 30 seconds.

```yaml
unserved_kinds:
  allow:
    - kind: ZookeeperCluster                         # required
      apiVersion: zookeeper.stackable.tech/v1alpha1  # optional; omit to match any group and version
```

A listed kind that is still not served when its document is applied fails that task with the discovery error.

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

Three top-level keys, `dimensions:`, `consts:` and `tasks:`. An unknown key is an error.

### `consts:`

Data this case's templates read, in the same `consts.` namespace as `jig.yaml`'s. Values are any
YAML, so a case can declare a **table** and iterate it:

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
    jig.stackable.tech/assertion: exists
data:
  jvm.config:
    $jig/lines: ["-Xms{{ row.heap }}m", "-Xmx{{ row.heap }}m"]
{% endfor %}
```

The table is visible everywhere the renderer reaches, which includes `run:` steps — so a shell
script can be handed the same rows rather than keeping its own copy:

```yaml
- run: >
    ./check_heap.sh {{ namespace }}
    {% for row in consts.rolegroups %}trino-{{ row.name }}-0:{{ row.heap }} {% endfor %}
```

A name declared both here and in `jig.yaml`, or both here and as a dimension, is an error. Neither
is resolved silently: the first would make a template's meaning depend on a file you are not
reading, and the second would make every combination render identically and pass.

**A table is not a dimension.** A dimension multiplies runs: three versions means three namespaces,
each passing or failing on its own. A table describes what exists inside *one* run — four rolegroups
in one cluster, asserted together. The test is whether the rows could be run in separate namespaces
without losing the claim. For `resources` they could not: the whole point is that a role's config, a
rolegroup's override and a `podOverride` coexist without leaking into each other, which is
unobservable one at a time.

The other tell is selectability. `--set` picks a dimension value; nothing picks a table row, because
rows are not alternatives.

### `dimensions:`

Which of the config's dimensions this case expands over. A case naming none runs once.

An entry is a bare name, or a name with a selector so the case can narrow a dimension the config
declares once:

```yaml
dimensions:
  - zookeeper_version: last
```

`last` is the only selector. An unknown one is an error, not a silent "take everything". A `--set`
on the command line beats a selector.

A `--set` is checked against the config, on every subcommand that takes one. A key naming no
declared dimension is an error, and so is a value the dimension does not declare — either would
otherwise select nothing, run the default, and report a pass for a test of something else. That
matters most for the paste-a-combination workflow below: renaming a dimension makes every stale
paste in a CI job or a runbook fail loudly instead of quietly testing the wrong thing.

### `tasks:`

A DAG. `needs:` decides what may run, and a task whose dependency failed is skipped.

**Tasks do not run in parallel.** One task runs at a time: whichever unblocked task comes first in
the file, after which the unblocked set is worked out again — so a task that the one just finished
unblocked takes its declared place immediately rather than waiting for a whole batch.

Two independent tasks are therefore ordered as they are written, not by their names. Don't rely on
that either: write the `needs:` if the order matters. `--parallel` is about dimension combinations,
not tasks.

| Key | | |
| --- | --- | --- |
| `id:` | required | unique within the case |
| `needs:` | list of task ids | default empty |
| `timeout:` | duration | default `--timeout`, `5m` |
| `if:` | Tera expression | the task runs when it is truthy |
| `vars:` | map | values read from the cluster before the steps run |
| `steps:` | list | required |

A duration is digits with a unit, concatenated: `30s`, `10m`, `1h30m`. A bare number is an error.

The task timeout is the deadline for everything inside it: every assertion, every retry, every
`remains:` window. A step's own `timeout:` can only shorten it.

`if:` is the body of a Tera `{% if %}`, so it sees the whole template context. Most often a fact:
`if: facts.cluster.openshift`. A task skipped by its condition does **not** skip its dependents. A
task that fails does.
A condition that cannot be evaluated, such as `dimensions.nosuch | length > 0`, fails its task, and teardown follows `--cleanup` as for any other failure.
Comparing an undefined name is not an error: `dimensions.nosuch == "x"` is false, and the task is skipped.

The output says which way the condition went, both ways: `Skipped: condition '...' is false`, or
`running: condition '...' is true`.

### `vars:` — read a value from the live cluster

A task declares what it needs to read. Its steps get it as `{{ vars.<name> }}`.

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
| `field:` | required; a path into the resource |

The field path is the syntax jig's diffs print: dotted, a quoted segment when it contains a dot,
`[n]` for an array index. So `data."zoo.cfg"` and `status.ingressAddresses[0].address`. A path
copied out of a failure pastes straight into a binding.

`[field=value]` reads the list element whose `field` holds `value`, as the [list selector](#selecting-a-list-element) in an assertion does: `status.conditions[type=Available].message`.
The value is compared as text, so `ports[containerPort=8080]` finds the number.
`[containerPort=8080,protocol=TCP]` needs both pairs to hold, as in an assertion.
A selector matching no element or several leaves the field unreadable, and the error names the values the list holds or shows each element that matched.
A key that itself contains `[` is read by quoting it.

Each binding polls until the field is readable, bounded by the task deadline. A missing field names
the keys that are there. Every bound value is printed.

Bindings are per task and don't carry to the next one. Declare them again. Re-reading is usually
what you want anyway, since the pod in between may have been recreated.

## Steps

A step has exactly one of `manifests:`, `run:`, `assert:`, `helm:`, `patch:` or `delete:`, plus
optional `timeout:` and `remains:`, and `recreated:` on a `delete:`. Steps run in order.

```yaml
steps:
  - manifests: app.yaml
  - manifests: paused.yaml
    remains: 30s
  - run: kubectl -n {{ namespace }} delete pod test-zk-server-default-0
  - assert: kubectl -n {{ namespace }} exec test-zk-server-default-0 -- bin/zkCli.sh ls /
```

### `manifests:`

Apply every document in the file that is not an assertion, poll every document that is. Apply and
assert documents take effect in the order they appear in the file, so a file can say "apply this,
wait for it, then apply the next thing".

A document whose kind the cluster does not serve yet is held until it is served.
That is what lets a case apply a `CustomResourceDefinition` and then an object of its kind: the API server serves the kind only once the CRD is `Established`, a moment after the apply returns.
The wait runs to the step's deadline for a kind the run expects to appear: one a CRD applied earlier in the same combination serves, or one listed under [`unserved_kinds.allow`](#unserved_kinds), such as a kind an operator registers once a previous task has deployed it.
Any other kind gets 30 seconds, then fails the step naming the kind, so an `apiVersion` with a typo does not hold the step to its deadline.
A held document says so, with the kind and how long it may wait, and says again once the kind is served.

### `run:` and `assert:`

`run:` executes once; exit 0 passes. `assert:` retries until it exits 0 or the deadline passes.

A command still running at the deadline is ended, with every process it started.
The failure says how long it had run and shows what it had written by then.
An `assert:` with an earlier attempt that finished shows that attempt's output instead, because it is complete, and its exit code.

Both run with the case directory as the working directory, under `bash -euo pipefail`. So a script
next to the scenario file is `./check.sh`, and one shared with a sibling case is
`{{ test_dir }}/check.sh`.

Both take a shell command as a string, or a mapping to run a program inside a pod:

```yaml
- assert:
    program: test_zookeeper.py     # relative to the case directory, like manifests:
    pod: zk-test-helper-0
    container: zookeeper           # only when the pod has more than one
    args: ["-n", "{{ namespace }}"]
```

| Key | |
| --- | --- |
| `program:` | required, rendered, then resolved against the case directory, so `"{{ test_dir }}/check.py"` reaches a [shared file](#sharing-a-file-between-cases) |
| `pod:` | required |
| `container:` | only when the pod has more than one |
| `args:` | list, default empty |

jig copies the file in, marks it executable and runs it. The kernel picks between a shebang and an
ELF header, so a compiled binary works as well as a shell script. Nothing reads the file's contents.
The only check is that it exists, which `jig render` makes too.

jig owns the path inside the pod. `args` is a list, so shell quoting never comes up. The copy happens
on every run. A failed copy and a failed program report differently.
The copy is a `kubectl cp`, so the image needs `tar` and `chmod`.

When the deadline or Ctrl+C ends a program, it ends inside the container too, together with whatever it started there.
Ending `kubectl exec` alone would not do that, because Kubernetes does not signal the process it started, so jig runs the program under the pod's `sh`, which sends SIGTERM to the program's process group once the exec stream closes, and SIGKILL five seconds later if the program is still running.
The SIGKILL uses `sleep` from the image; without it, SIGKILL follows SIGTERM at once.
A program that moves itself into a new process group or session is out of reach.
In a container without `sh`, which jig recognises from the container runtime's "executable file not found" error, the program runs directly and keeps running after the deadline, until it exits or the pod is deleted.
The same is true of a `kubectl exec` written into a shell `run:` or `assert:`, which jig cannot reach into: put it in a `program:`, or bound it with `timeout` inside the container.

Data files alongside the program are not supported. A program needing one has to `kubectl cp` it
itself.

A resource's condition is an assertion, not a `kubectl wait`: `status.conditions[type=Available]` [selects it](#selecting-a-list-element).
A `kubectl wait` kept for something no assertion can say takes `--timeout=0`.
`assert:` already owns the retrying and the deadline, and two deadlines can disagree.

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
| `repo:` | chart repository URL; omit for a chart already on disk |
| `version:` | **required when `repo:` is set** |
| `values:` | a values file, relative to the case directory |

Always `helm upgrade --install`, so re-running a case is safe and there is no separate upgrade mode
to choose.

**The values file is a template**, rendered exactly like a manifest, so it can read
`{{ namespace }}`, `{{ dimensions.* }}` and the rest of the context. It is piped to helm on stdin,
so nothing is written to disk. `jig render` prints the rendered values, which is the only way to see
what helm will actually be given.

**`version:` is required with `repo:`** because an unpinned chart makes the test irreproducible: the
fixture moves under you and a green run goes red with no commit to blame.

**It never waits.** Assert what the chart produced in a following step, so the deadline and the
error message are the same ones every other readiness claim uses.

At teardown the release is uninstalled at its reverse position among everything else the run
created, so a chart standing up a dependency is removed after whatever depended on it.

### `patch:`

Change fields on an object that already exists. The document is both the target and the change:
`apiVersion`, `kind` and `metadata.name` say what to patch, everything else is what to set.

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

It is sent as a JSON merge patch, so a `null` deletes a field and an array is replaced whole rather
than merged. Nothing else in the object is touched, which is the difference from `manifests:` —
that applies a whole object and owns every field it sends.

The object has to exist. A patch that names something absent fails rather than creating it, so a
typo in the name is a failure and not a second object.

Missing `apiVersion`, `kind` or `metadata.name` is a parse error, caught before the run starts
rather than after its fixtures are up.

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
Other keys, a `metadata.namespace` and a cluster-scoped kind are errors too.

**It never waits**, not even for the objects to go, since a finalizer can hold one for as long as it likes.
Assert `absent` in a following step when the claim is that they went.
The propagation is the API server's default, so a deleted StatefulSet's pods are removed by garbage collection after it.

An object jig applied stays in the record teardown works from.
Teardown deleting it again is not an error when it is gone, and removes it when something has put it back.

#### `recreated:` — the deleted object has to come back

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

### `timeout:`

Shortens the deadline for this step. The task deadline still applies.

### `remains:` — the claim has to keep being true

An ordinary assertion polls until it matches, which proves a state was reached. `remains:` proves it
stayed.

```yaml
- manifests: paused-assert.yaml
  remains: 30s
```

On a `manifests:` step it holds every assertion in the file at once: for the next 30 seconds, all of
this stays true. On an `assert:` step the command has to keep exiting 0. It is rejected on a `run:`
step, which executes once, on a `helm:` or `patch:` step, which apply once, and on a `delete:` step, whose claim is `recreated:`.

Running out of the task deadline mid-window is a failure, not a pass. The message says which
happened: `held for 10.0s of 20.0s, then stopped matching` with the diff from the moment it broke,
or a message naming the task deadline.

It samples, it does not observe. Checks run at `--poll-interval`, so a regression that persists is
caught and one shorter than the interval is caught only by luck.

You need it when an assertion's expected value is unchanged from the previous step's. `replicas: 0`
after a step that already set replicas to zero matches on the first poll and passes before the
operator could have acted. An operator ignoring `reconciliationPaused` entirely would pass it.

## Assertions

An assertion is a YAML document in a manifest file carrying the label
`jig.stackable.tech/assertion`. Everything else in the file is applied to the cluster.

```yaml
# Applied
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  namespace: "{{ namespace }}"
data:
  key: value
---
# Polled. The label is stripped before matching.
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  namespace: "{{ namespace }}"
  labels:
    jig.stackable.tech/assertion: exists
data:
  key: value
```

| Value | |
| --- | --- |
| `exists` | poll until the declared fields match, or the deadline passes |
| `absent` | poll until the named resource is gone (kuttl's `*-errors.yaml`) |

`absent` matches on name only. Declaring fields is an error: ignoring them silently would be a false
pass.

An assertion is read from the run's namespace and nowhere else.
`metadata.namespace` can be left out; written, it has to be `"{{ namespace }}"`, and a cluster-scoped kind takes none.
Any other value fails the task before anything in the file is applied, and `jig lint` reports it.

Any other label under `jig.stackable.tech/` is rejected. A near-miss would otherwise be
server-side applied against live resources.
The label is read from `metadata.labels` only.
Set at the document root or elsewhere in its top-level `metadata`, such as `metadata.annotations`, it is an error, because the document would be applied rather than asserted.
Deeper down, such as in a pod template, it is ordinary content.

### Subset matching

Fields the live resource carries but the assertion does not declare are ignored. Declare a field
when being wrong about it would otherwise go unnoticed, not because it happens to be there.

Lists are matched by identity where Kubernetes declares one. jig reads `x-kubernetes-list-map-keys`
from the API schema, so `env` matches by `name`, and `ports` by `containerPort` and `protocol`
together. Declare one entry and its position doesn't matter. Lists the schema calls atomic
(`command`, `args`) stay positional, where position is the meaning.

Where the schema declares no identity, [a selector](#selecting-a-list-element) picks the element instead.
Most Stackable custom resources declare `status.conditions` that way.

### Selecting a list element

`conditions[type=Available]` picks the element of `conditions` whose `type` is `Available`, wherever it sits in the list:

```yaml
apiVersion: kafka.stackable.tech/v1alpha1
kind: KafkaCluster
metadata:
  name: test-kafka
  labels:
    jig.stackable.tech/assertion: exists
status:
  conditions[type=Available]:
    status: "True"
```

It is the syntax `$jig/xml` uses for [selecting an element](#jigxml-jigyaml-jigjson--assert-inside-an-embedded-document), and it works on any list of mappings.
Use it for a list whose schema declares no key, which jig would otherwise match by position.
On a list the schema does key, it can select by a field other than the key, such as `containers[image=...]`.

The right-hand side is a mapping of the element's fields, matched as a subset like any other mapping.
`{}` asserts only that the element is there.
A mapping that declares the selector's own field again is rejected at parse time.
With a scalar or a matcher on the right, the key is not a selector but an ordinary key spelled with brackets, as `a[b=c]: "1"` in a config override, because a list element is a mapping.

The value is compared as text, so `ports[containerPort=8080]` finds the number `8080`.
It is matched exactly: `kubectl wait --for=condition=available` ignores case, a selector does not.

`ports[containerPort=8080,protocol=TCP]` selects by two fields, and the element has to hold both.
It is the form a diff prints for an element of a list the schema keys on two fields, so that path pastes back as a key.
A comma separates pairs only when every comma-separated part is a `field=value` pair, so `args[value=a,b]` selects the value `a,b`.
A value in double quotes is taken whole, which is how to select one holding `=` and `,`, such as `args[value="ou=users,dc=example"]`, or a `]`.
Inside the quotes, `\"` stands for `"` and `\\` for `\`.
A diff prints a value holding `,`, `]` or `"` quoted that way, so the path it prints pastes back.

- **No element matches:** the assertion fails, naming the selector and the values the list holds, so `[type=available]` against a list holding `Available` says so.
- **Several elements match:** the assertion fails, saying how many and what each one holds.
  A selector names one element, and comparing with whichever came first would make the result depend on an order nobody asserted.
  The same holds for a selector inside `$jig/xml`.
- **The field is not a list:** the assertion fails, saying a list was expected.

Several selectors may reach into the same list, by the same field or by different ones, and each is matched on its own.

`$jig/exact` on the mapping holding the selector counts the list as declared.
Inside the selected element it makes that element exact.
Neither says anything about the other elements of the list: `$jig/exact` does not apply to lists.

A key of the live object spelled exactly like the selector wins, since a free-form map such as a config override may hold `a[b=c]` as a key.
A key containing `[` with a mapping on the right that is not shaped `list[field=value]` is rejected at parse time, so a mistyped selector does not poll to the deadline as a missing field.
Only the assertion documents are checked; an applied document is sent as written.

All assertions in one file are evaluated, even after one has failed. Three typos cost one run, not
three. The first failure normally spends the deadline, so the ones after it get a single attempt.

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
A value that really starts with `$jig/` is applied with [`$jig/fromFile`](#jigfromfile--take-the-value-from-a-file) and asserted with `$jig/regex`.

Each one belongs in one kind of document. `$jig/exact`, `$jig/regex` and `$jig/lines` say what a
value must be, so they belong in an assertion; in a document that would be applied they are an
error, because they would otherwise be sent to the API server. `$jig/fromFile` builds a value, so
it is the other way round.

### `$jig/exact` — make a mapping exact

A sibling key flagging the mapping it sits in. Keys the resource carries but the assertion does not
declare become mismatches.

```yaml
data:
  $jig/exact: true
  ZOOKEEPER_HOSTS: "test-zk-server-default:2282"
  ZOOKEEPER_CHROOT: "/znode-a1b2c3"
```

Not inherited. A nested mapping opts in with its own sentinel. That keeps `metadata` usable, since
it carries a uid and a resourceVersion nobody wants to declare.

Does not apply to arrays.

### `$jig/regex` — the value must match a pattern

For a value only knowable at run time, where the shape is the claim:

```yaml
data:
  ZOOKEEPER_CHROOT: {$jig/regex: '^/znode-[0-9a-f-]+$'}
```

The pattern must match the whole value. It is compiled as `^(?:<pattern>)$`, so a pattern cannot
under-constrain by matching a substring. Anchors you write yourself stay harmless.

Single-quote the pattern. `'3\.9\.[0-9]+'` is fine; the double-quoted `"3\.9\.[0-9]+"` is a YAML
parse error, since `\.` is not a valid escape in a double-quoted scalar.

The braces are plain YAML flow style, not jig syntax. An indented block mapping is the same
document.

### `$jig/lines` — the value must contain these lines

Each entry has to appear as a complete line of the value. For a generated config file where a
handful of lines are the claim and the rest moves with the product:

```yaml
data:
  jvm.config:
    $jig/lines:
      - "-Xms3276m"
      - "-Xmx3276m"
```

Order-independent, and the lines need not be adjacent. Neither is part of the claim.

Trailing whitespace in the file is ignored. Leading whitespace is not, since indentation is part of
a line in YAML or XML.

A failure names the declared line and the nearest line the file actually has, which is usually the
same key with a different value.
When exactly one line in the file has the same key before the first `=`, it counts as the near miss however short it is, so a declared `=error` names the file's `=warn`.

Not a substitute for `$jig/regex`. A claim about the shape of a value is still a pattern.

### `$jig/notEmpty` — the value is present and has content

For a value nobody can know in advance, where the claim is that it was generated at all:

```yaml
data:
  INTERNAL_SECRET: {$jig/notEmpty: true}
```

Written in the position the value would occupy, as the mapping's only key.

A secret generated per install has no content to assert, and omitting the key is not available
under `$jig/exact`, which makes an undeclared key a mismatch. That combination is why this exists.

Empty means: an empty or whitespace-only string, an empty list, an empty mapping, or `null`. A
number or a bool is never empty, so `0` and `false` pass — wanting a non-zero port is a different
claim and wants a different matcher.

`true` is the only accepted payload. `$jig/notEmpty: false` is rejected instead of being read as
"assert this is empty", because that claim is already spelled `key: ""`.

### `$jig/xml`, `$jig/yaml`, `$jig/json` — assert inside an embedded document

A ConfigMap value is often a whole document in another format. These parse it and match the declared
structure against the result, so the assertion is written against the document rather than its text:

```yaml
data:
  hive-site.xml:
    $jig/xml:
      configuration:
        property[name=hive.metastore.warehouse.dir]:
          value: /stackable/warehouse/override
```

Subset matching, `$jig/exact` and the other matchers all work inside the parsed document, and a
failure is a normal field diff. A value that will not parse is reported as itself — that a generated
`hive-site.xml` is not valid XML is a finding about the product, not a missing field.

Reach for this when one claim spans more than one line. A properties file puts `connector.name=tpch`
on one line, so `$jig/lines` already proves the pairing and is the simpler thing to read. XML does
not: the claim "the property named `common-var` has the value `group-value`" is about a *pairing*,
and asserting the two lines exist passes when the values are swapped between properties, because
both lines still occur. That is the mistake the assertion is there to catch.

**XML** becomes mappings, sequences and strings:

| In the document | In the assertion |
| --- | --- |
| `<id>local-provider</id>` | `id: local-provider` |
| `<property name="Partitions">16</property>` | `@name` and `#text` keys |
| `<layout class="XMLLayout" />` | `layout: {@class: XMLLayout}` |
| the same element twice | a sequence |
| comments, whitespace between elements | dropped |

The root element is a key, so its name is asserted too. A namespace prefix stays part of the name:
`<log4j:configuration>` is the key `log4j:configuration`, and `xmlns:log4j` is an ordinary
`@xmlns:log4j` attribute. Text is the element's value when it has nothing else and `#text` when it
also has attributes or children.

**Selecting an element** — `property[@name=Partitions]` picks the `property` whose `@name` is
`Partitions`:

```yaml
  state-management.xml:
    $jig/xml:
      stateManagement:
        local-provider:
          id: local-provider
          property[@name=Directory]: /stackable/data/state
          property[@name=Partitions]: "16"
```

The field may be an attribute (`@name`) or a child element (`name`, as in the Hive example above). A
scalar on the right is a claim about the element's own text; a mapping is a claim about its children
and attributes. Write the selector rather than the sequence: XML cannot distinguish one element from
a list of one, so an element occurring once parses to a mapping and twice to a sequence, and a
selector reads the same either way. All selectors on the same element must use the same fields.

There is no positional selection. Every repeated element in every operator's config carries its own
identity, and `property[2]` would be a claim about generated ordering.

**YAML and JSON** parse straight to the same shape the matcher already walks, so none of the above
applies. There are no attributes, no text-versus-children distinction and no one-or-many coercion.
JSON keeps scalar types, so a port is `8443` and not `"8443"`.

Inside a parsed document, selectors are **XML only**. An XML element name cannot contain `[`, so `property[@name=x]` is
unambiguous; a YAML or JSON key can contain it literally. Sequences in those formats match by
position, which suits a list of Vector inputs. A selector in a `$jig/yaml` or `$jig/json` assertion
is rejected at parse time instead of being read as a key.

### Where a matcher goes

`$jig/regex`, `$jig/lines`, `$jig/notEmpty`, `$jig/xml`, `$jig/yaml` and `$jig/json` are written in
the position the value would occupy, as the mapping's only key. Sibling keys are rejected at parse
time, since there would be nothing for them to mean.
Note the asymmetry with `$jig/exact`, which is a sibling key flagging the mapping around it.

All of them are validated when the file is parsed, so a broken pattern, an empty line list or a
mistyped selector fails at load rather than polling to the task deadline first. `jig render` catches
them without a cluster.

### `$jig/fromFile` — take the value from a file

In a document that will be applied, `$jig/fromFile` stands in for a value, as the mapping's only key.
The path is relative to the case directory, like `manifests:` and a helm values file:

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: prepared-logs
  namespace: "{{ namespace }}"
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

Every object jig creates or applies is labelled with where it came from, so it can be found again —
which matters most for a cluster-scoped object, whose namespace cannot answer the question.

| Label | |
| --- | --- |
| `app.kubernetes.io/managed-by` | `jig` |
| `jig.stackable.tech/case` | the case name |
| `jig.stackable.tech/run` | one `jig run`, shared by every combination it started |
| `jig.stackable.tech/combination` | the namespace, which is already unique per combination |
| `jig.stackable.tech/dim-<name>` | one per dimension value |
| `jig.stackable.tech/task` | the task that applied it; absent on the namespace itself |

```bash
kubectl get all -A -l jig.stackable.tech/run=4a4abc57      # one whole invocation
kubectl get all -A -l jig.stackable.tech/case=smoke        # every combination of one case
kubectl get cm -A -l jig.stackable.tech/dim-use_tls=true   # one side of a dimension
```

Annotations carry what a label cannot. A label value is capped at 63 characters and admits only
alphanumerics with `-`, `_` and `.`, so a value that does not fit is **left off rather than trimmed**
— a label that silently became a different string still answers a selector. The exact value is in
`jig.stackable.tech/dimensions`, alongside `jig.stackable.tech/reproduce` with the `--set` flags for
that combination, plus any `--add` and `--image` it needs, and `jig.stackable.tech/manifest` with the file the object came from.

That is also why an `image` dimension contributes its *version*: the custom image is a registry
reference with `/` and `:` in it, which no label value may contain.

**A declared label wins.** A test that sets `app.kubernetes.io/managed-by` itself keeps its own value
— the document is the specification and jig is only adding provenance.

**An assertion does not see jig's bookkeeping unless it asks for it.** `jig.stackable.tech/` labels
and annotations, and `app.kubernetes.io/managed-by`, are stripped from the live object before
matching, so `$jig/exact` on `metadata.labels` does not fail on the keys jig added.
A key the assertion declares is exempt and compared normally, which is what lets a test assert the
`app.kubernetes.io/managed-by` value its operator sets.

## Templating

Manifest files are rendered with [Tera](https://keats.github.io/tera/docs/), then parsed.

| Variable | |
| --- | --- |
| `{{ namespace }}` | this combination's namespace |
| `{{ consts.<key> }}` | from `jig.yaml` and the scenario's own `consts:` |
| `{{ dimensions.<key> }}` | this combination's value; `.version` and `.custom_image` for an image dimension |
| `{{ facts.cluster.<key> }}` | detected properties of the cluster |
| `{{ vars.<name> }}` | this task's `vars:` bindings |
| `{{ test_dir }}` | absolute path to the test directory, for files shared between cases |
| `{{ env.<VAR> }}` | the environment jig runs in; an unset variable is a render error, falsy in an `{% if %}`, and `{{ env.VAR \| default(value='x') }}` supplies a fallback |

A const, dimension or `vars:` name takes letters, digits and underscores, and does not start with a digit, because the templates read it as `consts.<name>`, `dimensions.<name>` or `vars.<name>`.
Tera reads `consts.coordinator-heap` as `consts.coordinator` minus `heap`, so a hyphenated name is an error when the file is loaded, and the error names the underscore form.

Scenario files are parsed as YAML **before** templating, the opposite way round from manifests. Each
step's strings are rendered individually, so a template only works where it sits inside a value:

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

Control flow cannot produce YAML structure, such as a step or a task. To include a task or not, use its `if:`.

## Cluster facts

A dimension is something a run varies. A fact is something it finds. A run cannot choose to be on
OpenShift, so that is a fact.

| Fact | Detected from |
| --- | --- |
| `openshift` | an `*.openshift.io` API group |

Read as `{{ facts.cluster.openshift }}`, most often in a task's `if:`. Detected values are printed
in the startup block.

`--fact openshift=true` overrides one, which is how the OpenShift path gets exercised without an
OpenShift cluster. The startup line says which of the two happened. An unknown name is an error, not
a silently inert flag: `--fact openshfit=true` reports
`unknown fact 'openshfit' — jig knows: openshift`.

## Command line

`--config` defaults to `<test-directory>/jig.yaml` and `--test-directory` to `tests`. In an operator
repo with one operator, `jig run --all` needs no flags.

`jig --version` takes no subcommand and prints the version a bug report needs.

A proxy is taken from the cluster's `proxy-url` in the kubeconfig, else from `HTTPS_PROXY` or `https_proxy`; `http://` and `socks5://` both work.
jig does not read `NO_PROXY`, so with `HTTPS_PROXY` set a local cluster is reached through the proxy as well.
For a local cluster, unset it for the jig process.

### `jig run`

| Flag | Default | |
| --- | --- | --- |
| `--case <name>` | all cases | run one case |
| `--all` | | run every dimension combination |
| `--preset <name>` | `default_preset` | pin dimensions and narrow cases; given explicitly, implies `--all` for what it does not pin |
| `--set <pairs>` | | pin dimensions; repeatable *and* comma-separated, so a whole combination from `list cases --expanded` pastes at once. `last` is understood |
| `--add <dim>=<value>` | | add a value `jig.yaml` does not declare to the dimension's values; see [Testing a value the suite does not declare](#testing-a-value-the-suite-does-not-declare) |
| `--image <dim>=<image>` | | give a `type: image` dimension a custom image; same section |
| `--fact <k>=<v>` | | override a detected cluster fact, repeatable |
| `--parallel <n>` | `1` | combinations of one case to run at once |
| `--fail-fast` | off | stop on the first failure |
| `--timeout <dur>` | `5m` | default task deadline |
| `--poll-interval <dur>` | `5s` | how often an assertion is re-checked |
| `--max-timeout <dur>` | | cap *every* task deadline, including one a case declares; for checking that something fails at all |
| `--cleanup <when>` | `on-success` | `always`, `on-success`, `never` |
| `--cleanup-timeout <dur>` | `10m` | for the ordered teardown, including waiting for the namespace |
| `--progress <mode>` | `auto` | `auto` is a live block on a terminal; `plain` is one line per event, for CI |
| `--color <when>` | `auto` | `auto` respects `NO_COLOR`; `always`, `never` |
| `--verbose` | off | keep output from passing tasks in the failure report |
| `--report-json <path>` | | machine-readable results, written to a file so it cannot interleave with live output |
| `--report-junit <path>` | | the results as JUnit XML, for a CI system's test view; see [JUnit XML](#junit-xml) |
| `--log-json <path>` | | one JSON object per event (NDJSON), for `jq` and lnav |
| `--dump-dir <path>` | | write a failed combination's objects, events and container logs here before teardown; see [Saving a failed namespace](#saving-a-failed-namespace) |
| `--otlp [url]` | off | export OpenTelemetry spans; no value means use `OTEL_EXPORTER_OTLP_ENDPOINT` |
| `--no-assertions` | off | demo mode: apply everything, assert nothing |
| `--config <path>` | `<test-directory>/jig.yaml` | |
| `--test-directory <path>` | `tests` | |

The `reproduce` command in the failure report, in `--report-json` and in `--report-junit` carries `--test-directory` when it is not `tests`, so it runs from the directory jig was run in.
The `jig.stackable.tech/reproduce` annotation holds only the `--set`, `--add` and `--image` flags, and the directory is not recorded on the object.

`--timeout` is only the *default*, so a task with `timeout: 20m` in the file ignores it — which is
right, since the case knows how long its product takes. `--max-timeout` is the other thing: a
ceiling over all of them. Use it when you have deliberately broken an assertion and want to know
that it fails, without waiting out an honest deadline to find out.

`--parallel` does not cross case boundaries. A run of several cases finishes one before starting the
next, so it only overlaps combinations within a case.

#### Teardown and kept namespaces

A failing run leaves its namespace behind, since jig runs against throwaway clusters and a failure is when you want to look at the pods.
Delete what one run left behind, after a failure or a run killed before its teardown finished, by its run label:

```bash
kubectl delete ns -l jig.stackable.tech/run=<id>
```

The id is in the [startup block](#the-startup-block) as `run  jig.stackable.tech/run=<id>`, on the last line of the run as `run  <id>`, in `--report-json` as the top-level `run_id`, and in `--report-junit` as a `jig.stackable.tech/run` property on every `<testsuite>`.
A second Ctrl+C, which leaves the namespaces behind, prints the delete command as it exits.

`kubectl delete ns -l app.kubernetes.io/managed-by=jig` deletes every namespace jig created on the cluster, including those of another run still going, so use it only on a cluster nobody else is testing on.
With `--cleanup on-success`, a failed namespace that holds nothing is deleted anyway, and the report says `deleted: nothing was created in it` where it would say `kept`.
Empty means jig applied nothing in the run and a listing of every namespaced kind finds nothing besides Events, the `default` ServiceAccount and the `kube-root-ca.crt` ConfigMap, so a failure before anything was created, such as a chart repository that could not be reached, leaves nothing behind.
Whatever a `run:` step or a chart created counts, and a namespace that cannot be listed in full is kept.
`--cleanup never` keeps every namespace, empty or not, and `--cleanup always` deletes every one whose teardown succeeds.
A passed combination whose namespace is still there, under `--cleanup never` or because its teardown failed before deleting it, is named too, after the failure report, as `namespace  <name>  (kept — kubectl delete ns <name>)` for a run of one combination and as a list of combinations and namespaces for several; `--report-json` marks it `namespace_kept`.
When a case kept more than one namespace, its failure footers say `(kept)` without a command, and when the whole run kept more than one, its last line gives one for all of them: `run  <id>  (3 namespaces kept, 2 of them failed — once debugged: kubectl delete ns -l jig.stackable.tech/run=<id>)`.
It deletes the failed combinations' namespaces too, which is why the line counts them; when every kept namespace passed it says only `(2 namespaces kept — kubectl delete ns -l …)`.
A teardown that failed before it deleted the namespace, such as on a Pod that will not go, leaves the namespace `kept`, under `--cleanup always` and for a failed combination too, and `--report-json` marks it `namespace_kept`.

#### A namespace that will not delete

A delete that teardown cannot do, such as one an admission policy refuses, is printed as a warning naming what it could not delete and why, and teardown carries on; whatever it names may be left on the cluster.
A namespace still there at `--cleanup-timeout` is reported with the conditions the namespace controller set on it, such as `NamespaceFinalizersRemaining` naming the finalizer that holds it.
One condition ends the wait early, once it has stayed set for 30 seconds: `NamespaceDeletionDiscoveryFailure`, set while an API group fails discovery, typically an `APIService` whose backend is down.
The 30 seconds start again whenever it clears, so an `APIService` that flaps does not end the wait.
The namespace controller cannot finish deleting any namespace until that group is served again, so the report names the group, and the namespace goes by itself once the group recovers.
A namespace teardown had deleted and that is still terminating is reported as `(terminating, held by <conditions> — kubectl get ns <name> -o yaml)` rather than `kept`, in a failed combination's footer as well as for a passed one, because another `kubectl delete ns` does nothing for it; `kubectl describe ns` does not show the conditions, the YAML does.
Several such passed combinations are listed under `passed, namespace still terminating:`, each with the conditions holding it.
`--report-json` gives such a combination `namespace_kept: false`, `namespace_terminating: true` and the conditions under `namespace_conditions`, each a `condition` and its `message`.

#### Interrupting a run

Ctrl+C tears down what the run created instead of leaking it. A second Ctrl+C exits immediately,
since teardown can hang on the namespace you are trying to escape. SIGTERM does the same, which is
what a killed CI job sends.
Commands jig started for `run:`, `assert:` and `helm:` steps run in their own process groups, so the signal reaches only jig; jig sends them SIGTERM before tearing down.
An interrupted run prints no failure report and exits with 130.
It still writes `--report-json` and `--report-junit`, with each combination it abandoned recorded as `skipped` and the reason `interrupted`.
The teardown covers every namespace the run created that is still there, including those a failure or `--cleanup never` kept, and `--report-json` still marks those `namespace_kept`.
A task the signal stopped is `cancelled`, with what it was doing as its `reason`, so it is neither the combination's `failed_task` nor a failed dependency of the tasks after it.
The step it stopped reports no failure either: an assertion wait ends at the object it was waiting for, without polling the rest of the file, and a terminated command is not a failed one.
A step in which an assertion had already failed before the signal stays failed, and its failures are the task's `reason`.
`--otlp` ends that step's span, and the assertion span it was waiting in, without an error status.
The tasks after it never start and do not appear in the report.
Once the signal has arrived, any task that ends with an error counts as stopped by it, including one that would have failed anyway.

### Testing a value the suite does not declare

```bash
jig run --all --add zookeeper_version=3.9.7
jig run --case znode --add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7
jig run --case znode --image zookeeper_version=oci.stackable.tech/sdp/zookeeper:3.9.5-stackable0.0.0-dev
```

`--set` only selects a value `jig.yaml` declares, so a mistyped version is an error rather than a green run of the default.
`--add` is the flag for a value that is not declared: it adds the value to the dimension's values for this run, and does nothing else.
The value runs wherever the run expands the dimension, alongside the declared ones, so `--all --add zookeeper_version=3.9.7` runs every case that expands `zookeeper_version` on 3.9.7 as well.
To run only the added value, `--set` it too: `--add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7`.

A run in which no combination selects an added value is refused, because the flag would otherwise do nothing.
That covers a run without `--all` or an explicit `--preset`, which expands no dimension, and a matrix run where every case using the dimension has it narrowed to one value by a `--set`, the preset's `set:` or `default:`, or the case's own selector.
`last` names the last value `jig.yaml` declares, never an added one, since the order of the command line says nothing about which version is newest.

`--add` is repeatable, also for one dimension.
An `--add` of a value the dimension already declares is refused, since it wants `--set`.
A bool dimension takes no `--add`, and neither does `last`.
On an `image` dimension the added value is a version with no custom image.

`--image` gives every version of a `type: image` dimension a custom image, replacing any the entry declares.
Because one image is one build of one version, a run that selects more than one version of the dimension is refused, whether one case expands it or two cases pick different versions; run one with `--set`.
A build of a version the suite does not declare takes all three: `--add zookeeper_version=3.9.7 --set zookeeper_version=3.9.7 --image zookeeper_version=<image>`.

`--image` takes one dimension and one image, and is repeatable for different dimensions.
Both flags are checked before anything is created: an undeclared dimension, an empty value, a value with whitespace or a comma, and `--image` on a dimension that is not `type: image` are errors.

These say which values came from the command line, so a green run is not read as coverage the suite has:

- the [startup block](#the-startup-block) prints an `added` or `custom image` line for each;
- every reproduce command, in the failure report, in `--report-json` and on the objects, carries the `--add` and `--image` flags it needs;
- a `--report-json` combination running an added value has `added`, and one using a dimension given an `--image` has `images`, each mapping the dimension to the value or the image;
- the `jig.stackable.tech/dimensions` annotation marks the value, as in `zookeeper_version=3.9.7 (--add, --image oci.example.com/zk:pr-123)`.

`--otlp` spans and `--log-json` carry the dimension values without saying where they came from.

`jig render` takes both flags, and refuses an `--add` its combination does not select, as a plain run does.
`jig list` takes neither, since it takes no `--set` either and lists only what `jig.yaml` declares.

### `jig render`

```bash
jig render --case zk-smoke --test-directory tests/zookeeper
```

The cluster-free check on a case. It renders the templates, then puts every manifest through the
same parser `run` uses. That catches a malformed assertion label, an `absent` assertion declaring
fields, an unknown or broken `$jig/` directive, and a `program:` that does not exist. It stops at
the first bad file rather than collecting every error, since each rerun is instant.

It cannot tell you whether the fields you declared match a live object. That needs a cluster.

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
           claims the field exists — declare nothing, or say what it must be

3 errors, 2 warnings across 4 cases
```

`render` stops at the first problem, which is right for a command whose output you are about to read.
This collects, because the question is whether the *suite* is sound before anyone spends a cluster
run. Errors come before warnings.

**Errors** — the suite cannot work:

| |
| --- |
| a `needs:` naming a task nothing declares, or a cycle |
| a `manifests:`, `program:`, helm `values:` or `$jig/fromFile` file that is not there |
| a scenario using a dimension `jig.yaml` does not declare |
| a manifest that does not render, or does not survive the parser, including a `$jig/` directive written as a string |
| an assertion declaring a namespace other than `{{ namespace }}` |
| a const, dimension or `vars:` name a template cannot read, such as `coordinator-heap` |
| a `jig.yaml` that does not load, reported alone, since no case can be checked without it |
| a preset selecting a case that does not exist, or pinning a dimension that is not declared or to a value it does not have |
| a `default_preset` naming a preset that is not declared |

**Warnings** — it works and says less than it looks like:

| |
| --- |
| a dimension declared in `jig.yaml` and used by no case |
| a `$jig/regex` matching any value, which claims only that the field exists |
| a `$jig/regex` of `.+`, which `$jig/notEmpty` says directly |
| an `exists` assertion declaring `metadata.generation`, `metadata.resourceVersion`, or an `observedGeneration` anywhere under `status` |

Warnings do not fail: a suite that works is not broken because one pattern is lazy. `--deny-warnings`
disagrees, which is usually what CI wants.

The cluster advances those counters on its own schedule: `generation` goes up whenever anything rewrites the spec, including a controller that restarts pods by annotating their template once a mounted ConfigMap or Secret settles.
A pinned value then passes or fails by timing.
Assert what the rewrite produced instead.
`uid`, `creationTimestamp` and `selfLink` are not reported, because a pinned value fails on every run, and neither is `managedFields`, which can be a deliberate claim about who wrote a field.

What it deliberately does **not** do is judge whether an assertion is *meaningful*. The cases worth
catching are not statically visible — a shell script that greps for a string, an assertion on a field
that is always present — and proving an assertion can fail wants a mutation against a real cluster,
which is not lint. The visible slices are the pattern and counter checks above.

One limit worth knowing: with no cluster there are no [cluster facts](#cluster-facts), so a task or a
namespace label conditioned on one takes its false branch. That bounds what lint can see; it is not a
claim the branch is dead.

Each case is rendered under its dimensions' default values only, without `default_preset`, so a manifest or path that only another value reaches is not checked.

A `program:`, helm `values:` or `$jig/fromFile` path is rendered before it is checked, as the run renders it.
A task's `vars:` render as a placeholder naming the binding, as in `jig render`.
A path is not checked when it renders differently depending on the cluster facts, the namespace or a task's `vars:`, or does not render at all, as with an environment variable lint's process does not have; the run reports what it resolves to.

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

`--expanded` is how you find out what a case costs before paying for it, and whether a selector or
a preset narrowed anything. `(default)` marks the combination a plain `jig run` picks.

Each combination is printed as **exactly one `--set` value**: comma-separated `name=value` pairs, no
spaces, so a line pastes after `--set` with nothing to transform and no shell quoting. The example in
the hint is the *default* combination, which is the only place the defaults appear as flags rather
than as a marker in a list. Without `--expanded` the listing is case names and the same hint, one
level simpler.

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

`used by` is read from each case's own `dimensions:` list, so a dimension declared in `jig.yaml` and
used by **no case** says so — which is the only way to notice one that has gone stale. An `image`
dimension shows its custom image beside the version when it has one.

Takes `--config`, `--test-directory`.

### Exit codes

| Code | |
| --- | --- |
| `0` | everything passed; for `jig lint`, no errors, and no warnings under `--deny-warnings` |
| `1` | a combination failed, `jig lint` found an error, including a `jig.yaml` or scenario file that does not load, or `jig render` found a manifest that does not render or parse |
| `2` | jig refused to start: the command line is wrong, a command other than `jig lint` cannot load `jig.yaml` or a scenario file, a `--set` names a dimension or value that is not declared, the case does not exist or there are no cases, the kubeconfig cannot be read, the cluster [does not serve a kind](#a-kind-the-cluster-does-not-serve) the run applies, a [cluster-scoped name](#cluster_scoped) does not vary per combination, or when the run starts the kubeconfig's exec plugin or token file gives no credential, the API server rejects the credential (401 or 403), or it presents a certificate the kubeconfig does not accept (an unknown CA, expired, or not valid for the server's name) |
| `3` | `jig run` stopped on [a failure that is not the test's](#a-failure-that-is-not-the-tests), or the API server did not answer when the run started |
| `130` | `jig run` was interrupted by Ctrl+C or SIGTERM |

`1` is kept for a red result, so a CI job can tell a broken product from a suite that never ran, which exits `2` with nothing created in the cluster.
`3` is for a CI job that retries a run the environment broke and reports a red one.
At startup the API server is asked for `/version` the same way as after a failed combination, and only a server that gives no answer exits `3`.
One that answers but refuses to list its API groups, rejects the credential or presents a certificate that is not accepted exits `2`, and so does a kubeconfig whose exec plugin or token file gives no credential, because a retry would fail the same way.
After a failed combination, a credential that is rejected or cannot be got, or a certificate that is not accepted, [stops the run](#a-failure-that-is-not-the-tests) and exits `3`, the same as a server that does not answer.
An APIService whose backend is down does not stop a run from starting, since startup lists the API groups without asking any of them for its kinds.
A request the API server answers with 429, 503 or 504 is retried three times over about two seconds, longer only when the server's `Retry-After` asks for it, before it fails.
A run that stopped after some combinations had already failed exits `3`, because the combinations it did not start have no result.
An interrupt exits `130` whatever else happened.

## Reading the output

### The startup block

What the run decided before it started:

```text
cluster        k3d-jig (https://0.0.0.0:37967/)
run            jig.stackable.tech/run=4a4abc57
cluster facts  openshift=false (detected)
plan           6 cases, 13 combinations
```

`run` is the label selector for everything the run creates, which is how to [delete what it left behind](#teardown-and-kept-namespaces).

`plan` is what the run is about to do, after `--case`, `--set`, `--preset` and each case's own
selectors have been applied. It appears even when it says `1 case, 1 combination`, because the
question it answers is whether your narrowing did what you meant.

An `added` line appears for each `--add` and a `custom image` line for each `--image`, since a value the suite does not declare is a run of something the suite does not cover.

`preset`, `assertions` and `cleanup` lines appear only when they are not the default, since those
three change what a green run means. Cluster identity is unconditional and first, being the one that
makes a run destructive in the wrong place.

### A kind the cluster does not serve

After the startup block and before any namespace is created, jig refuses the run if a case applies a kind the cluster does not serve, which usually means the operator providing it is not installed:

```text
the cluster does not serve kinds this run applies:
  KafkaCluster (kafka.stackable.tech/v1alpha1) in kafka.yaml (case smoke, task install-kafka)
```

Install the operator or CRD for each kind listed, or correct the document's `apiVersion` or `kind` if it is a typo or names a version the operator does not serve.
The path is relative to the case directory.

The kinds come from the manifest files the run applies, rendered for each combination the run executes, so a kind that only a dimension value or an `if:` this run does not reach would apply is not checked.
The check refuses only when it knows nothing in the case could install the kind before the document applies it, so a kind is not checked when one of these can run first:

- a `CustomResourceDefinition` the case applies for that group, version and kind;
- a `helm:`, `run:` or `assert:` step, since jig cannot see what a chart or a command installs;
- a manifest file that does not render before the run, such as one reading `{{ vars.* }}`.

"First" means earlier in the same task, or in any task that does not need the document's task through `needs:`, directly or through another task.
A kind discovery cannot answer for, such as when the request is refused, is let through.

Something in the run can make a kind servable in a way the check cannot see: an operator a task deploys through `manifests:` registers its own CRDs once it is running, an APIService adds the kinds of an aggregated API, and a Flux HelmRelease installs whatever CRDs its chart carries.
List such a kind under [`unserved_kinds.allow`](#unserved_kinds) and the check lets it through.

Only applied documents are checked.
An assertion, `patch:` or `vars:` on a kind the cluster does not serve is not caught here, and fails when its task reaches it.

### A failure that is not the test's

Some failures say nothing about the combination that hit them and would repeat in every one still to run.
When a combination fails that way, the run stops:

```text
[1/2] STOPPED: helm release 'minio' could not connect: dial tcp 127.0.0.1:9: connect: connection refused; no further combination starts
[2/2] skipped: run stopped: variant=b
...
run stopped: helm release 'minio' could not connect: dial tcp 127.0.0.1:9: connect: connection refused
  It would fail what is left the same way, so jig did not start 1 combination
```

Two things count, and nothing else does:

- **The cluster does not answer.** After any combination fails, jig asks the API server for `/version`, which every identity may read, three times over about 6s. If every attempt fails, whether the server is unreachable, rejects the credential, presents a certificate that is not accepted or gives no answer within 10s, or the kubeconfig gives no credential, the cluster cannot run what is left.
- **Helm could not fetch the chart** for a `helm:` step with `repo:`, or with an `oci://` chart: the line of its error that names the repository's or registry's host carries `dial tcp`, which covers a name that does not resolve and a connection refused or timed out, or a TLS handshake timeout. A chart on disk never counts, and neither does an error saying the install or upgrade failed or that a webhook could not be called, because those come from the cluster, often from an operator under test that is not up yet. It does not count when `repo:` or `chart:` is templated either, because the address could then differ between combinations.

Everything else stays a test failure, because stopping on a failure that was the test's would hide the results of everything not yet run.
That includes an HTTP answer from a chart repository, such as a 404 or a chart version it does not have, a pod whose image cannot be pulled, and a refusal from an admission policy, any of which a dimension value can cause.

Combinations already running when the run stops finish and are reported as usual.
Those not yet started are `skipped` with the reason `run stopped`, and cases not yet started do not run.
The run exits 3 (see [Exit codes](#exit-codes)), and `--report-json` has a top-level `stopped`: `null` on a run that did not stop, otherwise its `reason` and `cases_not_started`, the cases that have no entry under `cases` because the run never reached them.

A cluster that cannot be reached when the run starts stops it before anything is created, naming the cluster from the startup block, and also exits 3.
`--report-json` and `--report-junit` are still written: the JSON has an empty `cases`, `passed: false` and every case the run would have run under `stopped.cases_not_started`, and the [JUnit XML](#junit-xml) has one `<error>` testcase carrying the reason.
A run that [refused to start](#exit-codes), which exits 2, writes neither, since it has no run to report.

### While an assertion is still waiting

An assertion polls until it matches or its task deadline passes.
While it waits, jig prints what is wrong rather than only what it is waiting for:

```text
[   0.0s] [never-ready] assert StatefulSet/doomed
[   0.0s] [never-ready]   not yet: StatefulSet/doomed: status.readyReplicas is <missing>, expected 1
```

Nothing has failed at that point — the assertion may still come true. The line is repeated only
when the reason *changes*, so a value converging shows as progress (`<missing>`, then
`1, expected 2`) and a stuck one says itself once.

In the live view the same text replaces `waiting for StatefulSet/…` on the step, since the resource
being waited on is already the step's label.

This does not shorten the wait. An assertion that can never pass still runs to its task deadline —
jig cannot know a mismatch is final, because an object often sits unchanged for minutes while
something converges behind it, a pod pulling an image being the common case.

### What a failure says about the cluster

A failed assertion appends two things, and only when there is something to say:

- **`pods that are not ready`**, read off each pod's `containerStatuses`. Current state, so it
  cannot go stale. That matters because the kubelet backs an image pull off to five minutes, and a
  pod stuck for ten has no recent events at all.
- **`what the cluster reported`**: Warning events that last occurred within the past 60 seconds, for anything the pod list does not already cover.
  A complaint repeated on every reconcile stays, however long ago it first appeared.
  An operator refusing to reconcile creates no pod, so its complaint has nothing else to point at.

Older events are dropped, and so are events about a pod already listed above.
An assertion only fails at its deadline, so by then a namespace that came up normally carries minutes-old startup warnings, which say nothing about a field mismatch on a healthy object.
A converged namespace with a wrong value in it adds nothing here: the diff is the whole story.

Diagnostics are attached to the first failure in a file only. They describe the namespace, not an
assertion.

### Saving a failed namespace

`--dump-dir <path>` writes what a failed combination's namespace held before teardown can delete it.
Point CI's artifact upload at the directory, since a CI job usually deletes the cluster whatever `--cleanup` kept.

```text
<path>/<namespace>/
  namespace.yaml                        the case, run and dimensions, as the namespace's labels
  events.txt                            every event, Normal and Warning, oldest first
  resources/<Kind>.<group>.yaml         every object of every kind the namespace can hold
  logs/<pod>/<container>.log
  logs/<pod>/<container>.previous.log   only for a container that has restarted
  problems.txt                          only when something could not be saved
```

Each combination writes to its own namespace's directory, so `--all --parallel` needs nothing extra, and `--report-json` names the directory as `state_dump`, beside its `namespace`.
The failure report prints it as `state` under the namespace.

- It runs only when a task failed, and under every `--cleanup` mode, before the namespace is kept or deleted.
- An interrupted run saves nothing, because Ctrl+C starts teardown at once.
- **The directory can hold credentials.** Only Secrets are redacted: a Secret keeps its keys and loses its values, its `stringData` and every annotation except jig's own. Everything else is written as the cluster holds it, including env values in Pods and StatefulSets, ConfigMaps, custom resources, and whatever a container prints. Before uploading it anywhere others can read, make sure the tests keep credentials in Secrets and the product does not log them.
- `managedFields` and the `kubectl.kubernetes.io/last-applied-configuration` annotation are left out of every object.
- A log is the last 10,000 lines, and at most 4 MiB of them; past that the newest lines are missing and `problems.txt` says so. Init containers are included. A container that never started has no log and gets no file, and a previous log the kubelet has already discarded is named in `problems.txt` instead.
- Saving stops after 60 seconds and teardown goes ahead. What was written by then stays, and `problems.txt` says the rest is missing. The namespace, events and objects are written before the logs, so they are the parts most likely to be there.
- A kind that cannot be listed, or a log that cannot be read, is named in `problems.txt` and the output, and does not stop the rest.
- When the directory cannot be created, the output says so and the report has no `state` line, and `state_dump` is `null`.

Only the test's namespace is saved. The operator's own log lives in the operator's namespace, and jig does not know which operator a case tests.

### JUnit XML

`--report-junit <path>` writes the run as JUnit XML for a CI system that shows test results as rows, such as a GitHub Actions test reporter, GitLab's test report or Jenkins.
It is written wherever `--report-json` is: after an interrupt or a stop too, including a cluster that did not answer at startup, but not for a run that refused to start.

Each case is a `<testsuite>` and each combination a `<testcase>`, named by its dimensions as `name=value, name=value`, or by the case when it has none, with the case as its `classname`.
A task is not a testcase: tasks depend on each other, so one failure would show as a failed row followed by rows skipped because of it, and `--set` reproduces a combination, not a task.
The tasks are in the failure text instead.

| Combination | JUnit |
| --- | --- |
| `passed` | no child element |
| `failed` | `<failure>`, its `message` the first failed task and the first line of its error |
| `errored` | `<error>`, its `message` the first line of the error |
| `skipped` | `<skipped>`, its `message` the reason: `fail-fast`, `interrupted`, or `run stopped:` and why; its text is the task timeline when the combination had started, so an interrupted one shows what its cancelled task was waiting for |
| no outcome | `<error>` with the `message` `no outcome recorded`, so it never reads as a pass |

The text of a `<failure>` or `<error>` is the combination's section of the failure report without colour: the task timeline, every failed task's error and output, the namespace and whether it was kept, `state` under `--dump-dir`, and the `reproduce` command.
A passed combination whose namespace is still there names it in `<system-out>`, as the failure report does after the run.
`time` is the combination's `elapsed_seconds` from `--report-json`, and `0.000` for one that never finished, such as an errored or skipped combination.
Every `<testsuite>` has a `jig.stackable.tech/run` property, the [run id](#teardown-and-kept-namespaces), because `<testsuites>` cannot carry properties.
A `<testsuite>` and `<testsuites>` carry the sum of their testcases' `time`, which exceeds the wall clock when combinations ran in parallel.
When `--report-junit` and `--report-json` are both given and one cannot be written, the other is still written, and the error names every file that could not be.

A case a [stopped run](#a-failure-that-is-not-the-tests) never reached is a `<testsuite>` with one skipped `<testcase>` named after the case, where `--report-json` lists it under `stopped.cases_not_started`.
A run stopped before its first case also has a `<testsuite>` named `jig` with one `<error>` testcase named `startup`, whose `message` is `run stopped:` and the reason, so the document does not read as nothing but skipped rows.
A character XML 1.0 does not allow, such as U+FFFF or a control character in a dimension value, is written as U+FFFD, since XML cannot carry it even as a character reference.

### Traces / OpenTelemetry

`--otlp` exports the run as OpenTelemetry spans, so a failure can be read as a waterfall instead of scrollback.
Nested the way the run is:

```text
case some-fail                              15132ms
└── combination variant=a                    15132ms   ERROR
    └── task check                           15027ms   ERROR
        └── step manifests config.yaml       15027ms   ERROR
            └── assert ConfigMap/demo-config 15023ms   ERROR
```

The task took 15s because its assertion polled to the deadline.
Failures set the span status to error and propagate outward, so filtering a trace for errors finds the assertion, its step, its task and its combination.

**A failed assertion carries its own diff.**
`jig.diff` holds the rendered diff and `otel.status_description` says `assertion never matched`, so the trace answers "what was wrong" without going back to the terminal.

| Span | When |
| --- | --- |
| `case <name>` | the run; the root |
| `combination <dims>` | one set of dimension values |
| `task <id>` | a DAG node |
| `step <label>` | one action in a task |
| `assert <Kind>/<name>` | one asserted object, for as long as it is polled |
| `state_dump` | saving a failed namespace under `--dump-dir`; each thing it could not save is a `state_dump.not_saved` event on it |
| `cleanup` | the ordered teardown, which is usually the surprise; each delete it could not do is a `cleanup.warning` event on it |

Attributes use OpenTelemetry conventions where they exist — `test.suite.name`, `test.case.name`, `test.case.result.status`, `k8s.namespace.name`, `process.command_line`, `process.exit.code`, `file.path`, `file.directory`, `error.type` — and `jig.*` for the rest: `jig.case`, `jig.combination.index`, `jig.dimension.<name>` per dimension, `jig.task.id`, `jig.step.index`, `jig.step.label`, `jig.step.items`, `jig.resource.kind`/`jig.resource.name`/`jig.resource.api_version`, `jig.helm.release`, `jig.helm.chart`, `jig.var.name`, `jig.var.value`, `jig.condition`, `jig.skip.reason`, `jig.cancel.reason`, `jig.remains.window_ms`, `jig.wait.limit_ms`, `jig.elapsed_ms`, `jig.detail`, `jig.diff`.

**Every span below the case root names its case, its combination and its namespace.**
Filtering on `k8s.namespace.name` or `jig.combination.index` gathers one combination's whole subtree while the run is still going, which matters because a span reaches the collector when it ends and its parents stay open until the run finishes.
The case root carries neither: it is the parent of every combination, so it belongs to no single one.

Runner actions are span *events* rather than spans, since they are instants: `manifest.applying`, `manifest.applied`, `patch.applied`, `object.deleted` (one per object a `delete:` step took), `object.recreated`, `var.bound`, `assertion.retrying`, `remains.holding`, `remains.held`, `kind.waiting`, `kind.served`, `helm.installing`, `helm.installed`, `command.started`, `command.completed`, `assert.passed`, `task.skipped`, `task.cancelled`, `step.cancelled`, `task.condition_met`, `scenario.cancelled`, `namespace.empty`.
`command.failed` and `assert.failed` are events whose `error.type` repeats the name, and `assertion.failed` is the event for a failed assertion that has no span of its own.
A failed assertion span carries `error.type` `assertion_failed`, and a failed task span `task_failed`.

To look at one:

```bash
docker run -d --name jaeger -p 16686:16686 -p 4318:4318 jaegertracing/all-in-one:1.76.0
jig run --case some-fail --test-directory examples/failing/tests --all --otlp http://localhost:4318
# then open http://localhost:16686 and pick the service "jig"
```

`--otlp` with no value uses `OTEL_EXPORTER_OTLP_ENDPOINT`.
A bare base URL gets `/v1/traces` appended; a URL with a path of its own is used as given.
Spans left open by an interrupted run are closed on the way out, so Ctrl+C still produces a usable trace.
Export problems are reported through `tracing`, so `RUST_LOG=warn` reports a collector that is not listening.

### Seeing the failure output without breaking something

These cases fail on purpose, in 15-45s — except `shared-name` and `missing-crd`, which are refused at startup before anything runs.
They need a cluster but no CRDs, and they live outside `tests/` so a normal run never picks them up.
`unreachable-repo` also needs `helm`.

```bash
jig run --case broken      --test-directory examples/failing/tests   # report, skips, output
jig run --case exact-drift --test-directory examples/failing/tests   # $jig/exact, two failures
jig run --case regex-drift --test-directory examples/failing/tests   # $jig/regex diff
jig run --case stuck-pod   --test-directory examples/failing/tests   # cluster diagnostics
jig run --case crash-loop  --test-directory examples/failing/tests --dump-dir /tmp/jig-dump  # what --dump-dir keeps
jig run --case wont-hold   --test-directory examples/failing/tests   # a remains: window
jig run --case not-recreated --test-directory examples/failing/tests  # a delete: whose object stays gone
jig run --case cut-off     --test-directory examples/failing/tests   # an assert: the deadline ends
jig run --case nothing-generated --test-directory examples/failing/tests  # $jig/notEmpty
jig run --case wrong-property --test-directory examples/failing/tests  # inside a parsed document
jig run --case wrong-element --test-directory examples/failing/tests  # a list element picked by a selector
jig run --case nested-drift --test-directory examples/failing/tests  # a declared mapping or list
jig run --case wrong-level --test-directory examples/failing/tests  # $jig/lines on a short line
jig run --case shared-name --test-directory examples/failing/tests  # the cluster-scoped name check
jig run --case missing-crd --test-directory examples/failing/tests  # a kind the cluster does not serve
jig run --case crowded --test-directory examples/failing/tests --all --parallel 6 --cleanup always  # 30 combinations
jig run --case some-fail   --test-directory examples/failing/tests --all --parallel 2
jig run --case unreachable-repo --test-directory examples/failing/tests --all  # a failure that stops the run
```
