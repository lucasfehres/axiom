//! The apps' side: accepts tunnels, and keeps track of which hostname is reachable through which

use crate::{Body, text};
use airlock_tunnel::certificate::Grant;
use base64::{Engine, prelude::BASE64_STANDARD};
use http_body_util::{BodyExt, Empty};
use hyper::{
    Request, Response, StatusCode,
    body::Incoming,
    client::conn::http2::{self, SendRequest},
    header::{CONNECTION, HeaderMap, HeaderValue, UPGRADE},
};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use percent_encoding::percent_decode_str;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tracing::{info, warn};

pub struct Tunnel {
    pub grant: Grant,
    pub sender: SendRequest<Body>,
}

pub struct Tunnels {
    revoked: PathBuf,
    by_host: Mutex<HashMap<String, Vec<Arc<Tunnel>>>>,
    turn: AtomicUsize,
}

impl Tunnels {
    pub fn new(revoked: PathBuf) -> Self {
        Self {
            revoked,
            by_host: Mutex::default(),
            turn: AtomicUsize::new(0),
        }
    }

    /// Every tunnel for the hostname, starting with another one each time to spread the load
    pub fn get(&self, host: &str) -> Vec<Arc<Tunnel>> {
        let by_host = self.by_host.lock().expect("nothing panics while it has the lock");
        let mut tunnels = by_host.get(host).cloned().unwrap_or_default();
        drop(by_host);
        // an app that is replacing its tunnel no longer accepts requests on the old one
        tunnels.retain(|t| !t.sender.is_closed());
        if !tunnels.is_empty() {
            let turn = self.turn.fetch_add(1, Ordering::Relaxed) % tunnels.len();
            tunnels.rotate_left(turn);
        }
        tunnels
    }

    fn add(&self, tunnel: &Arc<Tunnel>) {
        let mut by_host = self.by_host.lock().expect("nothing panics while it has the lock");
        by_host.entry(tunnel.grant.host()).or_default().push(tunnel.clone());
    }

    fn remove(&self, tunnel: &Arc<Tunnel>) {
        let mut by_host = self.by_host.lock().expect("nothing panics while it has the lock");
        let host = tunnel.grant.host();
        if let Some(tunnels) = by_host.get_mut(&host) {
            tunnels.retain(|t| !Arc::ptr_eq(t, tunnel));
            if tunnels.is_empty() {
                by_host.remove(&host);
            }
        }
    }

    /// Reads the certificate that Envoy has checked
    fn authorize(&self, headers: &HeaderMap) -> Result<Grant, String> {
        let pem = client_certificate(headers).ok_or("there is no client certificate")?;
        let (_, pem) = x509_parser::pem::parse_x509_pem(&pem).map_err(|_| "can't read the client certificate")?;
        let certificate = pem.parse_x509().map_err(|_| "can't read the client certificate")?;
        // read every time, as Kubernetes updates the file. If that fails, we can't tell who is still welcome.
        let revoked = fs::read_to_string(&self.revoked).map_err(|error| {
            tracing::error!(%error, "can't read the list of revoked certificates");
            "Airlock can't check whether the certificate is revoked"
        })?;
        let pin = BASE64_STANDARD.encode(Sha256::digest(certificate.public_key().raw));
        if revoked.lines().any(|l| l.split_whitespace().next() == Some(&pin)) {
            return Err("the certificate is revoked".into());
        }
        Grant::from_certificate(&certificate).map_err(|e| e.to_string())
    }
}

/// Envoy replaces this header, and is configured to only put in the certificate and hashes. Nothing in it is text that
/// an app chose.
fn client_certificate(headers: &HeaderMap) -> Option<Vec<u8>> {
    let mut values = headers.get_all("x-forwarded-client-cert").iter();
    let (value, None) = (values.next()?.to_str().ok()?, values.next()) else {
        return None;
    };
    let (_, rest) = value.split_once("Cert=\"")?;
    let (encoded, _) = rest.split_once('"')?;
    Some(percent_decode_str(encoded).collect())
}

pub async fn handle(tunnels: Arc<Tunnels>, request: Request<Incoming>) -> Response<Body> {
    if request.headers().get(UPGRADE).is_none_or(|u| u != "airlock-tunnel") {
        return text(StatusCode::UPGRADE_REQUIRED, "this port is for airlock-tunnel");
    }
    let grant = match tunnels.authorize(request.headers()) {
        Ok(grant) => grant,
        Err(reason) => {
            warn!(reason, "refused a tunnel");
            return text(StatusCode::FORBIDDEN, reason);
        }
    };
    tokio::spawn(async move {
        let host = grant.host();
        if let Err(error) = run(tunnels, grant, request).await {
            info!(host, %error, "tunnel failed");
        }
    });

    let mut response = Response::new(Empty::new().map_err(|never| match never {}).boxed());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("airlock-tunnel"));
    response
}

/// From here on, the roles are reversed: the app is an HTTP/2 server, on the connection that it opened
async fn run(tunnels: Arc<Tunnels>, grant: Grant, request: Request<Incoming>) -> Result<(), crate::BoxError> {
    let connection = hyper::upgrade::on(request).await?;
    let (sender, connection) = http2::Builder::new(TokioExecutor::new())
        .timer(TokioTimer::new())
        .adaptive_window(true)
        .keep_alive_interval(Duration::from_secs(20))
        .keep_alive_timeout(Duration::from_secs(20))
        .keep_alive_while_idle(true)
        .handshake(connection)
        .await?;
    let host = grant.host();
    let tunnel = Arc::new(Tunnel { grant, sender });
    tunnels.add(&tunnel);
    info!(host, "tunnel opened");
    let result = connection.await;
    tunnels.remove(&tunnel);
    info!(host, "tunnel closed");
    Ok(result?)
}
