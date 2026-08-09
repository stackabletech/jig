# Migrating an operator repo from kuttl + beku to bbq

Written after ZooKeeper (5 cases, 2026-08-09). Trino, HDFS, Hive, Kafka, NiFi, Druid and Superset
still to go, so the mistakes made once are written down here rather than rediscovered.

Design rationale lives in [DECISIONS.md](../DECISIONS.md); this is the procedure.

## Rule 1: migrate from the operator checkout, never from `dump/`

`bbq/dump/` is a 2026-03-10 snapshot of somebody's *working tree*. Its ZooKeeper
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
diff -rq ~/dev/stackable/bbq/dump/<operator>-tests/ tests/   # expect noise; read it
```

`dump/` stays useful as reference material for design questions. It is not a migration source.

## What happens to `tests/`

Surveyed against `zookeeper-operator/tests/`. Four of seven files go away.

### Gone

- **`kuttl-test.yaml.jinja2`** — every line is now a bbq flag or default. `testDirs` was generated
  by beku from the `tests:` list; bbq discovers cases from the test directory. `parallel: 2` is
  `--parallel`. `timeout: 300` is `--timeout` plus per-task and per-step timeouts. `startKIND` and
  `suppress: ["events"]` have no bbq equivalent and need none.

  Read its comment before deleting. It explains that namespace deletion can outlast the timeout and
  turn a passing test into a failure: the kuttl-side symptom of `stackabletech/issues#862`, and the
  reason ordered teardown exists.

- **`_work/`** — beku's expansion output, already gitignored. bbq expands the matrix in memory, so
  there is no generated tree, which also removes the failure mode where you edit a template and run
  the stale copy.

- **`templates/kuttl/<case>/`** — the two-level nesting exists only because beku copies templates
  into `_work`. Rendering at run time collapses it to `<case>/`.

- **`README-templating.md`** — documents beku's model. Superseded, but diff it against bbq's docs
  first in case it explains something we never wrote down.

### Transformed

- **`test-definition.yaml` → `bbq.yaml`.** `dimensions` + `tests` + `suites` become `dimensions` +
  `presets`. Lives in `tests/`, same place, so `--config` finds it with no flag.

### Stays

- **`release.yaml`** — pins the operators the suite needs at `0.0.0-dev`. Cluster provisioning, not
  test execution. See the dependency-declaration question in TODO.md: if bbq grows a way for a case
  to declare which operators it needs, this file should be *generated from* those declarations
  rather than maintained alongside them.

- **`interu.yaml`** — CI runner definition (platform, TTL, node groups), orthogonal to the test
  runner. Survives, but its `options:` block carries `beku-parallelism` and `beku-test-suite`,
  which need bbq equivalents. `beku-test-suite: smoke-latest` maps onto a `smoke_latest` preset.

### Resulting layout

```
tests/
  bbq.yaml          # was test-definition.yaml
  release.yaml      # unchanged
  interu.yaml       # two option keys renamed
  smoke/  znode/  logging/  ...
```

In the bbq repo itself, where several operators sit side by side, each gets
`tests/<operator>/bbq.yaml` next to `tests/<operator>/<case>/`.

## Conversions

**Dimension and const names become snake_case.** Operator repos use hyphens (`use-server-tls`,
`zookeeper-latest`); bbq needs snake_case so Tera dot notation works (`dimensions.use_server_tls`
rather than bracket notation). Mechanical rename per repo, accepted deliberately.

**`<version>,<custom image>` packed strings become `type: image` dimensions.** The kuttl templates
carry `find(",")` / `split(',')[1]` boilerplate everywhere; `type: image` splits it once and
manifests read `dimensions.x.version` and `dimensions.x.custom_image`.

**Numbered files become a task DAG.** `00-`, `10-`, `20-` prefixes encode ordering; bbq uses
`needs:`. Files get names instead of numbers.

**`*-errors.yaml` becomes `bbq.stackable.tech/assertion: absent`** on a document co-located in the
manifest file.

**`00-patch-ns.yaml.j2`** (the OpenShift privileged-namespace patch) becomes a task with
`if: dimensions.openshift`.

**`99-teardown.yaml`, if present, is not ported.** bbq owns teardown; see DECISIONS.md.

## Gotchas found the hard way

**Partial CR patches do not survive server-side apply.** kuttl's `remove-rolegroup` style files
re-declare a fragment of the CR with `roleGroups: {remove: null}`. bbq applies with SSA under one
field manager, so applying a fragment *removes* every field the fragment omits, wiping the image
and cluster config. Write the full desired state instead, as
`tests/zookeeper/delete-rolegroup/remove-secondary.yaml` does. This is the better shape anyway, and
it is why a native `patch:` step is on the TODO.

**Cluster-scoped resources need per-combination names.** `AuthenticationClass` and `SecretClass`
have no namespace, so under `--parallel` every combination shares one object. Template the name
with `{{ namespace }}`. Related open bug in TODO.md: `Reactor::delete` currently ignores scope, so
these leak rather than collide, which hides the problem.

**Do not copy fixtures that only one case had.** The `LimitRange` in ZK's smoke test was
copy-pasted into four other cases during migration, where it forbade Vector's pod (`memory max
limit to request ratio per Container is 1`). Match the originals case by case.

**`run:` steps execute relative to bbq's working directory, not the case directory.** So
`kubectl cp tests/<operator>/<case>/script.py ...` needs the full path from the repo root. Open
item in TODO.md; until it changes, these paths move whenever the case does.

## Checking the result

A green run proves less than it looks. From the ZooKeeper migration:

1. **Diff against upstream when done**, not just at the start. Confirm every upstream assertion has
   a counterpart, and that nothing was dropped because it was awkward.
2. **Break each new assertion deliberately** and confirm it goes red. Assertions after the first
   failing document are not evaluated, so a break near the end proves everything before it runs.
3. **Read what the tests actually assert**, not just whether they pass. ZooKeeper's suite asserts
   Kubernetes object shape thoroughly and never verifies that a quorum formed. Migrating faithfully
   preserves gaps like that; note them rather than assuming upstream covered it.
