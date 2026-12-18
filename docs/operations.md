# Operating jig

What a run checks before it starts, what it leaves on the cluster, how it exits and what it reports to CI.
The language a test is written in is in [the reference](reference.md).

- [`cluster_scoped:`](#cluster_scoped) in `jig.yaml`
- [`unserved_kinds:`](#unserved_kinds) in `jig.yaml`
- [A kind the cluster does not serve](#a-kind-the-cluster-does-not-serve)
- [Teardown and kept namespaces](#teardown-and-kept-namespaces)
- [A demo case](#a-demo-case)
- [An exclusive case](#an-exclusive-case)
- [The operators a suite installs](#the-operators-a-suite-installs)
- [A namespace that will not delete](#a-namespace-that-will-not-delete)
- [Interrupting a run](#interrupting-a-run)
- [Exit codes](#exit-codes)
- [A failure that is not the test's](#a-failure-that-is-not-the-tests)
- [Saving a failed namespace](#saving-a-failed-namespace)
- [How long each step took](#how-long-each-step-took)
- [JUnit XML](#junit-xml)
- [Splitting a run over several clusters](#splitting-a-run-over-several-clusters)
- [Markdown for a pull request](#markdown-for-a-pull-request)
- [Traces / OpenTelemetry](#traces--opentelemetry)
- [Running jig in CI](#running-jig-in-ci)

## `cluster_scoped:`

Objects exempt from the two safeguards jig applies to cluster-scoped resources.
You rarely need this.

A namespaced object is isolated by the namespace jig generates per combination.
A cluster-scoped one is not: every combination that applies an `AuthenticationClass` named `nifi-users` is applying the *same* object, so the first combination to finish deletes it out from under the others still using it.
jig guards against that two ways:

- **At startup**, after the [startup block](reference.md#the-startup-block) and before any namespace is created, jig fails the run if a cluster-scoped object it would apply has a name that does not carry `{{ namespace }}`.
  Give every cluster-scoped object a per-combination name, such as `name: nifi-users-{{ namespace }}`.
  The same check warns about a cluster-scoped object that declares `metadata.namespace`: the API server discards it, so it isolates nothing and only reads as if it did.
  On an [assertion](reference.md#assertions) the same field is an error.
  Whether a kind is cluster-scoped is read from the cluster's own discovery, so this check needs a cluster and does not run under `jig lint`.
  A kind whose `CustomResourceDefinition` the case applies takes its scope from that CRD's `spec.scope`.
  Any other kind the cluster cannot resolve is reported as a warning and not checked: one the cluster does not serve yet is named as such, and says so when [`unserved_kinds.allow`](#unserved_kinds) lists it.
  Any other discovery failure carries its reason.
  The check walks every combination each case expands to under this run's `--set` and preset, even when the run executes only the default one, and ignores `if:` conditions, so a task gated off on this cluster is still checked.
- **At apply time**, jig sets an ownerReference from the run's namespace on every cluster-scoped object it creates, and deletes the object at teardown.
  The ownerReference means deleting the namespace collects the object too, including the manual deletion you do later after a kept-failed namespace or `--cleanup never`.

A listed cluster-scoped object gets neither.
The list has no effect on namespaced objects.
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

A `{{ vars.* }}` binding is read from the live cluster only once its task runs, so the startup check renders a placeholder in its place.
The placeholder carries no namespace, so a cluster-scoped name built only from a binding is refused.
Carry `{{ namespace }}` in it as well.
A manifest file that does not render before the run is reported as a warning, with the render error, and is not checked.

### A case that installs its own CRD

A `CustomResourceDefinition` is cluster-scoped, and its name is fixed to `<plural>.<group>`, so the startup check refuses it like any other fixed name.
Deleting a CRD deletes every object of its kind in every namespace, so one combination tearing it down would take the objects of every other combination with it.
There are two ways through:

- Put `{{ namespace }}` in `spec.group`, which puts it in the name too: `name: widgets.{{ namespace }}.example.com`, `group: "{{ namespace }}.example.com"`, and `apiVersion: "{{ namespace }}.example.com/v1alpha1"` on each object of the kind.
  Each combination then has its own CRD, owned by its namespace and deleted with it.
- List the CRD under `cluster_scoped.allow`, typically an operator's real CRD whose group the test cannot change.
  Every combination applies the same CRD, nothing deletes it, and it stays on the cluster after the run.
  Combinations that render it differently overwrite each other's version.

Either way, an object of the kind applied after the CRD waits for the API server to serve it, as described under [`manifests:`](reference.md#manifests).
The CRD has to be applied before that object, in an earlier step or in a task it `needs:`.
A CRD applied by a task running alongside gives the object only the 30-second wait.

## `unserved_kinds:`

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

## A kind the cluster does not serve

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
- a `helm:`, `run:` or `check:` step, since jig cannot see what a chart or a command installs;
- a manifest file that does not render before the run.

A `{{ vars.* }}` binding is read from the cluster only once its task runs, so the check renders a placeholder in its place, and a file reading one is checked like any other.

"First" means earlier in the same task, or in any task that does not need the document's task through `needs:`, directly or through another task.
A kind discovery cannot answer for, such as when the request is refused, is let through.

Something in the run can make a kind servable in a way the check cannot see: an operator a task deploys through `manifests:` registers its own CRDs once it is running, an APIService adds the kinds of an aggregated API, and a Flux HelmRelease installs whatever CRDs its chart carries.
List such a kind under [`unserved_kinds.allow`](#unserved_kinds) and the check lets it through.

Only applied documents are checked.
An assertion, `patch:` or `vars:` on a kind the cluster does not serve is not caught here, and fails when its task reaches it.

## Teardown and kept namespaces

A failing run leaves its namespace behind, since jig runs against throwaway clusters and a failure is when you want to look at the pods.
Remove what one run left behind, after a failure, under `--cleanup never` or after a run killed before its teardown finished, with [`jig cleanup`](reference.md#jig-cleanup):

```bash
jig cleanup --run <id>
```

It tears each namespace down the way a run does and then deletes the run's cluster-scoped objects, so a cluster-scoped object a test created goes too, including one whose namespace is already gone.
It leaves what the run applied under [`cluster_scoped.allow`](#cluster_scoped), as teardown does.
The id is in the [startup block](reference.md#the-startup-block) as `run  jig.stackable.tech/run=<id>`, on the last line of the run as `run  <id>`, in `--report-json` as the top-level `run_id`, and in `--report-junit` as a `jig.stackable.tech/run` property on every `<testsuite>`.
A second Ctrl+C, which leaves the namespaces behind, prints the command as it exits.

`jig cleanup --all --yes` removes everything jig created on the cluster, including what another run still going uses, so use it only on a cluster nobody else is testing on, and list it first with `jig cleanup --all --dry-run`.
With `--cleanup on-success`, a failed namespace that holds nothing is deleted anyway, and the report says `deleted: nothing was created in it` where it would say `kept`.
Empty means jig applied nothing in the run and a listing of every namespaced kind finds nothing besides Events, the `default` ServiceAccount and the `kube-root-ca.crt` ConfigMap, so a failure before anything was created, such as a chart repository that could not be reached, leaves nothing behind.
Whatever a `run:` step or a chart created counts, and a namespace that cannot be listed in full is kept.
`--cleanup never` keeps every namespace, empty or not, and `--cleanup always` deletes every one whose teardown succeeds.
A passed combination whose namespace is still there, under `--cleanup never` or because its teardown failed before deleting it under [`teardown: best_effort`](reference.md#teardown), is named too, after the failure report, as `namespace  <name>  (kept: kubectl delete ns <name>)` for a run of one combination and as a list of combinations and namespaces for several.
`--report-json` marks it `namespace_kept`.
When a case kept more than one namespace, its failure footers say `(kept)` without a command, and when the whole run kept more than one, its last line gives one for all of them: `run  <id>  (3 namespaces kept, 2 of them failed. Once debugged: jig cleanup --run <id>)`.
It removes the failed combinations' namespaces too, which is why the line counts them.
When every kept namespace passed it says only `(2 namespaces kept: jig cleanup --run <id>)`.
A teardown that failed before it deleted the namespace, such as on a Pod that will not go, leaves the namespace `kept`, under `--cleanup always` and for a failed combination too, and `--report-json` marks it `namespace_kept`.

Before deleting the namespace, teardown stops everything that recreates Pods: it deletes every `*.stackable.tech` object in it, then each StatefulSet, Deployment, ReplicaSet, DaemonSet and Job that has no `ownerReferences`, whatever its labels, and then force-deletes the Pods and waits for them to go.
Every kind of a `*.stackable.tech` group counts, at whichever version serves it, because a group can serve a kind only at a version older than the one it prefers, as `trino.stackable.tech` does with `TrinoCluster`.
Its waits check every second, or at `--poll-interval` when that is shorter.
A case's [`namespaces:`](reference.md#namespaces) are torn down the same way before the run's own, last declared first, within the same `--cleanup-timeout`.
One that does not go is reported, and the others are still torn down.
They are kept and deleted together with the run's namespace, and `--report-json` lists them under `namespaces`, by the name the case declares, sharing `namespace_kept` and `namespace_terminating`.
A workload with an owner is left to go with its owner, so one whose owner teardown does not delete, such as another operator's custom resource or a CronJob, keeps recreating its Pods, and teardown waits for them until `--cleanup-timeout`.

## A demo case

A case that installs a demo or stack with stackablectl, as [Testing a demo or stack](reference.md#testing-a-demo-or-stack) describes, puts things on the cluster that jig did not create and does not remove: the release's operators in `stackable-operators`, their CRDs, ClusterRoles and CSI drivers, and the cluster-scoped objects of the demo, such as a SecretClass.

- **Give it a cluster of its own.** `stackablectl demo uninstall` deletes every `*.stackable.tech` CRD, and with them every Stackable object on the cluster, including another suite's.
- **Mark it [`exclusive: true`](#an-exclusive-case)**, as the cases in `tests/demos/` are, so its combinations run one at a time and no other jig run shares the cluster.
  stackablectl reuses an operator installed at the version it wants and fails on one installed at another, and two runs of one demo collide on its fixed-name cluster-scoped objects.
- **A failed run leaves the demo and its operators behind.** jig's teardown removes the namespace, under `--cleanup always` or after a Ctrl+C, and nothing else.
  Remove the rest with `stackablectl demo uninstall <demo> --release <release> --namespace <namespace> --assume-yes`, using the combination's namespace from the run's output whether or not it still exists, or delete the cluster, which is the one cleanup that does not depend on the uninstall succeeding.
- **[Running jig in CI](#running-jig-in-ci) needs two changes for it.** That job installs operators with helm, and the demo's own install of the operators matching `--release` collides with them, so a CI job for a demo case drops the "Install the operators" step and runs the same image, which carries stackablectl, against a cluster with no Stackable operators on it.
  It also drops `--parallel 2`, which an exclusive case refuses.

## An exclusive case

A case marked [`exclusive: true`](reference.md#exclusive) has the cluster to itself: no other `jig run` is active while it runs.
Every `jig run` holds a Lease for that.

- **Each run holds `kube-system/jig-run-<id>`**, labelled `app.kubernetes.io/managed-by=jig` and `jig.stackable.tech/run=<id>`, from before it installs [the suite's operators](#the-operators-a-suite-installs) and checks the kinds it applies until its last case has ended.
  A refusal in between deletes it again.
- **While an exclusive case runs**, from before its first namespace is created until its last teardown has ended, that Lease carries the annotation `jig.stackable.tech/exclusive: <case>`, and the output says `exclusive <case> has the cluster to itself`.
- **A run does not start** while another run's Lease carries the annotation.
- **An exclusive case does not start** while another run's Lease exists.

The Lease is in `kube-system` because that namespace exists on every cluster: a namespace of jig's own would have to be created by whichever run came first, and `jig cleanup --all` would delete it under a run still using it.
Each run writes its own Lease before it reads the others, so two runs starting at the same moment cannot both miss each other.
At worst both refuse.

### The Lease's permissions

The identity jig runs as needs this Role in `kube-system`, bound with a RoleBinding:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: jig-run-leases
  namespace: kube-system
rules:
  - apiGroups: [coordination.k8s.io]
    resources: [leases]
    verbs: [list, create, patch, delete]
```

A cluster-admin, such as the kubeconfig kind and k3d write, has it already.

- **A run with an exclusive case is refused without it**, with exit `2`, since it cannot have the cluster to itself: `refused: case zookeeper-statefulset is exclusive, which takes a Lease in kube-system that this identity may not have: ...`.
- **Any other run warns and goes on without a Lease**, when the API server answers 403 on the Lease: `warning: running without a Lease, so a jig run with an exclusive case cannot see this one and may change cluster-wide state under it`.
  Such a run is invisible to exclusive runs, and does not see them either, so on a cluster where some identities have the Role and others do not, an exclusive case can upgrade or stop operators under it.

### Refusals

At startup, with exit `2`, nothing created and the refused run's own Lease deleted again:

```text
refused: run 4a4abc57 is running the exclusive case zookeeper-statefulset, which needs the cluster to itself. Start again once it has ended. If that jig was killed, its Lease kube-system/jig-run-4a4abc57 expires 60s after its last renewal
refused: case zookeeper-statefulset is exclusive and needs the cluster to itself, but run 4a4abc57 is active on this cluster. Start again once it has ended
```

The second applies when the run's first case is exclusive.
An exclusive case later in the run checks when the run reaches it, and a run that started in the meantime stops this one with exit `3`, as [a failure that is not the test's](#a-failure-that-is-not-the-tests) does: the earlier cases keep their results, and the exclusive case and those after it are under `stopped.cases_not_started` in `--report-json`.

```text
run stopped: case zookeeper-statefulset is exclusive and needs the cluster to itself, but run 4a4abc57 is active on this cluster. Start again once it has ended
  jig did not start 2 cases
```

`--parallel` above 1 is refused before jig connects to the cluster, with exit `2`, since the combinations of an exclusive case share what it changes:

```text
Error: --parallel 2 cannot run case zookeeper-statefulset because it is exclusive: an exclusive case changes cluster-wide state, so its combinations run one at a time. Run without --parallel
```

`--parallel` only applies under `--all`, `--preset` or `--repeat`, so a run of one combination per case is not refused for it.

### A jig that was killed

A run renews its Lease every 15 seconds, and the Lease says `leaseDurationSeconds: 60`.
One whose `renewTime` is older than that belongs to a jig that was killed before its teardown, by SIGKILL, an OOM kill or a CI runner that went away.
The next run to start deletes it and names what that run may have left:

```text
lease took over the expired Lease kube-system/jig-run-4a4abc57 of run 4a4abc57, last renewed 2026-11-28T20:44:36.053543Z. What that run left: jig cleanup --run 4a4abc57 --dry-run
```

Expiry is judged by the clock of the machine jig runs on, so a clock running ahead of the one that renewed the Lease takes it over that much early.
A clock more than 45 seconds ahead takes over a run that is still going, so keep the clocks of the machines sharing a cluster synchronised with NTP.
The run whose Lease was taken over finds it gone at its next renewal, writes it again, and stops once the case running then has ended, with exit `3`, since another run may have shared the cluster with it.
A renewal that fails is printed as a warning and tried again at the next one, so another run takes the Lease over after four failures in a row although this run is still going, as it does after the machine running jig was suspended for a minute.
The first renewal that succeeds again writes the Lease back and warns that another run may have shared the cluster since.
When an exclusive case was running, the run stops once that case has ended, with exit `3`, as [a failure that is not the test's](#a-failure-that-is-not-the-tests) does, since its result is one to repeat:

```text
run stopped: the Lease kube-system/jig-run-4a4abc57 of exclusive case zookeeper-statefulset went 66s without a renewal, so another run may have taken it over and shared the cluster with the case. Repeat it
```

The case ends first, teardown included, since stopping it partway would leave its operators or namespace to the run that may have taken over.
A run with no exclusive case at the time only warns.

A killed jig also leaves its copy of the kubeconfig, `jig-kubeconfig-<random>` in `$TMPDIR`, with the credential it holds.
See [One cluster for the whole run](reference.md#one-cluster-for-the-whole-run).

A run deletes its Lease when its last case has ended, after a failure and after a first Ctrl+C too.
A second Ctrl+C and the forced exit after `--cleanup-timeout` leave the Lease to expire.

The Lease is released when an exclusive case ends, whether it passed or not, so the next run starts even when the failed case kept its namespace and whatever it changed outside it, such as the operators a demo installed.
The exception is a case whose [`operators:`](reference.md#operators) left its operators installed.

### A failed case that installed operators

A case with [`operators:`](reference.md#operators) that keeps its namespace, after a failure under the default `--cleanup on-success` or under `--cleanup never`, keeps the operators it installed too, so the stacklets and the operators that failed on them can be looked at together.
Its run keeps its Lease when it ends, annotated `jig.stackable.tech/operators: <operator>,...`, and says so:

```text
lease kept zookeeper-statefulset left the operators commons, secret, listener, zookeeper installed, and no jig run starts until `jig cleanup --run 4a4abc57` removes them
```

The kept Lease does not expire, and every run refuses to start while it exists, with exit `2`:

```text
refused: run 4a4abc57 kept the SDP operators its failed case zookeeper-statefulset installed, to be looked at. `jig cleanup --run 4a4abc57` removes them and its Lease kube-system/jig-run-4a4abc57, and runs start again
```

Without it the next case's install would meet another release's operators and CRDs.
Later cases of the same run still start.
One with `operators:` fails its install, since Stackable CRDs exist.
Under `--cleanup always` teardown removes the operators whatever the result, and nothing is kept.

### `jig cleanup` and the Lease

`jig cleanup --run <id>` deletes that run's Lease beside its namespaces, and `--dry-run` lists it as `lease`.
When the Lease [kept operators](#a-failed-case-that-installed-operators), it removes them first, after the namespaces and as a run's teardown does: `stackablectl operator uninstall`, every webhook configuration calling a Service in `stackable-operators`, every `*.stackable.tech` CRD, and `stackable-operators`, waiting for that to go.
It removes the same way the operators a run recorded on `stackable-operators` with the label `jig.stackable.tech/installed-by: <id>` before installing them, which is all a run killed before its teardown leaves to name them.
`--all` takes every run's.
`--dry-run` lists them as `operators`.
When that fails, the Lease stays, so no run starts on the operators, and the cleanup exits `1`.
Use it for a run that was killed, so the next run does not wait up to 60 seconds for the Lease to expire.

A run refuses to start, with exit `2`, while `stackable-operators` carries `jig.stackable.tech/installed-by`, because the Lease of a killed run expires after 60 seconds and the next install would meet the operators and CRDs it left:

```text
refused: namespace stackable-operators holds the operators commons, zookeeper that run 4a4abc57 installed. If that run is still going, wait for it, otherwise jig cleanup --run 4a4abc57 removes them
```

jig cannot tell a run still going from a killed one, so the message offers both readings.

`jig cleanup --all` deletes every run's Lease, including one of a run still going, as it deletes that run's namespaces.
That run writes its Lease again at its next renewal, within 15 seconds, and keeps the annotation if it is in an exclusive case, so a run started in that window is the only one that can miss it.
It cannot tell this from a run on a machine whose clock runs ahead taking its Lease over, so it stops once the case running then has ended, with exit `3`.

An identity that may not list Leases in `kube-system` cleans up without them, and does not count that as something it could not remove: its own runs had no Lease, and another's expires by itself.

### An operator a killed run left stopped

An [`operator:`](reference.md#operator-stop-an-operator-for-part-of-a-task) step's stop is undone when its task ends, also after a failure, a deadline or a first Ctrl+C.
A second Ctrl+C and the forced exit after `--cleanup-timeout` do not wait for the task, so before they exit they send the patches that start every operator the run stopped, for at most 5 seconds and without waiting for the rollout, and name any they could not start.
Only a jig killed by SIGKILL, an OOM kill or a CI runner that went away, or one whose patches failed, leaves an operator stopped.
The operator's Deployment then still carries `jig.stackable.tech/stopped-by: <run id>` and the replica count in the annotation `jig.stackable.tech/replicas`.

`jig cleanup --run <id>` finds every Deployment in every namespace labelled with that run, scales each back to its count, removes the label and the annotation, and waits until it is available, before it tears down any namespace, since objects of the operator's CRDs may need its conversion webhook to be deleted.
`jig cleanup --all` does the same for every Deployment with the label, whichever run set it.
`--dry-run` lists each as `operator` with the run and the count.
A Deployment whose `spec.replicas` something else changed meanwhile keeps that count and loses only jig's label and annotation.
One that cannot be started counts as not removed, and the cleanup exits `1`.

A run refuses to start, with exit `2`, while any Deployment carries `jig.stackable.tech/stopped-by`, naming the run and the `jig cleanup --run <id>` that starts it, because the Lease of a killed run expires after 60 seconds and its results would describe a cluster without that operator.
jig cannot tell a run still going from a killed one, so the message offers both readings.
A start at a task's end that fails stops the run with exit `3`, naming the `jig cleanup --run <id>` that starts it.

## The operators a suite installs

`jig run` installs the operators [`jig.yaml`'s `operators:`](reference.md#operators-the-sdp-operators-the-suite-needs) lists and the cluster lacks, into `stackable-operators` with stackablectl, before the first case.
They stay when the run ends, whatever its result, and `jig cleanup` does not remove them: nothing records that jig installed them, and the next run of the suite uses them as they are.
`stackablectl operator uninstall <name>` removes one.

The run's Lease carries the annotation `jig.stackable.tech/operator-versions: <name>=<version>,...` for as long as it runs, so a run started meanwhile that needs another version of one of them is refused, with exit `2` and its own Lease deleted again:

```text
refused: run 4a4abc57 needs zookeeper-operator 26.11.0 and this run needs 0.0.0-dev. Start again once it has ended, or run with --operator zookeeper=26.11.0. If that jig was killed, its Lease kube-system/jig-run-4a4abc57 expires 60s after its last renewal
```

A run given `--skip-release` records no versions and is not refused for them.
A run without a Lease, for an identity that may not have one, neither records nor checks them.

An operator installed at another version refuses the run the same way, before anything is installed:

```text
refused: zookeeper-operator 26.11.0 is installed and this run wants 0.0.0-dev
To go on, uninstall it, run with the installed version (--operator zookeeper=26.11.0), or test against what the cluster runs with --skip-operator zookeeper, or --skip-release.
```

Each operator gets a `refused:` line, and the advice follows once for all of them.
Two runs that start at the same moment can both find an operator missing and both install it, and Helm fails the second install.
jig then asks stackablectl again, and goes on when every operator is there at its version.

The install needs an identity that may create CRDs, ClusterRoles and their bindings, webhook configurations, CSIDrivers and the `stackable-operators` namespace, which in practice is a cluster-admin, such as the kubeconfig kind and k3d write.
An identity without those permissions runs with `--skip-release` against operators installed another way.

An install that stackablectl fails, or after which an operator does not run its version within 10 minutes, stops the run with exit `3` and writes the reports with the reason, as a cluster that does not answer at startup does.
The reason names the operators it was installing.
A local build Tilt deploys into `stackable-operators` makes the install fail this way: Tilt renders the chart with `helm template` and applies it, so stackablectl reports no release for it, and Helm refuses to install over objects it does not own.
`--skip-operator <name>` tests against that build instead.
A build Tilt deployed over an installed release is refused before anything is installed, with exit `2`, since its pods log another version than the release and waiting would not change that.
`stackablectl release describe` failing for `--release` stops the run the same way.
The operators installed so far stay.

Ctrl+C or SIGTERM before the first case, while stackablectl describes the release for `--release`, while the Lease is taken, during the install or during the startup checks after it, stops stackablectl and Helm, deletes the run's Lease once it has one and exits `130`, without reports.
The operators installed so far stay.
A second Ctrl+C or SIGTERM while jig waits for the API server to delete the Lease, and one that arrives while a run refused before its first case deletes it, exits `130` at once and leaves the Lease to expire 60 seconds after its last renewal.

## A namespace that will not delete

A teardown that fails fails the combination, unless [`teardown:`](reference.md#teardown) in `jig.yaml` or the case says `best_effort`.
It fails when the namespace is still there at `--cleanup-timeout`, or when teardown stops before deleting the namespace.
The failure report then has no failed task, and says so above what teardown left:

```text
━━━ [1/1] FAILED ━━━

  ✔ install

  teardown:
  every task passed, and teardown failed:
  namespace jig-c-1 is still terminating: NamespaceFinalizersRemaining

  namespace  jig-c-1  (terminating, held by NamespaceFinalizersRemaining: kubectl get ns jig-c-1 -o yaml)
  still in it  ConfigMap/held  finalizers: example.com/hold
```

`--report-json` gives it `outcome: failed`, `failed_task: null`, and the teardown's error under both `error` and `teardown_error`.
`teardown_error` is there for any combination whose teardown failed, also under `best_effort`, where the combination keeps its result.
The JUnit failure message starts with `teardown:`, and the Markdown report says `Every task passed, and teardown failed:`.
Under `best_effort`, the combination keeps the verdict its tasks gave it, and everything below is reported the same way.

A delete that teardown cannot do, such as one an admission policy refuses, is printed as a warning naming what it could not delete and why, and teardown carries on.
Whatever it names may be left on the cluster.
The run's report at the end repeats each warning: in a failed combination's footer as a `cleanup` line, and for a passed one as a `cleanup` line, or under `passed, teardown warned:` when the run has several combinations.
`--report-json` lists them under the combination's `cleanup_warnings`.
A namespace still there at `--cleanup-timeout` is reported with the conditions the namespace controller set on it, such as `NamespaceFinalizersRemaining` naming the finalizer that holds it.
One condition ends the wait early, once it has stayed set for 30 seconds: `NamespaceDeletionDiscoveryFailure`, set while an API group fails discovery, typically an `APIService` whose backend is down.
The 30 seconds start again whenever it clears, so an `APIService` that flaps does not end the wait.
The namespace controller cannot finish deleting any namespace until that group is served again, so the report names the group, and the namespace goes by itself once the group recovers.
Under `teardown: must_succeed` it also [stops the run](#a-failure-that-is-not-the-tests), since no namespace on the cluster can go until then.
A namespace teardown had deleted and that is still terminating is reported as `(terminating, held by <conditions>: kubectl get ns <name> -o yaml)` rather than `kept`, in a failed combination's footer as well as for a passed one, because another `kubectl delete ns` does nothing for it.
`kubectl describe ns` does not show the conditions, the YAML does.
Several such passed combinations, under `best_effort`, are listed under `passed, namespace still terminating:`, each with the conditions holding it.
`--report-json` gives such a combination `namespace_kept: false`, `namespace_terminating: true` and the conditions under `namespace_conditions`, each a `condition` and its `message`.

The conditions name finalizers and counts, not objects, so teardown then lists what is still in the namespace, once, for at most 10 seconds.
The output names each object under `still in it`, with its finalizers, and `not deleted yet` for one the namespace controller has not deleted, which points at a controller that stopped before it got there.
Objects with finalizers come first, since they are what holds a namespace, and the output shows 10 of them followed by `and <n> more`.
A kind that cannot be listed is named under `not listed`, because something of that kind may be left too, and a listing that runs past its 10 seconds says so there.
`--report-json` has the same under `namespace_remaining`: `objects`, up to 50, each with `kind`, `name`, `finalizers` (left out when there are none) and `deletion_timestamp` (RFC 3339, `null` when not deleted yet), then `total`, and `problems`, left out when every kind was listed.

## Interrupting a run

Ctrl+C stops the run and tears down each running combination's namespace the way `--cleanup` says, helm releases and the operators of an [`operators:`](reference.md#operators) included, instead of leaking it.
SIGTERM does the same, which is what a killed CI job sends.
A cancelled task is not a failure, so `on-success` deletes an interrupted combination's namespace unless a task failed before the signal, and `never` keeps it.
A combination that had already finished keeps what its own teardown left.
Commands jig started for `run:`, `check:` and `helm:` steps run in their own process groups, so the signal reaches only jig.
jig sends them SIGTERM before tearing down, and SIGKILL to whatever of a group is still running five seconds later.
A `helm uninstall` or `stackablectl operator uninstall` that teardown runs is left to finish, whether it started before the signal or after it, bounded by the teardown deadline, because ending it partway leaks what the chart had not deleted yet.
A second Ctrl+C exits immediately, without the closing list, the counts or the reports, and leaves the namespaces behind, since teardown can hang on the namespace you are trying to escape, and prints the command that deletes them.
Before it exits it starts any operator an [`operator:`](reference.md#operator-stop-an-operator-for-part-of-a-task) step left stopped, as [An operator a killed run left stopped](#an-operator-a-killed-run-left-stopped) describes, and so does the forced exit below.
If the run has not ended by itself 10 seconds after `--cleanup-timeout` has passed since the signal, or 10 seconds after the signal under `--cleanup never`, jig exits without writing the reports and prints the same delete command.
An interrupted run exits with 130 once its teardown has ended, and prints no failure report for a combination it abandoned, since nothing failed in it.
A combination of the interrupted case in which a task failed before the signal gets its failure report, with its `state` line under `--dump-dir`.
Then come `interrupted: jig did not start <n> cases`, when it never reached some, and [the end of a run](reference.md#the-end-of-a-run): the list of every combination, in the live view too, and the counts.
The lines after that name where the reports were written, then each namespace the signal stopped a combination in, `(deleted)` or what to do about it, and each other namespace the run left behind, each with any warning its teardown gave.
`--report-json`, `--report-junit` and `--report-markdown` are written too, with each combination it abandoned, and each combination of a case it never reached, recorded as `skipped` with the reason `interrupted`, and `namespace_kept` when its namespace is still there.
A combination in which a task had failed before the signal is not abandoned: those reports record it `failed`, with its failure section, and the task the signal stopped in it as `cancelled`.
A task the signal stopped is `cancelled`, with what it was doing as its `reason`, so it is neither the combination's `failed_task` nor a failed dependency of the tasks after it.
The step it stopped reports no failure either: an assertion wait ends at the object it was waiting for, without polling the rest of the file, and a terminated command is not a failed one.
A step in which an assertion had already failed before the signal stays failed, and so does its task, which makes the combination `failed`.
`--otlp` ends that step's span, and the assertion span it was waiting in, without an error status.
The tasks after it never start and do not appear in the report.
Once the signal has arrived, any task that ends with an error counts as stopped by it, including one that would have failed anyway.
Ctrl+C at a [`--pause-on-failure`](reference.md#pausing-at-a-failure) prompt keeps the paused combination's namespaces whatever `--cleanup` says, and the failure report names them as left behind, under `--cleanup always` too.

## Exit codes

**`0`**: everything passed.
A combination that failed as its case's [`known_defect:`](reference.md#known_defect) expects counts as passed.
For `jig lint`, that means no errors, and no warnings under `--deny-warnings`.

**`1`**: a red result.

- A combination failed, including one whose teardown failed under `teardown: must_succeed`, and one that passed although its case's `known_defect:` covers it.
- `jig lint` found an error, including a `jig.yaml` or scenario file that does not load.
- `jig render` found a manifest or helm values file it cannot read, or a manifest that does not render or parse.
- `jig cleanup` could not remove something, or could not list a kind that may still contain something of the run's.

**`2`**: jig refused to start, and nothing was created in the cluster.

- The command line is wrong, including words `jig docs` finds in no heading.
- A command other than `jig lint` cannot load `jig.yaml` or a scenario file.
- A `--set` names a dimension or value that is not declared, or an `--add` or `--image` a dimension that is not.
- `jig cleanup --run` is given something other than a run id, or `jig cleanup --all` has neither `--yes` nor `--dry-run`.
- The case does not exist, or there are no cases.
- A case with [`operators:`](reference.md#operators) is selected, or `jig.yaml`'s [`operators:`](reference.md#operators-the-sdp-operators-the-suite-needs) has something to install, and stackablectl is not on `PATH`.
- `jig.yaml` lists `operators:` and a case of the suite has its own.
- `--operator` or `--skip-operator` names an operator `jig.yaml`'s `operators:` does not list, `--release` names a release without a listed operator, or `jig.yaml` lists no `operators:` for `--release` to install.
- An operator `jig.yaml`'s `operators:` lists is [installed at another version](#the-operators-a-suite-installs), or another active run needs another version of it.
- The kubeconfig cannot be read.
- The cluster [does not serve a kind](#a-kind-the-cluster-does-not-serve) the run applies.
- `--parallel` is above 1 for a run that includes an [exclusive case](#an-exclusive-case).
- Another run is in an exclusive case, or the run's first case is exclusive and another run is active.
- Another run [kept the operators](#a-failed-case-that-installed-operators) of a failed case.
- `stackable-operators` carries another run's [install record](#jig-cleanup-and-the-lease), or a Deployment carries the stop label of an [`operator:`](#an-operator-a-killed-run-left-stopped) step.
- The run cannot write or read its [Lease](#an-exclusive-case) in `kube-system`, except for a 403 on a run with no exclusive case, which goes on without one.
- A [cluster-scoped name](#cluster_scoped) does not vary per combination.
- When the run starts, the kubeconfig's exec plugin or token file gives no credential.
- When the run starts, the API server rejects the credential (401 or 403), or presents a certificate the kubeconfig does not accept (an unknown CA, expired, or not valid for the server's name).

**`3`**: the environment broke the run.

- `jig run` stopped on [a failure that is not the test's](#a-failure-that-is-not-the-tests).
- An [exclusive case](#an-exclusive-case) later in the run could not have the cluster to itself.
- The Lease went 60 seconds without a renewal while an exclusive case ran, or a renewal found it deleted, so another run [may have shared the cluster](#a-jig-that-was-killed) with it.
- The API server did not answer when the run started.
- `jig.yaml`'s [`operators:`](#the-operators-a-suite-installs) could not be installed, or did not run their versions within 10 minutes, or stackablectl could not describe the release `--release` names.
- Before the first case, stackablectl exited 0 but printed no JSON object jig can read, or one of a format jig does not know, when listing the installed operators or describing the release `--release` names.
  The message names the command and quotes its output, cut at 20 lines or 2 KiB.

**`130`**: `jig run` was interrupted by Ctrl+C or SIGTERM.

`1` is kept for a red result, so a CI job can tell a broken product from a suite that never ran, which exits `2` with nothing created in the cluster.
`3` is for a CI job that retries a run the environment broke and reports a red one.
At startup the API server is asked for `/version` the same way as after a failed combination, and only a server that gives no answer exits `3`.
One that answers but refuses to list its API groups, rejects the credential or presents a certificate that is not accepted exits `2`, and so does a kubeconfig whose exec plugin or token file gives no credential, because a retry would fail the same way.
After a failed combination, a credential that is rejected or cannot be got, or a certificate that is not accepted, [stops the run](#a-failure-that-is-not-the-tests) and exits `3`, the same as a server that does not answer.
An APIService whose backend is down does not stop a run from starting, since startup lists the API groups without asking any of them for its kinds.
A request the API server answers with 429, 503 or 504 is retried three times over about two seconds, longer only when the server's `Retry-After` asks for it, before it fails.
A run that stopped after some combinations had already failed exits `3`, because the combinations it did not start have no result.
An interrupt exits `130` whatever else happened.

## A failure that is not the test's

Some failures say nothing about the combination that hit them and would repeat in every one still to run.
When a combination fails that way, the run stops:

```text
[1/2] STOPPED: helm release 'minio' could not connect: dial tcp 127.0.0.1:9: connect: connection refused. No further combination starts
[2/2] skipped: run stopped: variant=b
...
run stopped: helm release 'minio' could not connect: dial tcp 127.0.0.1:9: connect: connection refused
  It would fail what is left the same way, so jig did not start 1 combination
```

Three things count, and nothing else does:

- **The cluster does not answer.** After any combination fails, jig asks the API server for `/version`, which every identity may read, three times over about 6s.
  If every attempt fails, whether the server is unreachable, rejects the credential, presents a certificate that is not accepted or gives no answer within 10s, or the kubeconfig gives no credential, the cluster cannot run what is left.
- **Helm could not fetch the chart** for a `helm:` step with `repo:`, or with an `oci://` chart: the line of its error that names the repository's or registry's host carries `dial tcp`, which covers a name that does not resolve and a connection refused or timed out, or a TLS handshake timeout.
  A chart on disk never counts, and neither does an error saying the install or upgrade failed or that a webhook could not be called, because those come from the cluster, often from an operator under test that is not up yet.
  It does not count when `repo:` or `chart:` is templated either, because the address could then differ between combinations.
- **An API group fails discovery at teardown**, under `teardown: must_succeed`: the namespace still carries `NamespaceDeletionDiscoveryFailure` after the 30 seconds described in [teardown](#a-namespace-that-will-not-delete).
  The namespace controller cannot finish any namespace while the group fails, so every combination still to run would fail at teardown the same way.
  The combination that hit it fails at teardown as any other would.
  A `--cleanup-timeout` that ends the wait before the 30 seconds have passed leaves it a test failure, and the run goes on.
  Under `best_effort` the run goes on, because the tasks of the combinations still to run give a valid result and only their namespaces stay behind.

Everything else stays a test failure, because stopping on a failure that was the test's would hide the results of everything not yet run.
That includes an HTTP answer from a chart repository, such as a 404 or a chart version it does not have, a pod whose image cannot be pulled, and a refusal from an admission policy, any of which a dimension value can cause.

Combinations already running when the run stops finish and are reported as usual.
Those not yet started are `skipped` with the reason `run stopped`, and cases not yet started do not run.
The run exits 3 (see [Exit codes](#exit-codes)), and `--report-json` has a top-level `stopped`: `null` on a run that did not stop, otherwise its `reason` and `cases_not_started`, the cases that have no entry under `cases` because the run never reached them.

A cluster that cannot be reached when the run starts stops it before anything is created, naming the cluster from the startup block, and also exits 3.
`--report-json`, `--report-junit` and `--report-markdown` are still written: the JSON has an empty `cases`, `passed: false` and every case the run would have run under `stopped.cases_not_started`, the [JUnit XML](#junit-xml) has one `<error>` testcase carrying the reason, and the [Markdown](#markdown-for-a-pull-request) has the reason and the cases.
A run that [refused to start](#exit-codes), which exits 2, writes none of them, since it has no run to report.

The Kubernetes client's own log of each failed attempt is not printed.
`RUST_LOG=kube_client=debug` prints it on stderr, and `RUST_LOG` replaces the default filter, which passes only jig's and OpenTelemetry's errors.

## Saving a failed namespace

`--dump-dir <path>` writes what a failed combination's namespace held before teardown can delete it.
Point CI's artifact upload at the directory, since a CI job usually deletes the cluster whatever `--cleanup` kept.

```text
<path>/<namespace>/
  namespace.yaml                        the case, run and dimensions, as the namespace's labels
  events.txt                            every event, Normal and Warning, oldest first
  resources/<Kind>.<group>.yaml         every object of every kind the namespace can hold
  logs/<pod>/<container>.log
  logs/<pod>/<container>.previous.log   only for a container that has restarted
  operators/logs/<pod>/<container>.log  the logs of the operators the run used
  namespaces/<name>/                    the same for each of the case's namespaces:
  problems.txt                          only when something could not be saved
```

Each combination writes to its own namespace's directory, so `--all --parallel` needs nothing extra, and `--report-json` names the directory as `state_dump`, beside its `namespace`.
The failure report prints it as `state` under the namespace.

- It runs only when a task failed, and under every `--cleanup` mode, before the namespace is kept or deleted.
  `--dump-on always` saves every combination, passed ones included, for the evidence that a run passed for the right reason, such as a sidecar's log that shows a fix working.
  A passed combination whose save fails stays passed, and the failure is reported like any other.
  Each combination gets its own copy of the operators' logs, up to 4 MiB per container, so on a large suite those copies, not the namespace's own state, decide how much disk the directory takes.
- An interrupted run saves nothing, because a save can take a minute and Ctrl+C asked for the run to end.
- **The directory can hold credentials.** Only Secrets are redacted: a Secret keeps its keys and loses its values, its `stringData` and every annotation except jig's own.
  Everything else is written as the cluster holds it, including env values in Pods and StatefulSets, ConfigMaps, custom resources, and whatever a container prints.
  Before uploading it anywhere others can read, make sure the tests keep credentials in Secrets and the product does not log them.
- `managedFields` and the `kubectl.kubernetes.io/last-applied-configuration` annotation are left out of every object.
- A log is the last 10,000 lines, and at most 4 MiB of them.
  Past that the newest lines are missing and `problems.txt` says so.
  Init containers are included.
  A container that never started has no log and gets no file, and a previous log the kubelet has already discarded is named in `problems.txt` instead.
- Saving stops after 60 seconds and teardown goes ahead.
  What was written by then stays, and `problems.txt` says the rest is missing.
  The namespace, events and objects are written before the logs, so they are the parts most likely to be there.
- A kind that cannot be listed, or a log that cannot be read, is named in `problems.txt` and the output, and does not stop the rest.
- When the directory cannot be created, the output says so and the report has no `state` line, and `state_dump` is `null`.

Beside the test's namespace, the logs of the [operators the run used](#the-operators-a-run-used) are saved under `operators/`, bounded like the namespace's own logs and written after them.
They are the operators' logs at the time this combination was saved, so in a `--parallel` run they include what the operators did for other combinations.
An operator run outside the cluster has no pod, and its log is not saved.

The dump holds what the API server serves, and nothing from inside a container.
A file a product writes to its own volume, such as `/stackable/log/<container>/container.stdout.log`, is not in it: reading one needs `kubectl exec`, which fails in a container without a shell and in a pod that has finished.

## The images a combination ran

`--report-json` has `pod_images` on each combination: every image the namespace's containers and init containers ran, as the pod spec names it, mapped to the `imageID`s it resolved to.
A container started from a digest is listed under that digest reference, not under the tag its status reports, so the key matches what `--image` gave.
More than one `imageID` for an image means the tag moved while the pods were being pulled.

It is one pod list, read after the last task and before `--dump-dir` and teardown, under every `--cleanup` mode, with a 10-second limit.
A combination interrupted by Ctrl+C, or whose pods could not be read within the limit, has none.

It records what the namespace holds at that moment, so it misses:

- pods that are gone by then, which in an upgrade case means the images before the upgrade, and also pods a step deleted and Job pods removed by `ttlSecondsAfterFinished`;
- anything outside the namespace, such as the operators under test, which [The operators a run used](#the-operators-a-run-used) covers;
- a container that never pulled its image, such as one in `ImagePullBackOff`, which has no `imageID`.

A completed pod still in the namespace, such as a Job's, is recorded, init containers included.
The image name is the one the container runtime reports, which can differ from the one in the pod spec: `busybox:1.36` is recorded as `docker.io/library/busybox:1.36`, and containerd can name another tag that resolved to the same image.

## The operators a run used

Before the first combination, jig reads which operators serve the CRDs the run applies, and which build each one runs.
The startup block prints an `operator` line for each, and `--report-json` has them under `operators`, beside `cases`:

```json
"operators": {
  "operators": [
    {
      "service": "stackable-operators/zookeeper-operator",
      "crds": ["zookeeperclusters.zookeeper.stackable.tech", "zookeeperznodes.zookeeper.stackable.tech"],
      "containers": [
        {
          "namespace": "stackable-operators",
          "pod": "zookeeper-operator-deployment-6fc66f7f48-6lshl",
          "container": "zookeeper-operator",
          "image": "oci.stackable.tech/sdp/zookeeper-operator:26.7.0",
          "image_id": "oci.stackable.tech/sdp/zookeeper-operator@sha256:51d2b4f6…",
          "version": "26.7.0"
        }
      ]
    }
  ]
}
```

An operator is found through the conversion webhook of a CRD the run applies: the webhook names a Service, and the running pods behind the Service's selector are the operator.
That needs no knowledge of how an operator is named or installed.

- `version` is the first `git_version` in the first 16 KiB of the container's log, which is where a Stackable operator logs its build.
  It is absent for a process that logs none, and once the container's log has rotated past its start.
  Where one container behind the Service logs a version, the startup line leaves out the others, such as the CSI provisioner sidecar beside the listener operator.
  `containers` keeps them.
- `containers` is empty when no running pod is behind the Service, such as for an operator run from a local build with the Service routed to it.
  The startup line says `not running in the cluster`, and nothing records which build ran instead.
- `service_gone` is `true` when the Service itself does not exist, as for the CRDs a removed operator left behind, and absent otherwise.
  `containers` is then empty, the startup line says the Service does not exist, and the entry never counts as the operator when jig waits for `operators:` to start.
- A CRD whose conversion strategy names no Service is listed under `without_webhook`, and the startup block names it as unknown.
- A kind the run applies only through `helm:` or `run:` is not seen, since jig does not know what those install.
- It reads the CRD of each kind the run applies by name, then per operator its Service, one pod list and the start of each container's log.
- The read is limited to 10 seconds.
  When it fails or runs out, the startup block says why under `operator`, `operators` is absent from the JSON, and the run goes ahead.

## How long each step took

`--report-json` lists the steps of every task, passed or not, under the task's `steps`, in the order they started:

```json
"steps": [
  {"index": 0, "label": "apply 00-install.yaml", "outcome": "passed", "started": "2026-12-01T10:00:00.12Z", "elapsed_seconds": 2.5},
  {"index": 1, "label": "assert 01-assert.yaml", "outcome": "failed", "started": "2026-12-01T10:00:02.62Z", "elapsed_seconds": 60.25}
]
```

- `index` counts the task's steps from 0, as `--otlp` does, and `label` names the step as the live view and its `--otlp` span do.
- `started` is RFC 3339 and `elapsed_seconds` runs to the step's end, both taken when jig saw the step start and end.
- `outcome` is `passed`, `failed`, `cancelled` for a step the interrupt stopped, or `running` for one that never reported an end, whose `elapsed_seconds` is `null`.
- A step that never started is not listed: those after a failed step of the same task, and every step of a skipped task.

The same durations, and those of tasks, assertions and teardown, are spans under [`--otlp`](#traces--opentelemetry), which is the place to compare them across runs.

## JUnit XML

`--report-junit <path>` writes the run as JUnit XML for a CI system that shows test results as rows, such as a GitHub Actions test reporter, GitLab's test report or Jenkins.
It is written wherever `--report-json` is: after an interrupt or a stop too, including a cluster that did not answer at startup, but not for a run that refused to start, nor one that a second Ctrl+C or the forced exit ended.

Each case is a `<testsuite>` and each combination a `<testcase>`, named by its dimensions as `name=value, name=value`, or by the case when it has none, with the case as its `classname`.
The name has no `(custom image)` marker, so a combination keeps its test history whether or not it ran a custom image.
A task is not a testcase: tasks depend on each other, so one failure would show as a failed row followed by rows skipped because of it, and `--set` reproduces a combination, not a task.
The tasks are in the failure text instead, and neither tasks nor steps have a duration in the XML.
[`--report-json` has each step's](#how-long-each-step-took).

| Combination | JUnit |
| --- | --- |
| `passed` | no child element |
| `failed` | `<failure>`, its `message` the first failed task and the first line of its error |
| `errored` | `<error>`, its `message` the first line of the error |
| `expected_failure` | `<skipped>`, its `message` `expected failure: known defect <ref>`, its text the failure report as for `failed` |
| `unexpected_pass` | `<failure>`, its `message` `every task passed, so the defect <ref> may be fixed: remove known_defect` |
| `skipped` | `<skipped>`, its `message` the reason: `fail-fast`, `interrupted`, or `run stopped:` and why. Its text is the task timeline when the combination had started, so an interrupted one shows what its cancelled task was waiting for |
| no outcome | `<error>` with the `message` `no outcome recorded`, so it never reads as a pass |

The text of a `<failure>` or `<error>` is the combination's section of the failure report without colour: the task timeline, every failed task's error and output, the namespace and whether it was kept, `state` under `--dump-dir`, and the `reproduce` command.
`<system-out>` names each custom image as `image  <dimension>  <image>`, because the test case's name does not mark it, and for a passed combination whose namespace is still there names the namespace, as the failure report does after the run.
`time` is the combination's `elapsed_seconds` from `--report-json`, the test's duration without its teardown, and `0.000` for one that never finished, such as an errored or skipped combination.
Every `<testsuite>` has a `jig.stackable.tech/run` property, the [run id](#teardown-and-kept-namespaces), because `<testsuites>` cannot carry properties.
A `<testsuite>` and `<testsuites>` carry the sum of their testcases' `time`, which exceeds the wall clock when combinations ran in parallel.
When `--report-junit` and `--report-json` are both given and one cannot be written, the other is still written, and the error names every file that could not be.

A case a [stopped run](#a-failure-that-is-not-the-tests) never reached is a `<testsuite>` with one skipped `<testcase>` named after the case, where `--report-json` lists it under `stopped.cases_not_started`.
A run stopped before its first case also has a `<testsuite>` named `jig` with one `<error>` testcase named `startup`, whose `message` is `run stopped:` and the reason, so the document does not read as nothing but skipped rows.
A character XML 1.0 does not allow, such as U+FFFF or a control character in a dimension value, is written as U+FFFD, since XML cannot carry it even as a character reference.

## A known defect

A combination its case's [`known_defect:`](reference.md#known_defect) covers ends as `expected_failure` when a task failed, which counts as passed, or as `unexpected_pass` when every task passed, which counts as failed.

- The plain output's last line for the combination is `Scenario FAILED AS EXPECTED` with the reference, or `Scenario PASSED UNEXPECTEDLY` with the message to remove the marker.
- The closing count adds `1 expected failure` when there is one, and the table under it lists each as `XFAILED` with `known defect: <ref>`, also under the live view and for a run of one combination.
  An unexpected pass is `XPASSED`, and its failure report says the defect may be fixed.
- `--report-json` gives the combination `outcome: expected_failure` or `outcome: unexpected_pass` and `known_defect` with its `ref` and `reason`, and its top-level `passed` counts an expected failure as passed.
  An expected failure whose teardown then failed it under `teardown: must_succeed` is `outcome: failed`, still with `known_defect`, and `--otlp` gives it `jig.known_defect.ref` without `jig.known_defect`.
  Its `schema` is `2`, because a reader that knows only the other outcomes would misread these two.
- `--report-junit` skips an expected failure and fails an unexpected pass, as [the table](#junit-xml) shows, because JUnit has no expected failure and a skipped testcase is neither green nor red to a test reporter.
- `--report-markdown` counts expected failures in its headline, marks their rows `⚠️ expected failure` and lists them with their reference and reason after the failures.
- `--otlp` sets `jig.known_defect` and `jig.known_defect.ref` on the combination's span, whose `test.case.result.status` is `pass` for an expected failure.

## A repeated run

Under [`--repeat`](reference.md#measuring-a-flaky-failure) above 1, every attempt is an entry of its own in every report, and the reports add how the attempts of each combination came out.

- `--report-json` gives each entry under `combinations` an `attempt`, from 1, and each case a `repeats` list with one entry per combination: its `dimensions`, `attempts` (the `--repeat` value), and how many attempts `passed`, `failed` and were `skipped`.
  An errored attempt or one without an outcome counts as failed.
  Without `--repeat`, neither field is there.
- `--report-junit` has one `<testcase>` per attempt, all attempts of a combination sharing the combination's name, so a CI system keeps one test history for it.
  `<system-out>` says `attempt  2 of 10`.
- `--report-markdown` names each row `…, attempt 2/10` and lists after the headline how many attempts of each combination failed, those with a failed attempt first.
  The headline counts attempts.
- The run's closing count is of attempts.

## Splitting a run over several clusters

`--shard i/n` runs the i-th of n parts of a run, so n CI jobs, each with its own cluster and the same flags, run it once between them:

```bash
jig run --all --test-directory tests/jig --shard 2/4 --report-junit results/junit-2.xml
```

jig only splits the run.
Creating the clusters and starting the jobs is CI's, as in [the example below](#a-sharded-run-in-github-actions).

- The unit is a combination, not a case, because one case often holds most of a suite's combinations: an operator's `smoke` case can be 32 of 43.
- The combinations are dealt out in turn, in the order `jig list cases --expanded` lists them: cases by name, each case's combinations in the order its dimensions expand.
  Combination 1 goes to shard 1, combination 2 to shard 2, combination n+1 to shard 1 again.
  So the parts differ in size by one at most, and every job computes the same split from the same checkout and flags.
- Every job has to pass the same `--all`, `--preset`, `--set`, `--case`, `--add` and `--image`, since they decide what is being split.
  Several `--case` flags have to name the same cases in every job, in any order, since the cases run in the suite's order.
  Adding a case or a dimension value moves combinations between shards, which does not matter between runs.
- A combination's `--repeat` attempts stay in one shard.
- A shard that gets no combination, because n is larger than the run, runs nothing and exits `0`.
  A selection that matches nothing is refused before the split, in every shard alike, as without `--shard`.
- An [exclusive case](#an-exclusive-case) still has its cluster to itself: each shard takes its own Lease on its own cluster for the combinations it was dealt.
  `--parallel` above 1 with an exclusive case is refused in every shard, also in one the case's combinations do not fall to, so the refusal does not come and go with the split.
- `i` runs from 1 to `n`.
  Anything else, including `0/4` and `5/4`, is refused at startup, before anything connects to a cluster.
- The [startup block](reference.md#the-startup-block) has a `shard` line, `2/4 of 7 cases, 43 combinations`, and its `plan` line counts the shard's part.
  `--report-json` has a top-level `"shard": "2/4"`, `--report-junit` a `jig.stackable.tech/shard` property beside `jig.stackable.tech/run` in every `<testsuite>`, and `--report-markdown` `--shard 2/4` in its setup line.
  Each job has its own run id.
  The shard is what tells their reports apart.

### A sharded run in GitHub Actions

The job in [Running jig in CI](#running-jig-in-ci), as four jobs with a cluster each.
Only the lines that change are shown:

```yaml
jobs:
  jig:
    runs-on: ubuntu-24.04
    strategy:
      fail-fast: false
      matrix:
        shard: [1, 2, 3, 4]
    steps:
      # ... env, checkout and the cluster as in the unsharded job ...

      - name: Run jig
        run: |
          mkdir -p "$RUNNER_TEMP/jig"
          docker run --rm --init --network host --user "$(id -u):$(id -g)" \
            -v "$HOME/.kube/config:/kubeconfig:ro" -e KUBECONFIG=/kubeconfig \
            -v "$GITHUB_WORKSPACE:/work:ro" -v "$RUNNER_TEMP/jig:/results" \
            "$JIG_IMAGE" run --all --test-directory tests/jig --parallel 2 --release "$SDP_RELEASE" \
            --shard "${{ matrix.shard }}/4" \
            --report-junit /results/junit.xml --dump-dir /results/dump

      - name: Upload the results
        if: ${{ !cancelled() }}
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: jig-results-${{ matrix.shard }}
          path: ${{ runner.temp }}/jig/
          if-no-files-found: ignore
```

- `fail-fast: false` keeps the other shards running when one fails, so one run reports every failure.
- The `4` in `--shard` and the length of the `shard` list have to agree.
  A list longer than the number is refused in the jobs past it.
  A shorter one leaves combinations unrun without anything saying so.
- Each artifact needs its own name, since two jobs uploading to one name fail.
- With `--parallel` the shards' clusters each run that many combinations at once, so four shards at `--parallel 2` run eight.

## Markdown for a pull request

`--report-markdown <path>` writes the run as GitHub-flavoured Markdown, to post as a comment on a pull request or an issue:

```bash
jig run --all --parallel 2 --report-markdown report.md
gh pr comment 123 --body-file report.md
```

jig posts nothing itself and needs no GitHub token.
The file is written wherever `--report-json` is, including after an interrupt or a stop, and when both are given and one cannot be written, the other still is.

````markdown
`znode`: **1/3 passed** in 312.4 s, 1 failed, 1 skipped.

| Test | Result | Duration |
|---|---|---|
| `zookeeper_version=3.9.5` | ❌ failed | 300.0 s |
| `zookeeper_version=3.9.4` | ✅ passed | 41.0 s |
| `zookeeper_version=3.9.6` | ⏭️ skipped, `fail-fast` | – |

<details>
<summary>❌ <code>zookeeper_version=3.9.5</code></summary>

`check-znode` failed:

```
assertion timed out after 5m
StatefulSet/zk-server-default: readyReplicas 0 != 1
```

Reproduce:

```sh
jig run --case znode --set zookeeper_version=3.9.5
```

</details>

Setup: jig <version>, cluster facts `openshift=false (detected)`, `--parallel 2`.
````

- The headline names the case when the run had one, and counts combinations as the end of the run does: one that errored or has no outcome counts as failed.
  The duration is the run's wall clock, from the first case to the report.
- The table has one row per combination, failed and errored ones first.
  A row is named by the combination's dimensions, by the case when it has none, and by both as `case (dimensions)` when the run had several cases.
  A duration is the test's, without its teardown, and `–` for one that never finished.
- Each failed or errored combination gets a collapsed section with the error of every task that failed, or the combination's own error, the last diff of a failed assertion, and its reproduce command.
  An error or a diff shows its first 15 lines, each cut at 200 characters, and says how many lines it left out.
  The rest is in the failure report on the terminal.
- A [stopped run](#a-failure-that-is-not-the-tests) says why after the headline, and names the cases it never reached.
  One stopped before its first combination has no headline and opens with the reason.
- The comment stays under 60 000 characters, below GitHub's limit of 65 536.
  The headline, the stop reason and the setup line are always kept.
  What is left goes to the rows of failed combinations first, then to the failure sections, then to the rows of passed and skipped ones, so a large table never pushes out a failure.
  Each is cut once the next one would not fit, and a line counts what was left out.
- The setup line has the jig version, the [cluster facts](reference.md#cluster-facts), the startup block's `operator` lines as [the operators a run used](#the-operators-a-run-used) describes, `--parallel` when it is above 1, and every `--set` const, `--image` and `--add`.

Every name, dimension value and error is in a code span or a code block, so a value holding `|`, a backtick, HTML, `@name` or `#123` renders as text and does not split a table row, mention anyone or link an issue.
A namespace, a kept namespace and a cleanup warning are not in the comment.
The terminal and `--report-json` have them.

## Traces / OpenTelemetry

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

**A failed assertion carries its own diff.** `jig.diff` holds the rendered diff and `otel.status_description` says `assertion never matched`, so the trace answers "what was wrong" without going back to the terminal.

| Span | When |
| --- | --- |
| `case <name>` | the run, the root |
| `combination <dims>` | one set of dimension values |
| `task <id>` | a DAG node |
| `step <label>` | one action in a task |
| `assert <Kind>/<name>` | one asserted object, for as long as it is polled |
| `state_dump` | saving a failed namespace under `--dump-dir`. Each thing it could not save is a `state_dump.not_saved` event on it |
| `cleanup` | the ordered teardown, which is usually the surprise. Each delete it could not do is a `cleanup.warning` event on it |

Attributes use OpenTelemetry conventions where they exist: `test.suite.name`, `test.case.name`, `test.case.result.status`, `k8s.namespace.name`, `process.command_line`, `process.exit.code`, `http.request.method`, `url.full`, `server.address`, `server.port`, `http.response.status_code`, `k8s.pod.name`, `k8s.container.name`, `file.path`, `file.directory`, `error.type`, and `jig.*` for the rest: `jig.case`, `jig.combination.index`, `jig.dimension.<name>` per dimension, `jig.task.id`, `jig.step.index`, `jig.step.label`, `jig.step.items`, `jig.resource.kind`/`jig.resource.name`/`jig.resource.api_version`, `jig.helm.release`, `jig.helm.chart`, `jig.operators.release` and `jig.operators.versions` (`<operator>=<version>`, comma-separated), `jig.operator`, `jig.operator.replicas` and `jig.operator.restored_after` (`passed`, `failed` or `cancelled`), `jig.namespace`, `jig.var.name`, `jig.var.value`, `jig.var.from_task`, `jig.condition`, `jig.skip.reason`, `jig.cancel.reason`, `jig.remains.window_ms`, `jig.wait.limit_ms`, `jig.elapsed_ms`, `jig.known_defect` (`expected_failure` or `unexpected_pass`) and `jig.known_defect.ref` on a combination its case's [`known_defect:`](reference.md#known_defect) covers, `jig.detail`, `jig.diff`, `jig.log.lines`, `jig.log.cut`, `jig.rejected`, the text a [`rejected:`](reference.md#rejected-the-request-has-to-be-refused-for-this-reason) step expects, on its step span, and `jig.service_account`, a step's [`as:`](reference.md#as-run-a-step-as-a-serviceaccount) as written, on its step span.

**Every span below the case root names its case, its combination and its namespace.**
Filtering on `k8s.namespace.name` or `jig.combination.index` gathers one combination's whole subtree while the run is still going, which matters because a span reaches the collector when it ends and its parents stay open until the run finishes.
The case root carries neither: it is the parent of every combination, so it belongs to no single one.

Runner actions are span *events* rather than spans, since they are instants: `manifest.applying`, `manifest.applied`, `patch.applied`, `object.deleted` (one per object a `delete:` step took), `object.recreated`, `var.bound`, `value.bound`, `value.carried`, `assertion.retrying`, `remains.holding`, `remains.held`, `kind.waiting`, `kind.served`, `helm.installing`, `helm.installed`, `operators.ready`, `operator.stopped`, `operator.started`, `command.started`, `command.control_ran`, `command.completed`, `check.passed`, `task.skipped`, `task.cancelled`, `step.cancelled`, `task.condition_met`, `scenario.cancelled`, `scenario.paused` (a [`--pause-on-failure`](reference.md#pausing-at-a-failure) pause, at the moment it starts to wait), `namespace.empty`, `namespace.created`.
`command.failed` and `check.failed` are events whose `error.type` repeats the name, and `assertion.failed` is the event for a failed assertion that has no span of its own.
A `rejected:` step's refusal is a `request.rejected` event carrying the API server's message, or the command's line with the text, in `jig.detail`.
When the step fails instead, its span carries `error.type` `accepted` or `rejected-otherwise` and a `rejection.failed` event.
An [`http:`](reference.md#http-a-request-from-a-pod) step's request is an `http.answered` event, and its control's an `http.control_answered` event, each carrying OpenTelemetry's HTTP client attributes: `http.request.method`, `url.full`, `server.address`, `server.port`, and `http.response.status_code`, or for a request that got no answer `error.type` with jig's name for the failure (`_OTHER` for one it has no name for) and curl's line in `jig.detail`.
The step's own request puts the same attributes on its step span, except `error.type` on a step with `rejected:`, where getting no answer is the claim.
A command's [`control:`](reference.md#control-on-a-command-the-same-command-has-to-succeed-first) is a `command.control_ran` event carrying `process.command_line`, `process.exit.code` and, when it ran as another identity than the step, `jig.service_account`, which is `jig` for `as: null`.
A `check:` records the attempt that ended it.
The attempts before it are its `assertion.retrying` events.
A [`log:`](reference.md#log-lines-in-a-containers-log) step's read of one container is a `log.read` event carrying `k8s.pod.name`, `k8s.container.name`, the lines read in `jig.log.lines`, and `jig.log.cut`, true when the log went on past the 16 MiB jig reads.
A [`bind:`](reference.md#bind-a-value-a-command-printed) is a `value.bound` event on its step, and a task reading a value another task bound gets a `value.carried` event naming that task in `jig.var.from_task`.
A secret's events carry no `jig.var.value`.
An [`operator:`](reference.md#operator-stop-an-operator-for-part-of-a-task) step's stop is an `operator.stopped` event and its start an `operator.started` event, each with `jig.operator`, `k8s.deployment.name`, `k8s.namespace.name` of the operator's Deployment, and `jig.operator.replicas`.
A start at the end of the task that stopped it carries `jig.operator.restored_after` too.
Each of a case's [`namespaces:`](reference.md#namespaces) is a `namespace.created` event on the combination's span, with the name the case declares in `jig.namespace` and the generated one in `k8s.namespace.name`.
The `k8s.namespace.name` every span carries stays the run's own.
A failed assertion span carries `error.type` `assertion_failed`, and a failed task span `task_failed`.

To look at one:

```bash
docker run -d --name jaeger -p 16686:16686 -p 4318:4318 jaegertracing/all-in-one:1.76.0
jig run --case some-fail --test-directory examples/failing/tests --all --otlp http://localhost:4318
# then open http://localhost:16686 and pick the service "jig"
```

`--otlp` with no value uses `OTEL_EXPORTER_OTLP_ENDPOINT`.
A bare base URL gets `/v1/traces` appended.
A URL with a path of its own is used as given.
Spans left open by an interrupted run are closed on the way out, so Ctrl+C still produces a usable trace.
Export problems are reported through `tracing`, so `RUST_LOG=warn` reports a collector that is not listening.

## Running jig in CI

A GitHub Actions job that runs an operator repository's jig suite against a throwaway cluster, with jig pinned to a release.
jig installs the operators the suite's `jig.yaml` lists, at the versions of the SDP release the job names.
It uses the container image, which carries jig with pinned kubectl, helm and stackablectl, so nothing but Docker is needed on the runner:

```yaml
jobs:
  jig:
    runs-on: ubuntu-24.04
    permissions:
      contents: read
    env:
      JIG_IMAGE: oci.stackable.tech/sdp/jig:0.1.0
      KIND_VERSION: v0.33.0
      KIND_SHA256: aee6151561422756b764a4ae28e7f44cda5af5a9eead3cc9985112b1de8d8e0d
      KIND_NODE_IMAGE: kindest/node:v1.35.8@sha256:07b2536e30b803ed61d1677a79df6115f798ce64c80f9e22f6ed45afd09323c0
      SDP_RELEASE: "26.7"
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false

      - name: Create a kind cluster
        run: |
          curl -sSfL -o "$RUNNER_TEMP/kind" "https://github.com/kubernetes-sigs/kind/releases/download/$KIND_VERSION/kind-linux-amd64"
          echo "$KIND_SHA256  $RUNNER_TEMP/kind" | sha256sum -c -
          sudo install -m 0755 "$RUNNER_TEMP/kind" /usr/local/bin/kind
          kind create cluster --image "$KIND_NODE_IMAGE" --wait 120s

      - name: Run jig
        run: |
          mkdir -p "$RUNNER_TEMP/jig"
          docker run --rm --init --network host --user "$(id -u):$(id -g)" \
            -v "$HOME/.kube/config:/kubeconfig:ro" -e KUBECONFIG=/kubeconfig \
            -v "$GITHUB_WORKSPACE:/work:ro" -v "$RUNNER_TEMP/jig:/results" \
            "$JIG_IMAGE" run --all --test-directory tests/jig --parallel 2 --release "$SDP_RELEASE" \
            --report-junit /results/junit.xml --dump-dir /results/dump

      - name: Upload the results
        if: ${{ !cancelled() }}
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: jig-results
          path: ${{ runner.temp }}/jig/
          if-no-files-found: ignore
```

- The tag in `JIG_IMAGE` is a jig release, `x.y.z` from the `jig-x.y.z` tag that published it.
  The image path is whatever `IMAGE_REGISTRY` and `IMAGE_REPOSITORY` in jig's `release.yml` publish to.
- `--release` installs the operators the suite lists at the versions that SDP release names, and the reports name the release.
  See [The operators a suite installs](#the-operators-a-suite-installs).
  Without it, jig installs the versions `jig.yaml` gives, which is `0.0.0-dev` in an operator repository.
- `--network host` lets the container reach the API server at the `127.0.0.1` address kind writes into the kubeconfig.
  `--user` makes the results belong to the runner, and the image's `HOME` is writable by any UID for the helm and kubectl caches.
- To test the pull request's own operator build, add `--operator zookeeper=0.0.0-pr123`, which replaces that one operator's version and keeps the release's for the others.
- kubectl supports an API server one minor version either side of its own, so the node image's Kubernetes version has to stay within one minor of the image's kubectl, which `jig --version` does not show: `docker run --rm --entrypoint kubectl "$JIG_IMAGE" version --client` does.
- A k3d cluster works the same way: `k3d cluster create jig --image rancher/k3s:<version>` in place of the kind step.
- Without a TTY the output is one line per event, which is what a CI log wants, so `--progress plain` is not needed.
- A failed task in `--report-json` has its `error`, which names a command's exit code and the last line of its stderr, and its `output`, the same text the failure report prints under the task's error: the commands, what they wrote and the assertion diffs, with the middle elided past 80 events.
  A task with [`rejected:`](reference.md#rejected-the-request-has-to-be-refused-for-this-reason) steps, passed or failed, lists them under `rejections`, each with its `request`, the `expected` text as the scenario declares it (a pattern as `{$jig/regex: '<pattern>'}`), the `outcome` (`rejected`, `accepted` or `rejected-otherwise`) and the `message`: the API server's, or for a `run:` or `check:` the line of output with the text, or how the command exited.
- The step fails on any exit code other than `0`.
  To retry only a run the environment broke, check for [`3`](#exit-codes) in a wrapper.
  A red result is `1`.
- [The dump directory can hold credentials](#saving-a-failed-namespace), and an artifact can be downloaded by anyone who can read the repository.

The release also has static Linux binaries, for a job that runs jig directly with the runner's own kubectl and helm.
`gh release download` needs a token, and the job's own `github.token` is enough.

```yaml
      - name: Install jig
        env:
          GH_TOKEN: ${{ github.token }}
        run: |
          gh release download jig-0.1.0 --repo stackabletech/jig \
            --pattern 'jig-x86_64-unknown-linux-musl*' --dir "$RUNNER_TEMP"
          (cd "$RUNNER_TEMP" && sha256sum -c jig-x86_64-unknown-linux-musl.sha256)
          sudo install -m 0755 "$RUNNER_TEMP/jig-x86_64-unknown-linux-musl" /usr/local/bin/jig
```

A job that runs jig directly needs stackablectl on `PATH` for the operator install, or `--skip-release` with the operators installed another way.

### Building jig in the job

To test a commit of `stackabletech/jig` that is in no release, a job builds jig from it with cargo:

```yaml
      - name: Install jig
        env:
          JIG_TOOLCHAIN: <channel>
        run: |
          rustup toolchain install "$JIG_TOOLCHAIN" --profile minimal
          cargo "+$JIG_TOOLCHAIN" install --locked --git https://github.com/stackabletech/jig.git --rev <commit> jig-cli
```

Pin `--rev` to a commit, so the job does not change with every push to jig's `main`.
`JIG_TOOLCHAIN` is the `channel` in jig's `rust-toolchain.toml` at that commit, because `cargo install --git` ignores that file and would build with whatever toolchain the runner has.
The job then runs `jig` from `~/.cargo/bin` with the runner's own kubectl and helm, and with stackablectl installed for the operator install.
