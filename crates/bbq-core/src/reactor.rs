use anyhow::Result;
use async_trait::async_trait;
use serde_yaml::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[async_trait]
pub trait Reactor: Send + Sync {
    async fn apply(&self, namespace: &str, resource: &Value) -> Result<()>;
    async fn get(
        &self,
        namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value>;
    async fn create_namespace(&self, name: &str) -> Result<()>;
    async fn delete_namespace(&self, name: &str) -> Result<()>;
    async fn run_command(&self, command: &str) -> Result<CommandOutput>;
}

// -- Mock Reactor for testing --

pub struct MockReactor {
    applied: Arc<Mutex<Vec<Value>>>,
    resources: Arc<Mutex<HashMap<String, Value>>>,
    command_results: Arc<Mutex<HashMap<String, CommandOutput>>>,
    namespaces_created: Arc<Mutex<Vec<String>>>,
    namespaces_deleted: Arc<Mutex<Vec<String>>>,
    namespace_deletion_error: Arc<Mutex<Option<String>>>,
    command_failures: Arc<Mutex<HashMap<String, usize>>>,
    hanging_commands: Arc<Mutex<HashSet<String>>>,
    command_attempts: Arc<Mutex<HashMap<String, usize>>>,
    delayed_resources: Arc<Mutex<HashMap<String, (Instant, Value)>>>,
}

impl MockReactor {
    pub fn new() -> Self {
        Self {
            applied: Arc::new(Mutex::new(Vec::new())),
            resources: Arc::new(Mutex::new(HashMap::new())),
            command_results: Arc::new(Mutex::new(HashMap::new())),
            namespaces_created: Arc::new(Mutex::new(Vec::new())),
            namespaces_deleted: Arc::new(Mutex::new(Vec::new())),
            namespace_deletion_error: Arc::new(Mutex::new(None)),
            command_failures: Arc::new(Mutex::new(HashMap::new())),
            hanging_commands: Arc::new(Mutex::new(HashSet::new())),
            command_attempts: Arc::new(Mutex::new(HashMap::new())),
            delayed_resources: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Make a resource appear only after `delay`, modelling something that takes time to become
    /// ready. Until then `get` reports it as missing, so assertions keep polling.
    pub fn set_resource_after(
        &self,
        api_version: &str,
        kind: &str,
        name: &str,
        delay: Duration,
        value: Value,
    ) {
        let key = format!("{api_version}/{kind}/{name}");
        self.delayed_resources
            .lock()
            .expect("lock poisoned")
            .insert(key, (Instant::now() + delay, value));
    }

    /// Make `command` exit 1 for its first `times` invocations, then behave normally. Models a
    /// check that is legitimately false right after a deploy and becomes true shortly after.
    pub fn fail_command_times(&self, command: &str, times: usize) {
        self.command_failures
            .lock()
            .expect("lock poisoned")
            .insert(command.to_string(), times);
    }

    /// Make `command` never return.
    pub fn hang_command(&self, command: &str) {
        self.hanging_commands
            .lock()
            .expect("lock poisoned")
            .insert(command.to_string());
    }

    pub fn command_attempts(&self, command: &str) -> usize {
        self.command_attempts
            .lock()
            .expect("lock poisoned")
            .get(command)
            .copied()
            .unwrap_or(0)
    }

    pub fn fail_namespace_deletion(&self, error: &str) {
        *self
            .namespace_deletion_error
            .lock()
            .expect("lock poisoned") = Some(error.to_string());
    }

    pub fn set_resource(&self, api_version: &str, kind: &str, name: &str, value: Value) {
        let key = format!("{api_version}/{kind}/{name}");
        self.resources
            .lock()
            .expect("lock poisoned")
            .insert(key, value);
    }

    pub fn set_command_result(
        &self,
        command: &str,
        exit_code: i32,
        stdout: &str,
        stderr: &str,
    ) {
        self.command_results.lock().expect("lock poisoned").insert(
            command.to_string(),
            CommandOutput {
                exit_code,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            },
        );
    }

    pub fn applied_resources(&self) -> Vec<Value> {
        self.applied.lock().expect("lock poisoned").clone()
    }

    pub fn created_namespaces(&self) -> Vec<String> {
        self.namespaces_created
            .lock()
            .expect("lock poisoned")
            .clone()
    }

    pub fn deleted_namespaces(&self) -> Vec<String> {
        self.namespaces_deleted
            .lock()
            .expect("lock poisoned")
            .clone()
    }
}

impl Default for MockReactor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Reactor for MockReactor {
    async fn apply(&self, _namespace: &str, resource: &Value) -> Result<()> {
        self.applied
            .lock()
            .expect("lock poisoned")
            .push(resource.clone());
        Ok(())
    }

    async fn get(
        &self,
        _namespace: &str,
        api_version: &str,
        kind: &str,
        name: &str,
    ) -> Result<Value> {
        let key = format!("{api_version}/{kind}/{name}");

        if let Some((ready_at, value)) = self
            .delayed_resources
            .lock()
            .expect("lock poisoned")
            .get(&key)
        {
            return if Instant::now() >= *ready_at {
                Ok(value.clone())
            } else {
                Err(anyhow::anyhow!("resource not ready yet: {key}"))
            };
        }

        self.resources
            .lock()
            .expect("lock poisoned")
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("resource not found: {key}"))
    }

    async fn create_namespace(&self, name: &str) -> Result<()> {
        self.namespaces_created
            .lock()
            .expect("lock poisoned")
            .push(name.to_string());
        Ok(())
    }

    async fn delete_namespace(&self, name: &str) -> Result<()> {
        if let Some(error) = self
            .namespace_deletion_error
            .lock()
            .expect("lock poisoned")
            .clone()
        {
            return Err(anyhow::anyhow!(error));
        }
        self.namespaces_deleted
            .lock()
            .expect("lock poisoned")
            .push(name.to_string());
        Ok(())
    }

    async fn run_command(&self, command: &str) -> Result<CommandOutput> {
        *self
            .command_attempts
            .lock()
            .expect("lock poisoned")
            .entry(command.to_string())
            .or_insert(0) += 1;

        if self
            .hanging_commands
            .lock()
            .expect("lock poisoned")
            .contains(command)
        {
            std::future::pending::<()>().await;
        }

        let remaining_failures = {
            let mut failures = self.command_failures.lock().expect("lock poisoned");
            match failures.get_mut(command) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    true
                }
                _ => false,
            }
        };

        if remaining_failures {
            return Ok(CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("mock: {command} not ready yet"),
            });
        }

        self.command_results
            .lock()
            .expect("lock poisoned")
            .get(command)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no mock result for command: {command}"))
    }
}
