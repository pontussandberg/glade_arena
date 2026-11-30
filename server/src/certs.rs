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
            wait_for_pem(&cert, &key);
            // Noted before loading: a certificate swapped in meanwhile then reads as a renewal,
            // rather than passing for the one the server runs on.
            let contents = read_pem(&cert, &key);
            let identity = load_pem(&cert, &key);
            app.insert_resource(CertificateFile { cert, key, contents });
            app.add_systems(Update, restart_on_renewal);
            identity
        }
    }
}

/// How often to check whether the certificate was renewed.
const CERT_CHECK_EVERY: Duration = Duration::from_secs(600);
/// With a renewed certificate waiting: how often to look whether everyone has gone, and how long
/// to wait for that at most.
const EMPTY_CHECK_EVERY: Duration = Duration::from_secs(10);
const RESTART_WITHIN: Duration = Duration::from_secs(7 * 24 * 3600);

/// The certificate the server runs on: its file and its key's, and what they held as loaded.
#[derive(Resource)]
struct CertificateFile {
    cert: PathBuf,
    key: PathBuf,
    contents: Option<(Vec<u8>, Vec<u8>)>,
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

/// Blocks until the certificate and its key are both there.
fn wait_for_pem(cert: &std::path::Path, key: &std::path::Path) {
    if !(cert.exists() && key.exists()) {
        info!(target: "arena_server", cert = %cert.display(), "waiting for the TLS certificate");
        while !(cert.exists() && key.exists()) {
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

/// What the certificate and key files hold, if both can be read.
fn read_pem(cert: &std::path::Path, key: &std::path::Path) -> Option<(Vec<u8>, Vec<u8>)> {
    Some((std::fs::read(cert).ok()?, std::fs::read(key).ok()?))
}

fn load_pem(cert: &std::path::Path, key: &std::path::Path) -> Identity {
    // wtransport reads the files with tokio, which needs its runtime around.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("failed to start tokio");
    let identity = runtime
        .block_on(Identity::load_pemfiles(cert, key))
        .unwrap_or_else(|e| panic!("failed to load the TLS certificate {}: {e}", cert.display()));
    info!(target: "arena_server", cert = %cert.display(), "loaded the TLS certificate");
    identity
}

/// Once the certificate file holds a new certificate (or its key file a new key), exits to be
/// restarted with it (see `Certificate::Pem`): when no one is connected, so no game is cut off,
/// or after `RESTART_WITHIN` at the latest (a renewal comes weeks before the old one runs out,
/// so there's that long to wait for a quiet moment). By what the files hold, not when they were
/// written: the same ones copied over again are no renewal. Neither is a file that can't be read
/// just now.
fn restart_on_renewal(
    time: Res<Time<Real>>,
    mut next: Local<Duration>,
    mut renewed: Local<Option<Duration>>,
    file: Res<CertificateFile>,
    lobby: Option<Res<crate::rooms::Lobby>>,
    mut exit: MessageWriter<AppExit>,
) {
    let now = time.elapsed();
    if now < *next {
        return;
    }
    let Some(since) = *renewed else {
        *next = now + CERT_CHECK_EVERY;
        let Some(contents) = read_pem(&file.cert, &file.key) else { return };
        if file.contents.as_ref() != Some(&contents) {
            info!(target: "arena_server", cert = %file.cert.display(), "the TLS certificate was renewed; restarting with it once no one is connected");
            *renewed = Some(now);
            *next = now;
        }
        return;
    };
    *next = now + EMPTY_CHECK_EVERY;
    let empty = lobby.is_none_or(|lobby| lobby.no_one_here());
    if empty || now.saturating_sub(since) > RESTART_WITHIN {
        info!(target: "arena_server", empty, "exiting to restart with the renewed TLS certificate");
        exit.write(AppExit::Success);
    }
}
