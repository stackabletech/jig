//! A Kubernetes integration test runner: a DAG of tasks, assertions written beside the manifests
//! they describe, and a dimension matrix expanded at run time.
//!
//! The split that matters is [`reactor::Reactor`]. Every Kubernetes call goes through it, so
//! [`executor`] — the part with the interesting logic — is testable against
//! [`reactor::MockReactor`] without a cluster, which is why most of this crate's tests need none.
pub mod assertion;
pub mod config;
pub mod dag;
pub mod embedded;
pub mod eventlog;
pub mod events;
pub mod executor;
pub mod facts;
pub mod interrupt;
pub mod kube_reactor;
pub mod lint;
pub mod live;
pub mod manifest;
pub mod matrix_runner;
pub mod output;
pub mod plan;
pub mod poll;
pub mod reactor;
pub mod report;
pub mod stamp;
pub mod style;
pub mod teardown;
pub mod telemetry;
pub mod template;
