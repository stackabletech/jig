use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Semaphore;

use crate::ci_renderer::CiRenderer;
use crate::config::{Config, Scenario};
use crate::executor::{RunOptions, Runner};
use crate::reactor::Reactor;

pub struct MatrixOptions {
    pub parallel: usize,
}

pub struct MatrixResult {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total: usize,
}

pub struct MatrixRunner;

impl MatrixRunner {
    pub async fn run(
        name: &str,
        scenario: &Scenario,
        config: &Config,
        test_dir: &Path,
        opts: &RunOptions,
        matrix_opts: &MatrixOptions,
        combinations: &[HashMap<String, serde_yaml::Value>],
        reactor: Arc<dyn Reactor>,
    ) -> Result<MatrixResult> {
        let semaphore = Arc::new(Semaphore::new(matrix_opts.parallel));
        let cancel = Arc::new(AtomicBool::new(false));
        let fail_fast = opts.fail_fast;

        let mut handles = Vec::new();

        for dims in combinations {
            let permit = semaphore.clone().acquire_owned().await?;
            let runner = Runner::new(reactor.clone());
            let scenario = scenario.clone();
            let config = config.clone();
            let opts = opts.clone();
            let dims = dims.clone();
            let test_dir = test_dir.to_path_buf();
            let name = name.to_string();
            let cancel = cancel.clone();
            let label = format_combination_label(&name, &dims);

            let handle = tokio::spawn(async move {
                let _permit = permit;

                if cancel.load(Ordering::Relaxed) {
                    return (label, None);
                }

                eprintln!("Starting {label} ...");

                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

                let result = runner
                    .run_scenario(&name, &scenario, &config, &test_dir, &opts, &dims, tx)
                    .await;

                // Collect events after run_scenario completes (tx is dropped inside run_scenario
                // when all sends are done, but rx stays alive here)
                let mut events = Vec::new();
                while let Ok(event) = rx.try_recv() {
                    events.push(event);
                }

                if let Ok(ref r) = result {
                    if !r.passed && fail_fast {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }

                (label, Some((result, events)))
            });

            handles.push(handle);
        }

        let mut renderer = CiRenderer::new();
        let mut passed = 0;
        let mut failed = 0;
        let mut skipped = 0;

        for handle in handles {
            let (label, outcome) = handle.await?;
            match outcome {
                Some((Ok(result), events)) => {
                    for event in &events {
                        renderer.on_event(&label, event);
                    }
                    let output = renderer.finish_combination(&label);
                    print!("{output}");

                    if result.passed {
                        passed += 1;
                    } else {
                        failed += 1;
                    }
                }
                Some((Err(e), events)) => {
                    for event in &events {
                        renderer.on_event(&label, event);
                    }
                    let output = renderer.finish_combination(&label);
                    print!("{output}");
                    eprintln!("  Error: {e:#}");
                    failed += 1;
                }
                None => {
                    println!("=== {label} ===\n  Skipped (fail-fast)\n");
                    skipped += 1;
                }
            }
        }

        let summary = renderer.format_summary(passed, failed);
        print!("{summary}");

        Ok(MatrixResult {
            passed,
            failed,
            skipped,
            total: combinations.len(),
        })
    }
}

fn format_combination_label(
    name: &str,
    dims: &HashMap<String, serde_yaml::Value>,
) -> String {
    let mut pairs: Vec<_> = dims.iter().collect();
    pairs.sort_by_key(|(k, _)| (*k).clone());
    let dim_str: String = pairs
        .iter()
        .map(|(k, v)| {
            let val = match v {
                serde_yaml::Value::Bool(b) => b.to_string(),
                serde_yaml::Value::String(s) => s.clone(),
                other => format!("{other:?}"),
            };
            format!("{k}={val}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{name} [{dim_str}]")
}
