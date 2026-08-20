# Migrating an operator repo from kuttl + beku to jig

Written after ZooKeeper (5 cases, 2026-08-09). Trino, HDFS, Hive, Kafka, NiFi, Druid and Superset
still to go, so the mistakes made once are written down here rather than rediscovered.

This is the procedure. The reasoning behind each rule is in the commit that introduced it.

## Rule 1: migrate from the operator checkout, never from `dump/`

`jig/dump/` is a 2026-03-10 snapshot of somebody's *working tree*. Its ZooKeeper
`test-definition.yaml` pins `3.9.4,oci.stackable.tech/sandbox/zookeeper:3.9.4-lars-debug-1`, a
local debug image that never existed upstream. `zk-smoke` was migrated from it and silently lost
two assertion files added upstream in May, ~1000 lines. `logging` was migrated from the live repo
and was fine, so provenance is mixed *within one migration* and cannot be assumed per case.

The Trino dump is worse: missing the whole `spark/` and `delta/` test directories, two smoke
assertion files, and with 20 files changed including `test-definition.yaml`.

Before starting:

```bash
cd ~/dev/stackable/<operator>-operator
git fetch origin && git rev-list --count HEAD..origin/main   # must be 0
diff -rq ~/dev/stackable/jig/dump/<operator>-tests/ tests/   # expect noise; read it
```

`dump/` stays useful as reference material for design questions. It is not a migration source.

## Rule 1b: the checkout's tests can be ahead of the operator you are running

Rule 1 says migrate from the checkout. The checkout is `main`, and the cluster is running a
*release* — so a test can be correct, ported correctly, and still fail because it tests behaviour
the deployed operator does not have yet.

Hive `smoke` 2026-08-17: `test_metastore.py` creates a table at an `s3://` location and the port
failed with

```text
MetaException: Got exception: org.apache.hadoop.fs.UnsupportedFileSystemException
No FileSystem for scheme "s3"
```

which reads like a broken port. It is not. `fix: Register the s3:// scheme when an S3 connection is
configured (#736)` landed 2026-08-07, after 26.7.0, and 26.7.0 is what the cluster runs.

Before blaming the port:

```bash
cd ~/dev/stackable/<operator>-operator
kubectl get deploy -A -o jsonpath='{range .items[*]}{.metadata.name}{"\t"}{.spec.template.spec.containers[0].image}{"\n"}{end}' | grep <operator>
git log --oneline -S "<the thing that is missing>" -- rust/
git merge-base --is-ancestor <commit> <release-tag> && echo "in the release" || echo "after it"
```

Keep the test. A port that drops an assertion to go green against an older operator is a port that
silently tests less than upstream does, and nothing later will say so. Record which operator version
the case needs instead.

## Rule 2: a migration is not a transcription

A 1:1 port is the *floor*, not the goal. Two things are expected as output of every migration
alongside the ported files, and both are easiest to see while the tests are fresh in your head:

### A list of jig features the test wanted and did not have

Judge this on two axes, and weight the second higher: is it nicer to **write**, and is it nicer to
**read**? A test is read far more often than it is written, usually by someone debugging a failure
at an unhelpful hour who did not write it.

The reliable signal is shell. **Every `run:` step is either legitimately imperative — exec into a
pod, run a product-specific script — or a missing jig feature.** Count them; the ratio is the
health metric for a migration. Real examples from ZooKeeper:

- `cluster-operation` expresses "stop the cluster" as
  `run: kubectl patch ... -p '{"spec":{"clusterOperation":{"stopped":true,...}}}'`, three times.
  The reader parses JSON inside YAML inside shell to recover a one-word intent. That is the whole
  argument for a `patch:` step, and it is a readability argument before it is an ergonomics one.
- `delete-rolegroup` re-declares a 35-line CR to drop one rolegroup, because server-side apply
  cannot take a fragment. Correct, but the *diff* is the point of the test and it is invisible.
- `check-overrides` is three `kubectl get ... | yq -e '...'` one-liners. Nothing about the intent
  survives into the file.
- Upstream's `14-assert.yaml.j2` is the extreme case: 647 lines of shell whose intent is "this map,
  exactly". That single observation is what put `exact:` matching at the top of the TODO.

Write findings into the work list as you go, with the test that motivated them. A feature request with a
concrete test attached gets built; an abstract one does not.

### A judgement on whether the tests are any good

Porting faithfully preserves gaps, and the gaps do not announce themselves. Ask:

- **What would still pass if the product were badly broken?** ZooKeeper's suite asserts every
  Kubernetes object thoroughly and never checks that a quorum formed, so three servers that never
  found each other and each came up standalone pass everything.
- **Does each assertion check behaviour or shape?** `status.readyReplicas: 2` is shape. A client
  connecting and reading back what it wrote is behaviour. Both have their place; a suite of only
  the first is testing the operator's arithmetic, not the product.
- **For every dimension, which assertion distinguishes its values?** If none, the dimension
  multiplies cluster time without adding coverage. ZooKeeper runs four combinations of
  `use_server_tls` × `use_client_auth_tls` whose only distinguishing assertion is a Service port
  number changing 2181 → 2282. That is 4× the wall clock for a port number.
