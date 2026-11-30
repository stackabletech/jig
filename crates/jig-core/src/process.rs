//! Running a shell command for a step or for teardown: its process group, its pipes and its
//! deadline.
//!
//! The group is what [`crate::interrupt`] signals on Ctrl+C.
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

use crate::{
    interrupt::{self, OnInterrupt, ProcessGroup},
    reactor::{CommandCutOff, CommandOutput, Stdin, TERM_GRACE},
};

/// How long a finished command's pipes are read once it has exited.
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// `command` under `bash -euo pipefail` in its own process group, with what the first Ctrl+C does
/// to it, and `kubeconfig` as its `KUBECONFIG` when given.
///
/// Fails with [`CommandCutOff`] when `deadline` passes first, carrying what the command wrote.
pub(crate) async fn run_in_group(
    command: &str,
    cwd: &Path,
    stdin: Stdin,
    deadline: Option<Instant>,
    on_interrupt: OnInterrupt,
    kubeconfig: Option<&Path>,
) -> Result<CommandOutput> {
    let started = Instant::now();
    let mut builder = tokio::process::Command::new("bash");
    if let Some(kubeconfig) = kubeconfig {
        builder.env("KUBECONFIG", kubeconfig);
    }
    builder
        .args(["-euo", "pipefail", "-c", command])
        .current_dir(cwd)
        // Its own process group, so Ctrl+C reaches jig and not the child. Sharing jig's group
        // lets the terminal kill a `helm` first, which arrives as a step failure rather than a
        // cancellation, and teardown never runs.
        .process_group(0)
        .stdin(if stdin == Stdin::Closed {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Without this a timed-out command keeps running after jig stops waiting for it.
        .kill_on_drop(true);

    let mut child = builder.spawn().context("failed to execute command")?;
    // Declared after `child` so it drops first: the leader is at worst an unreaped zombie when
    // the group is signalled, so its id cannot have been reused.
    let group = ProcessGroup::register(
        child
            .id()
            .expect("a child that has not been awaited must have an id"),
        on_interrupt,
    );

    // Closing it is the end of file the command waits for, so it lives until the command exits,
    // or until the deadline returns early and drops it.
    let held_stdin = match stdin {
        Stdin::Closed => None,
        Stdin::Text(input) => {
            use tokio::io::AsyncWriteExt;
            // Dropped after writing so the child sees EOF; helm's `-f -` blocks until it does.
            let mut pipe = child
                .stdin
                .take()
                .expect("stdin must be piped, as set above");
            pipe.write_all(input.as_bytes())
                .await
                .context("failed to write stdin to command")?;
            drop(pipe);
            None
        }
        Stdin::HeldOpen => child.stdin.take(),
    };

    // Read here rather than by `wait_with_output`, so what the command wrote survives the
    // deadline ending it: `read_to_end` grows the buffer as bytes arrive.
    let mut stdout_pipe = child
        .stdout
        .take()
        .expect("stdout must be piped, as set above");
    let mut stderr_pipe = child
        .stderr
        .take()
        .expect("stderr must be piped, as set above");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let exited = async {
        use tokio::io::AsyncReadExt;
        let reads = async {
            let (out, err) = tokio::join!(
                stdout_pipe.read_to_end(&mut stdout),
                stderr_pipe.read_to_end(&mut stderr),
            );
            out.and(err).map(|_| ())
        };
        tokio::pin!(reads);
        let (status, read) = tokio::select! {
            status = child.wait() => (status, None),
            read = &mut reads => (child.wait().await, Some(read)),
        };
        let status = status.context("failed to execute command")?;
        // A process the command left in the background can hold the pipes open for as long as
        // it runs. Its group is left alone, as for any finished command, and only the reading
        // stops.
        let read = match read {
            Some(read) => read,
            None => tokio::time::timeout(PIPE_GRACE, &mut reads)
                .await
                .unwrap_or(Ok(())),
        };
        read.context("failed to read the command's output")?;
        Ok::<_, anyhow::Error>(status)
    };
    // Boxed so it can be dropped before `stdout` and `stderr` are read on a cut-off.
    let mut exited = Box::pin(exited);
    let status = match deadline {
        Some(deadline) => {
            let Ok(status) = tokio::time::timeout_at(deadline.into(), &mut exited).await else {
                let ran_for = started.elapsed();
                let kill_at = Instant::now() + TERM_GRACE;
                group.terminate();
                // Waiting on `exited` reaps the shell and keeps reading what its trap writes.
                let exited_in_grace = tokio::time::timeout_at(kill_at.into(), &mut exited)
                    .await
                    .is_ok();
                drop(exited);
                if exited_in_grace {
                    group.finished_after_terminate(kill_at).await;
                } else {
                    // `kill_on_drop` would reach the shell alone.
                    group.kill();
                }
                return Err(CommandCutOff {
                    ran_for,
                    stdout: String::from_utf8_lossy(&stdout).to_string(),
                    stderr: String::from_utf8_lossy(&stderr).to_string(),
                    killed: !exited_in_grace,
                }
                .into());
            };
            status?
        }
        None => (&mut exited).await?,
    };
    drop(exited);
    if on_interrupt == OnInterrupt::Terminate && interrupt::is_interrupted() {
        // The interrupt sent the group SIGTERM.
        group
            .finished_after_terminate(Instant::now() + TERM_GRACE)
            .await;
    } else {
        group.finished();
    }
    drop(held_stdin);

    Ok(CommandOutput {
        exit_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
    })
}
