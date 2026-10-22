//! Which kind of failure the `/version` probe reports, which decides whether a run that cannot use
//! the cluster at startup exits 3 or 2.

use std::io;

use jig_core::{kube_reactor::probe_failure_kind, reactor::ProbeFailureKind};
use kube::core::Status;
use rstest::rstest;

fn answered(code: u16) -> kube::Error {
    kube::Error::Api(Box::new(Status {
        code,
        ..Status::default()
    }))
}

/// rustls's error the way kube reports it on k3d: an `io::Error` inside an `io::Error`, behind the
/// client's service error.
fn handshake_failed(error: rustls::Error) -> kube::Error {
    kube::Error::Service(Box::new(io::Error::other(io::Error::new(
        io::ErrorKind::InvalidData,
        error,
    ))))
}

#[rstest]
#[case::unauthorized(answered(401), ProbeFailureKind::CredentialRejected)]
#[case::forbidden(answered(403), ProbeFailureKind::CredentialRejected)]
#[case::server_error(answered(500), ProbeFailureKind::NoAnswer)]
#[case::unavailable(answered(503), ProbeFailureKind::NoAnswer)]
#[case::untrusted_certificate(
    handshake_failed(rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)),
    ProbeFailureKind::CertificateNotTrusted
)]
#[case::other_handshake_failure(
    handshake_failed(rustls::Error::HandshakeNotComplete),
    ProbeFailureKind::NoAnswer
)]
#[case::exec_plugin_failed(
    kube::Error::Auth(kube::client::AuthError::AuthExec("token expired".to_string())),
    ProbeFailureKind::CredentialUnavailable
)]
#[case::exec_plugin_failed_behind_the_service(
    kube::Error::Service(Box::new(kube::client::AuthError::AuthExec("token expired".to_string()))),
    ProbeFailureKind::CredentialUnavailable
)]
#[case::expired_certificate(
    handshake_failed(rustls::Error::InvalidCertificate(rustls::CertificateError::Expired)),
    ProbeFailureKind::CertificateNotTrusted
)]
#[case::connection_refused(
    kube::Error::Service(Box::new(io::Error::from(io::ErrorKind::ConnectionRefused))),
    ProbeFailureKind::NoAnswer
)]
fn a_failed_probe_is_classified_by_its_cause(
    #[case] error: kube::Error,
    #[case] expected: ProbeFailureKind,
) {
    assert_eq!(probe_failure_kind(&error), expected, "{error:?}");
}
