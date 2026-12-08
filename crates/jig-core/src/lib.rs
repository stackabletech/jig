//! A Kubernetes integration test runner: a DAG of tasks, assertions written beside the manifests
//! they describe, and a dimension matrix expanded at run time.
//!
//! Every Kubernetes call goes through [`reactor::Reactor`], so [`executor`] is testable against
//! [`reactor::MockReactor`] without a cluster.
pub mod assertion;
pub mod cleanup;
pub mod cluster_status;
pub mod config;
pub mod dag;
pub mod describe;
pub mod docs;
pub mod dump;
pub mod embedded;
pub mod environment;
pub mod events;
pub mod exclusive;
pub mod executor;
pub mod facts;
pub mod http;
pub mod interrupt;
pub mod junit;
pub mod kube_reactor;
pub mod kubeconfig;
pub mod lint;
pub mod live;
pub mod log;
pub mod manifest;
pub mod markdown;
pub mod matrix_runner;
pub mod operator_stop;
pub mod operators;
pub mod output;
pub mod pause;
pub mod plan;
pub mod poll;
pub mod preflight;
pub mod process;
pub mod prometheus;
pub mod reactor;
pub mod release;
pub mod render;
pub mod report;
pub mod schema_keys;
pub mod shard;
pub mod stamp;
pub mod style;
pub mod suite_operators;
pub mod teardown;
pub mod telemetry;
pub mod template;
