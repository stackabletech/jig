# bbq language reference

Everything you can write in a bbq test, and everything you can pass on the command line.

This is the reference for someone *writing a test*. Why bbq is shaped this way is in
[DECISIONS.md](../DECISIONS.md); how to convert a kuttl+beku suite is in
[migrating-an-operator.md](migrating-an-operator.md); how to work on bbq itself is in
[AGENTS.md](../AGENTS.md).

- [Layout](#layout)
- [`bbq.yaml`](#bbqyaml)
- [The scenario file](#the-scenario-file)
- [Steps](#steps)
- [Assertions](#assertions)
- [Matchers and directives](#matchers-and-directives)
- [Templating](#templating)
- [Cluster facts](#cluster-facts)
- [Command line](#command-line)
- [Reading the output](#reading-the-output)

## Layout

```
tests/                        # --test-directory, defaults to ./tests
├── bbq.yaml                  # --config, defaults to <test-directory>/bbq.yaml
└── zk-smoke/                 # one directory per case
    ├── zk-smoke.yaml         # the scenario file: same name as the directory
    ├── zookeeper.yaml        # manifests and assertions, referenced by steps
    ├── setup/
    │   └── limit-range.yaml
    └── test_zookeeper.py     # programs, referenced by steps
```

A directory under the test directory is a case if it contains `<dirname>.yaml`. Nothing else
registers a case, and there is no list to keep in sync.

`manifests:` and `program:` resolve against the *case* directory. A shell command's paths do not:
`run: ./check.sh` executes wherever bbq was started, not in the case directory. That inconsistency
is a known wart, not a design — do not write a relative path in a shell command.

Each combination gets its own namespace, `bbq-<case>-<random>`, labelled
`app.kubernetes.io/managed-by=bbq`. That label is how you clean up after an interrupted run:

```bash
kubectl delete ns -l app.kubernetes.io/managed-by=bbq
```

## `bbq.yaml`

The operator-repo equivalent of `tests/test-definition.yaml`. Four keys, all optional, and an
unknown one is an error.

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

**Use snake_case for every const and dimension name.** `consts.zookeeper_version` works in a
template; `consts['zookeeper-version']` is what a hyphen costs you.

A name declared as both a const and a dimension is rejected. Templates reading `consts.<name>`
would ignore the dimension entirely, so every combination would render identically and all of them
would pass without testing anything.

### `consts:`

A flat `name: value` map of strings, read as `{{ consts.<name> }}`. Not varied by the run.

### `dimensions:`

What the run varies. Three forms:

| Form | Declares | Values |
| --- | --- | --- |
| `type: bool` | a flag | `true`, `false`; default `false` |
| `type: image` | a product version | from `values:`, `default:` required |
| neither, just `values:` | anything else | from `values:`, `default:` required |

An **image** dimension is read as two fields rather than one string:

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

`custom_image` is always present, `null` when not declared, so a template can test it without a
defined-check. kuttl's packed `"3.9.5,oci.stackable.tech/..."` string is rejected rather than
parsed.

**Keep `values:` in version order.** The `last` selector is positional, not a semver comparison.

### `presets:`

A named way to run the suite. `set:` pins dimensions, `cases:` narrows which cases run, and
`default:` is an expression applied to every dimension a case uses that `set:` does not name:

```yaml
smoke_latest:
  cases: [zk-smoke]
  default: last       # pin everything to its newest value
```

Without `default:`, dimensions the preset does not pin expand across all their values. `last` is
the only expression.

`default_preset:` names one to use when `--preset` is not passed. It pins dimensions; it does not
turn a plain `bbq run` into a matrix run — only `--all` or an explicit `--preset` does that.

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

Two top-level keys, `dimensions:` and `tasks:`. An unknown one is an error.

### `dimensions:`

Which of the config's dimensions this case expands over. A case that names none runs once.

An entry is a bare name, or a name with a selector so the *case* can narrow a dimension the config
declares once:

```yaml
dimensions:
  - zookeeper_version: last
```

`last` is the only selector, and an unknown one is an error rather than a silent "take everything".
A `--set` from the command line beats a selector: whoever is running is being more specific than
the case was.

### `tasks:`

A DAG, not a list — `needs:` decides what may run, and a task whose dependency failed is skipped.

**Tasks do not run concurrently.** Everything whose dependencies are done runs in one pass, one
after another, sorted by id. So two independent tasks are ordered by their names, and `--parallel`
is about dimension combinations, not tasks. Do not rely on the alphabetical order — write the
`needs:` if the order matters.

| Key | | |
| --- | --- | --- |
| `id:` | required | unique within the case |
| `needs:` | list of task ids | default empty |
| `timeout:` | duration | default `--timeout` (`5m`) |
| `if:` | Tera expression | task runs when it is truthy |
| `vars:` | map | values read out of the cluster before the steps run |
| `steps:` | list | required |

A **duration** is digits with a unit, concatenated: `30s`, `10m`, `1h30m`. A bare number is an
error.

The task timeout is the deadline for everything in it — every assertion, every retry, every
`remains:` window. A step's own `timeout:` can only shorten that; a step never outlives its task.

**`if:`** is the body of a Tera `{% if %}`, so it sees the whole template context and is most often
a fact: `if: facts.cluster.openshift`. A task skipped by its condition does **not** skip its
dependents — a conditional skip is not a failure. A task that *fails* does skip them.

The output says which way the condition went, both ways: `Skipped: condition '...' is false`, and
`running: condition '...' is true`.

### `vars:` — read a value out of the live cluster

A task declares what it needs to read; its steps get it as `{{ vars.<name> }}`.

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
| `field:` | dotted path into the resource |

**The field path is the one bbq's diffs print** — dotted, a quoted segment when it contains a dot,
`[n]` for an array index: `data."zoo.cfg"`, `status.ingressAddresses[0].address`. A path copied out
of a failure can be pasted into a binding.

Bindings are per *task*, and each one polls until the field is readable, bounded by the task
deadline. A missing field names the keys that *are* there. Every bound value is printed.

Declare it again in a later task rather than expecting it to carry: re-reading is usually what you
want, since the pod in between may have been destroyed and recreated.

## Steps

A step has exactly one of `manifests:`, `run:` or `assert:`, plus optional `timeout:` and
`remains:`.

```yaml
steps:
  - manifests: app.yaml
  - manifests: paused.yaml
    remains: 30s
  - run: kubectl -n {{ namespace }} delete pod test-zk-server-default-0
  - assert: kubectl -n {{ namespace }} wait --for=condition=available zookeepercluster/test-zk --timeout=0
```

Steps within a task run in order.

### `manifests:`

Apply every document in the file that is not an assertion, and poll every document that is. Apply
and assert documents interleave in the order they appear in the file.

### `run:` and `assert:`

`run:` executes once; exit 0 passes. `assert:` retries until it exits 0 or the deadline passes.

Both take either a shell command as a string, or a mapping to run a program inside a pod:

```yaml
- assert:
    program: test_zookeeper.py     # relative to the case directory, like manifests:
    pod: zk-test-helper-0
    container: zookeeper           # only when the pod has more than one
    args: ["-n", "{{ namespace }}"]
```

| Key | |
| --- | --- |
| `program:` | required, resolved against the case directory |
| `pod:` | required |
| `container:` | only when the pod has more than one |
| `args:` | list, default empty |

bbq copies the file in, marks it executable and runs it, so the kernel picks between a shebang and
an ELF header. **Nothing reads the file's contents** — a compiled binary is as valid as a shell
script, and the only check bbq makes is that the file exists. `bbq render` makes that check too, so
a typo'd filename does not cost a cluster round-trip.

bbq owns the path inside the pod, and `args` is a list, so nothing has to think about shell quoting.
The copy happens on every run. A failed copy and a failed program report differently.

Shipping extra data files alongside the program is not supported. A program that needs one has to
`kubectl cp` it itself.

**When you use a shell command, prefer `--timeout=0` on `kubectl wait`.** bbq's `assert:` already
owns the retrying and the deadline; declaring a second timeout inside the command means two
deadlines that can disagree.

### `timeout:`

Shortens the deadline for this step alone. The task deadline still applies.

### `remains:` — the claim has to keep being true

Every other assertion polls until it matches and then passes, which only ever proves a state was
*reached*. `remains:` proves it *stayed*.

```yaml
- manifests: paused-assert.yaml
  remains: 30s
```

On a `manifests:` step it holds *every* assertion in the file at once — "for the next 30 seconds all
of this stays true". On an `assert:` step the command has to keep exiting 0. It is **rejected on a
`run:` step**, which executes once.

Running out of the task deadline mid-window is a failure, not a pass. The failure says which
happened: `held for 10.0s of 20.0s, then stopped matching`, with the diff from the moment it broke,
or a message naming the task deadline.

**It samples, it does not observe.** Checks run at `--poll-interval`, so a regression that persists
is caught and one shorter than the interval is caught only by luck.

**When you need it:** the tell is an assertion whose expected value is unchanged from the previous
step's. `replicas: 0` after a step that already set replicas to zero matches on the first poll, so
without a window it passes before the operator could have acted at all — an operator ignoring
`reconciliationPaused` entirely would pass it.

## Assertions

An assertion is a YAML document in a manifest file carrying the label
`bbq.stackable.tech/assertion`. Everything else in the file is applied to the cluster.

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
# Polled — the label is stripped before matching
apiVersion: v1
kind: ConfigMap
metadata:
  name: my-config
  namespace: "{{ namespace }}"
  labels:
    bbq.stackable.tech/assertion: exists
data:
  key: value
```

Two values:

- **`exists`** — poll until the declared fields match, or the deadline passes.
- **`absent`** — poll until the named resource is gone (kuttl's `*-errors.yaml`). Matches on name
  only; declaring fields is an error, since silently ignoring them would be a false pass.

Any other label under `bbq.stackable.tech/` is rejected. A near-miss would otherwise be
server-side applied against live resources.

### Matching is a subset match

Fields the live resource carries but the assertion does not declare are ignored. Declare a field
when being wrong about it would otherwise go unnoticed, not because it is there.

**Lists are matched by identity where Kubernetes declares one.** bbq reads
`x-kubernetes-list-map-keys` from the API's own schema, so `env` matches by `name` and `ports` by
`containerPort` *and* `protocol` together — declare one entry and its position does not matter. A
list the schema calls atomic (`command`, `args`) keeps positional matching, which is correct there:
position is the meaning.

**All the assertions in one file are evaluated, even after one has failed.** Three typos cost one
run, not three. The first failure normally spends the deadline, so the ones after it get a single
attempt — anything the cluster already satisfies still matches, and anything that does not is a
mistake you wanted to hear about.

## Matchers and directives

`$bbq/` is a reserved prefix. An unknown directive is an error, and a directive in a document *not*
labelled as an assertion is an error too, since it would otherwise be applied to the cluster.

### `$bbq/exact` — a sibling key

`$bbq/exact: true` inside a mapping makes *that mapping* exact: keys the resource carries but the
assertion does not declare become mismatches.

```yaml
data:
  $bbq/exact: true
  ZOOKEEPER_HOSTS: "test-zk-server-default:2282"
  ZOOKEEPER_CHROOT: "/znode-a1b2c3"
```

**Not inherited.** A nested mapping opts in with its own sentinel. This is what keeps `metadata`
usable — it carries a uid and a resourceVersion nobody wants to declare.

Does not currently apply to arrays.

### `$bbq/regex` — replaces a value

For a value only knowable at run time, where the shape is the claim:

```yaml
data:
  ZOOKEEPER_CHROOT: {$bbq/regex: '^/znode-[0-9a-f-]+$'}
```

The pattern must match the value **whole**: it is compiled as `^(?:<pattern>)$`, so a pattern cannot
under-constrain by matching a substring. Anchors you write yourself stay harmless.

**Single-quote the pattern.** `'3\.9\.[0-9]+'` is fine; the double-quoted `"3\.9\.[0-9]+"` is a YAML
parse error, because `\.` is not a valid escape in a double-quoted scalar.

The braces are plain YAML flow style, not bbq syntax — an indented block mapping is the same
document.

### `$bbq/lines` — replaces a value

Each entry must appear as a **complete line** of the value. For a generated config file where a
handful of lines are the claim and the rest moves with the product:

```yaml
data:
  jvm.config:
    $bbq/lines:
      - "-Xms3276m"
      - "-Xmx3276m"
```

Order-independent, and the lines need not be adjacent — neither is part of the claim. Trailing
whitespace in the file is ignored; leading whitespace is not, since indentation is part of a line in
YAML or XML.

A failure names the declared line and the nearest line the file actually has, which is almost always
the same key with a different value.

Not a substitute for `$bbq/regex`: a claim about the *shape* of a value is still a pattern.

### Rules that apply to both matchers

A matcher **is** the value, so it must be a mapping's only key. Sibling keys are rejected at parse
time — there would be nothing for them to mean. Note the asymmetry with `$bbq/exact`, which is a
*sibling* key flagging the mapping it sits in.

Both are validated when the file is parsed, so a broken pattern or an empty line list fails at load
rather than polling to the task deadline first. `bbq render` catches them without a cluster.

## Templating

Manifest files are rendered with [Tera](https://keats.github.io/tera/docs/), then parsed.

| Variable | |
| --- | --- |
| `{{ namespace }}` | this combination's namespace |
| `{{ consts.<key> }}` | from `bbq.yaml` |
| `{{ dimensions.<key> }}` | this combination's value; `.version` / `.custom_image` for an image dimension |
| `{{ facts.cluster.<key> }}` | detected properties of the cluster |
| `{{ vars.<name> }}` | this task's `vars:` bindings |
| `{{ env.<VAR> }}` | environment; empty string when unset, which is falsy in a conditional |

**Scenario files are parsed as YAML *before* templating** — the opposite way round from manifests,
which are templated and then parsed. Each step's strings are rendered individually. So Tera control
flow in a scenario file only survives inside a block scalar:

```yaml
# Fine: the template is inside a value.
- run: >
    kubectl -n {{ namespace }} get pods

# A YAML parse error: the template is structure.
{% if facts.cluster.openshift %}
- run: oc adm policy ...
{% endif %}
```

Interpolation (`{{ ... }}`) inside a value works everywhere. Control flow (`{% ... %}`) only works
in a manifest file. In a scenario file, use a task's `if:`.

## Cluster facts

A dimension is something a run *varies*; a fact is something the run *finds*. A run cannot choose to
be on OpenShift, so it is not a dimension — declaring it as one made every case expand over a value
half of which could never be true.

| Fact | Detected from |
| --- | --- |
| `openshift` | an `*.openshift.io` API group |

Read as `{{ facts.cluster.openshift }}`, most often in a task's `if:`. Detected values are printed
in the startup block.

`--fact openshift=true` overrides one, which is how the OpenShift path gets exercised without an
OpenShift cluster; the startup line says which of the two happened. An unknown name is an error
rather than a silently inert flag: `--fact openshfit=true` reports
`unknown fact 'openshfit' — bbq knows: openshift`.

## Command line

`--config` defaults to `<test-directory>/bbq.yaml` and `--test-directory` to `tests`, so in an
operator repo with one operator, `bbq run --all` needs no flags at all.

### `bbq run`

| Flag | Default | |
| --- | --- | --- |
| `--case <name>` | all cases | run one case |
| `--all` | | run every dimension combination |
| `--preset <name>` | `default_preset` | pin dimensions and narrow cases; implies `--all` for what it does not pin |
| `--set <k>=<v>` | | pin one dimension, repeatable; `last` is understood |
| `--fact <k>=<v>` | | override a detected cluster fact, repeatable |
| `--parallel <n>` | `1` | combinations of one case to run at once |
| `--fail-fast` | off | stop on the first failure |
| `--timeout <dur>` | `5m` | default task deadline |
| `--poll-interval <dur>` | `5s` | how often an assertion is re-checked |
| `--cleanup <when>` | `on-success` | `always`, `on-success`, `never` |
| `--cleanup-timeout <dur>` | `10m` | for the ordered teardown, including waiting for the namespace |
| `--progress <mode>` | `auto` | `auto` is a live block on a terminal; `plain` is one line per event, which is what CI wants |
| `--color <when>` | `auto` | `auto` respects `NO_COLOR`; `always`, `never` |
| `--verbose` | off | keep output from passing tasks in the failure report |
| `--report-json <path>` | | machine-readable results; a file, so it cannot interleave with live output |
| `--log-json <path>` | | one JSON object per event (NDJSON), for `jq` and lnav |
| `--no-assertions` | off | demo mode: apply everything, assert nothing |
| `--config <path>` | `<test-directory>/bbq.yaml` | |
| `--test-directory <path>` | `tests` | |

`--cleanup` keeps a failed namespace by default: bbq runs against throwaway clusters, and a failure
is exactly when you want to look at the pods. Which also means **a failing run leaves a namespace
behind** — see the `kubectl delete ns -l` line under [Layout](#layout).

`--parallel` does not cross case boundaries: a run of several cases finishes one before starting the
next, so it only overlaps the combinations *within* a case.

Ctrl+C tears down what the run created rather than leaking it. A second Ctrl+C exits immediately,
since teardown can hang on the very namespace you are trying to escape. SIGTERM does the same, which
is what a killed CI job sends.

### `bbq render`

```bash
bbq render --case zk-smoke --test-directory tests/zookeeper
```

The cluster-free check on a case. It renders the templates and then puts every manifest through the
same parser `run` uses, so it catches a malformed assertion label, an `absent` assertion declaring
fields, an unknown or broken `$bbq/` directive, and a `program:` that does not exist. It stops at
the first bad file rather than collecting every error, since each rerun is instant.

What it cannot tell you is whether the fields you declared match a live object. That needs a
cluster.

Takes `--case` (required), `--set`, `--config`, `--test-directory`.

### `bbq list cases`

```bash
bbq list cases --test-directory tests/zookeeper --expanded
```

Takes `--case`, `--expanded` (show every dimension combination), `--preset`, `--config`,
`--test-directory`.

## Reading the output

### The startup block

Everything the run decided before it started, with a blank line under it:

```
cluster        k3d-bbq (https://0.0.0.0:37967/)
cluster facts  openshift=false (detected)
```

`preset`, `assertions` and `cleanup` lines appear only when they are not the default, since those
three change what a green run means. Cluster identity is unconditional and first: it is the one that
makes a run destructive in the wrong place.

### What a failure tells you about the cluster

A failed assertion appends two things, and only when there is something to say:

- **`pods that are not ready`** — current state, read off each pod's `containerStatuses`. Cannot go
  stale, which matters because the kubelet backs an image pull off to five minutes and a pod stuck
  for ten has no recent events at all.
- **`what the cluster reported`** — Warning events from the last 60 seconds, for anything the pod
  list does not already cover. An operator refusing to reconcile creates no pod, so its complaint
  has nothing else to point at.

Older events are dropped, and so are events about a pod already listed above. An assertion only
fails at its *deadline*, so a namespace that came up normally is carrying minutes-old startup
warnings by then, and printing those as the cause of a field mismatch was actively misleading. A
converged namespace with a wrong value in it adds nothing here, which is right: the diff is the
whole story.

Diagnostics are attached to the *first* failure in a file only. They describe the namespace, not an
assertion.

### Seeing the failure output without breaking something

These cases fail on purpose, in 15-30s, and need a cluster but no CRDs. They live outside `tests/`
so a normal run never picks them up.

```bash
bbq run --case broken      --test-directory examples/failing/tests   # report, skips, output
bbq run --case exact-drift --test-directory examples/failing/tests   # $bbq/exact, two failures
bbq run --case regex-drift --test-directory examples/failing/tests   # $bbq/regex diff
bbq run --case stuck-pod   --test-directory examples/failing/tests   # cluster diagnostics
bbq run --case wont-hold   --test-directory examples/failing/tests   # a remains: window
bbq run --case some-fail   --test-directory examples/failing/tests --all --parallel 2
```
