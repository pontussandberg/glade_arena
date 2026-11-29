//! The TLS certificate WebTransport runs on: made up for local dev, or a real one loaded from
//! PEM files and picked up again when it's renewed.

use super::*;

use std::path::PathBuf;
use std::time::Duration;

/// The identity WebTransport runs on, as `certificate` says; a loaded one is watched for
/// renewal.
pub(super) fn identity(app: &mut App, certificate: Certificate) -> Identity {
    match certificate {
        Certificate::SelfSigned { digest_out } => self_signed(digest_out),
        Certificate::Pem { cert, key } => {
            let identity = load_pem(&cert, &key);
            app.insert_resource(CertificateFile { loaded: modified(&cert), contents: std::fs::read(&cert).ok(), path: cert });
            app.add_systems(Update, restart_on_renewal);
            identity
        }
    }
}

/// How often to check whether the certificate was renewed.
const CERT_CHECK_EVERY: Duration = Duration::from_secs(600);

/// The certificate file the server runs on: when it was last modified, and what it held, as loaded.
#[derive(Resource)]
struct CertificateFile {
    path: PathBuf,
    loaded: Option<std::time::SystemTime>,
    contents: Option<Vec<u8>>,
}

fn self_signed(digest_out: Option<PathBuf>) -> Identity {
    let identity = Identity::self_signed(["localhost", "127.0.0.1", "::1"])
        .expect("failed to generate self-signed certificate");
    let digest: String = identity.certificate_chain().as_slice()[0]
        .hash()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    info!(target: "arena_server", "WebTransport certificate digest: {digest}");
    if let Some(path) = &digest_out {
        std::fs::write(path, &digest).expect("failed to write certificate digest");
        info!(target: "arena_server", "Wrote certificate digest to {}", path.display());
    }
    identity
}

fn load_pem(cert: &std::path::Path, key: &std::path::Path) -> Identity {
    if !(cert.exists() && key.exists()) {
        info!(target: "arena_server", cert = %cert.display(), "waiting for the TLS certificate");
        while !(cert.exists() && key.exists()) {
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    // wtransport reads the files with tokio, which needs its runtime around.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("failed to start tokio");
    let identity = runtime
        .block_on(Identity::load_pemfiles(cert, key))
        .unwrap_or_else(|e| panic!("failed to load the TLS certificate {}: {e}", cert.display()));
    info!(target: "arena_server", cert = %cert.display(), "loaded the TLS certificate");
    identity
}

fn modified(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Exits when the certificate file holds a new certificate, to be restarted with it (see
/// `Certificate::Pem`). The same one written again (a copy made on a timer gives the file a new
/// time each run) is no renewal, and neither is a file that can't be read just now.
fn restart_on_renewal(
    time: Res<Time<Real>>,
    mut next: Local<Duration>,
    mut file: ResMut<CertificateFile>,
    mut exit: MessageWriter<AppExit>,
) {
    if time.elapsed() < *next {
        return;
    }
    *next = time.elapsed() + CERT_CHECK_EVERY;
    let now = modified(&file.path);
    if now == file.loaded {
        return;
    }
    let Ok(contents) = std::fs::read(&file.path) else { return };
    file.loaded = now;
    if file.contents.as_ref() != Some(&contents) {
        info!(target: "arena_server", cert = %file.path.display(), "the TLS certificate was renewed; exiting to restart with it");
        exit.write(AppExit::Success);
    }
}