- **Is anything asserted that the operator itself sets?** Waiting for a condition the operator
  writes and then asserting that condition is the operator confirming its own opinion. Pair it with
  an independent observation (`cluster-operation` does this correctly: it asserts `replicas: 0`
  next to the condition).
- **Was the assertion already true when it was made?** If so it proves nothing about the step that
  precedes it. Trino and ZooKeeper both pause reconciliation and then assert `replicas: 0`, which
  the preceding *stop* already achieved — so the assertion matches on the first poll and an operator
  that ignored the pause entirely passes. The tell is an assertion whose expected value is unchanged
  from the previous step's.
- **Does an environment variable decide what the test asserts?** Upstream gates the whole Vector
  sidecar on `VECTOR_AGGREGATOR` being set, in every case, so nothing in the matrix shows it and an
  ordinary CI run asserts a different suite from a nightly one. Split the variable's two jobs: a
  *value* from outside the run is fine, its *presence* used as a hidden switch is not. Then decide
  where the feature belongs — usually one case that always has it on, rather than a branch in six
  files that is invisible either way.
- **The test declares two variants. Does anything tell them apart?** A case that sets up rolegroup
  A one way and rolegroup B another, then asserts only what the two have in common, has paid for
  both and tested one. Trino's `logging` does this: one rolegroup configures logging through the CR
  and the other points at a custom ConfigMap, both produce log output, and the aggregator counters
  are satisfied either way — so an operator that ignored `custom.configMap` entirely passes. The
  distinguishing fact was one volume reference, visible in `kubectl get sts -o json` in ten seconds.
  Look for the field that is *different* between the variants, not the outcome they share.
- **Does "ready" mean "working" for this product?** `readyReplicas` is a probe passing, not a
  cluster that formed. A Trino worker registers with its coordinator around twelve seconds after its
  pod goes ready; ZooKeeper servers can each come up standalone without finding a quorum. If a step
  claims the cluster is back, it needs an observation from the product, not from the StatefulSet.
- **For every field you add: would anything else notice if it were wrong?** This is the rule for
  deciding what goes in, and it cuts both ways. A field whose wrongness crashes the pod is already
  covered by `readyReplicas`. A field that is a default nobody chose only fails when the upstream
  default moves. What earns a line is the field that leaves everything healthy and green while
  being wrong — the vector sidecar's `VECTOR_AGGREGATOR_ADDRESS` points at a discovery ConfigMap,
  and pointing it at the wrong key gives you a ready container shipping logs to nowhere.

  This matters most right after `jig snapshot` (once it exists): a generated assertion declares
  everything the object has, which fails on every release for reasons nobody cares about. This pass
  is what turns that characterisation test into a specification.

Findings here usually belong **upstream** in the operator repo, not only in jig, or the two copies
drift and the next migration inherits the same holes. Record them either way.

## What happens to `tests/`

Surveyed against `zookeeper-operator/tests/`. Four of seven files go away.

### Gone

- **`kuttl-test.yaml.jinja2`** — every line is now a jig flag or default. `testDirs` was generated
  by beku from the `tests:` list; jig discovers cases from the test directory. `parallel: 2` is
  `--parallel`. `timeout: 300` is `--timeout` plus per-task and per-step timeouts. `startKIND` and
  `suppress: ["events"]` have no jig equivalent and need none.

  Read its comment before deleting. It explains that namespace deletion can outlast the timeout and
  turn a passing test into a failure: the kuttl-side symptom of `stackabletech/issues#862`, and the
  reason ordered teardown exists.

- **`_work/`** — beku's expansion output, already gitignored. jig expands the matrix in memory, so
  there is no generated tree, which also removes the failure mode where you edit a template and run
  the stale copy.

- **`templates/kuttl/<case>/`** — the two-level nesting exists only because beku copies templates
  into `_work`. Rendering at run time collapses it to `<case>/`.

- **`README-templating.md`** — documents beku's model. Superseded, but diff it against jig's docs
  first in case it explains something we never wrote down.

### Transformed

- **`test-definition.yaml` → `jig.yaml`.** `dimensions` + `tests` + `suites` become `dimensions` +
  `presets`. Lives in `tests/`, same place, so `--config` finds it with no flag.

### Stays

- **`release.yaml`** — pins the operators the suite needs at `0.0.0-dev`. Cluster provisioning, not
  test execution. See the dependency-declaration question in the work list: if jig grows a way for a case
  to declare which operators it needs, this file should be *generated from* those declarations
  rather than maintained alongside them.

- **`interu.yaml`** — CI runner definition (platform, TTL, node groups), orthogonal to the test
  runner. Survives, but its `options:` block carries `beku-parallelism` and `beku-test-suite`,
  which need jig equivalents. `beku-test-suite: smoke-latest` maps onto a `smoke_latest` preset.

### Resulting layout

```text
tests/
  jig.yaml          # was test-definition.yaml
  release.yaml      # unchanged
  interu.yaml       # two option keys renamed
  smoke/  znode/  logging/  ...
```

In the jig repo itself, where several operators sit side by side, each gets
`tests/<operator>/jig.yaml` next to `tests/<operator>/<case>/`.

## Conversions

**Dimension and const names become snake_case.** Operator repos use hyphens (`use-server-tls`,
`zookeeper-latest`); jig needs snake_case so Tera dot notation works (`dimensions.use_server_tls`
rather than bracket notation). Mechanical rename per repo, accepted deliberately.

**`<version>,<custom image>` packed strings become `type: image` dimensions.** The kuttl templates
carry `find(",")` / `split(',')[1]` boilerplate everywhere; `type: image` splits it once and
manifests read `dimensions.x.version` and `dimensions.x.custom_image`.

**Numbered files become a task DAG.** `00-`, `10-`, `20-` prefixes encode ordering; jig uses
`needs:`. Files get names instead of numbers.

**`*-errors.yaml` becomes `jig.stackable.tech/assertion: absent`** on a document co-located in the
manifest file.

**`00-patch-ns.yaml.j2`** (the OpenShift privileged-namespace patch) becomes a task with
`if: dimensions.openshift`.

**`99-teardown.yaml`, if present, is not ported.** jig owns teardown: it removes what it applied,
in reverse order, so a case that tears itself down is duplicating work jig has to do anyway.

## Gotchas found the hard way

**Partial CR patches do not survive server-side apply.** kuttl's `remove-rolegroup` style files
re-declare a fragment of the CR with `roleGroups: {remove: null}`. jig applies with SSA under one
field manager, so applying a fragment *removes* every field the fragment omits, wiping the image
and cluster config. Write the full desired state instead, as
`tests/zookeeper/delete-rolegroup/remove-secondary.yaml` does. This is the better shape anyway, and
it is why a native `patch:` step is on the TODO.

**Cluster-scoped resources need per-combination names.** `AuthenticationClass` and `SecretClass`
have no namespace, so under `--parallel` every combination shares one object. Template the name
with `{{ namespace }}`. Related open bug in the work list: `Reactor::delete` currently ignores scope, so
these leak rather than collide, which hides the problem.

**Do not copy fixtures that only one case had.** The `LimitRange` in ZK's smoke test was
copy-pasted into four other cases during migration, where it forbade Vector's pod (`memory max
limit to request ratio per Container is 1`). Match the originals case by case.

**`run:` steps execute relative to jig's working directory, not the case directory.** So
`kubectl cp tests/<operator>/<case>/script.py ...` needs the full path from the repo root. Open
item in the work list; until it changes, these paths move whenever the case does.

## Templating gotchas

jig renders with Tera, which is Jinja-*like* rather than Jinja. Things that cost time once:

- **No ternary.** `{% set port = 2282 if tls else 2181 %}` is a parse error. Use
  `{% if tls %}{% set port = 2282 %}{% else %}{% set port = 2181 %}{% endif %}`.
- **`{% set %}` at the template root is visible inside a later `{% for %}`.** Only assignments made
  *inside* a loop are scoped to it, where `set_global` would be needed. So hoisting a value above a
  loop works, which is what makes the two-rolegroup ConfigMap assertion in `zk-smoke` readable.
- **No `{% include %}` or `{% extends %}`.** `template.rs` uses `Tera::one_off`, so there is no
  template loader. A `{% for %}` over a literal list is the way to avoid duplication *within* one
  file; across files there is currently no way.
- **Tera tags work inside YAML block scalars**, since rendering happens before YAML parsing. That is
  what makes a templated `zoo.cfg` under `zoo.cfg: |` possible at all.
- **`jig render` does not evaluate `if:`** — it renders every task, because conditions depend on
  run-time state. Use it to check templating, not to predict which tasks will run.

## Product facts worth not rediscovering

Verified against k3d + SDP 26.7 while migrating ZooKeeper. These come from shared operators, so
they apply to the next migration too.

- **secret-operator generates PKCS12 keystores with an empty password.** There is no
  `ssl.keyStore.password` line in the rendered config to read; `keytool -storepass ""` opens them.
  Any test that greps a config file for the password gets an empty string and then works by
  accident, which is exactly the bug in upstream ZooKeeper's `test_tls.sh`.
- **Enabling server TLS does not disable plaintext.** The operator sets
  `client.portUnification=true`, so the secure port accepts both. A test asserting "TLS is on"
  cannot do it by showing that a plaintext client fails, because it will not.
- **A rendered config's live copy differs from its ConfigMap.** `/stackable/rwconfig/zoo.cfg` is
  written at startup and is not byte-identical to the `zoo.cfg` key in the ConfigMap. Assert the
  ConfigMap; read runtime values from the pod.

## Checking the result

A green run proves less than it looks. From the ZooKeeper migration:

1. **Diff against upstream when done**, not just at the start. Confirm every upstream assertion has
   a counterpart, and that nothing was dropped because it was awkward.
2. **Break each new assertion deliberately** and confirm it goes red. Assertions after the first
   failing document are not evaluated, so a break near the end proves everything before it runs.
3. **Hand the scenario file to someone who has not seen it.** If they cannot say what the test
   proves from the scenario alone, the intent is buried in shell or in the manifests, and Rule 2
   applies.
