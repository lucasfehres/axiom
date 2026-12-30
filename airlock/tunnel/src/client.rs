use crate::certificate::{Grant, Invalid};
use http::{HeaderValue, Method, Request, Response, StatusCode, Version, header};
use http_body::Body;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{
    body::{Bytes, Incoming},
    ext::Protocol,
    service::service_fn,
    upgrade::Upgraded,
};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use std::{
    path::Path,
    pin::pin,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::{net::TcpStream, sync::oneshot, task::JoinSet, time};
use tokio_rustls::TlsConnector;
use tower::{Service, ServiceExt};
use tracing::{info, warn};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const ADDRESS: &str = "tunnel.internal.axiom.lucasfehres.nl:443";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Airlock ends every connection after an hour, so that a revoked certificate stops working. Replacing the tunnel
/// before that gives running requests time to finish.
const REPLACE_AFTER: Duration = Duration::from_secs(45 * 60);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A tunnel that ends sooner counts as a failure, so that we don't reconnect in a tight loop
const STABLE_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("can't read the certificate: {0}")]
    Read(#[source] BoxError),
    #[error("can't use the certificate: {0}")]
    Certificate(#[from] Invalid),
    #[error("the certificate has expired")]
    Expired,
    #[error("Airlock refused the tunnel: {0}")]
    Refused(String),
    /// Only a wrong address gives this. Connection problems are retried.
    #[error("invalid Airlock address: {0}")]
    Address(String),
}

/// The certificate and private key that `airlock provision` made
pub struct Identity {
    certificates: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    grant: Grant,
    expires: SystemTime,
}

impl Identity {
    pub fn from_pem_file(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::from_pem(std::fs::read(path).map_err(|e| Error::Read(e.into()))?)
    }

    /// For a certificate and key that come from somewhere else than a file, such as a secret store
    pub fn from_pem(pem: impl AsRef<[u8]>) -> Result<Self, Error> {
        let certificates = CertificateDer::pem_slice_iter(pem.as_ref())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| Error::Read(e.into()))?;
        let key = PrivateKeyDer::from_pem_slice(pem.as_ref()).map_err(|e| Error::Read(e.into()))?;
        let first = certificates
            .first()
            .ok_or_else(|| Error::Read("there is no certificate in it".into()))?;
        let (_, parsed) = x509_parser::parse_x509_certificate(first).map_err(|e| Error::Read(e.into()))?;
        let expires = parsed.validity().not_after.timestamp().try_into().unwrap_or(0);
        Ok(Self {
            grant: Grant::from_certificate(&parsed)?,
            expires: SystemTime::UNIX_EPOCH + Duration::from_secs(expires),
            certificates,
            key,
        })
    }

    /// The hostname that the app gets
    pub fn host(&self) -> String {
        self.grant.host()
    }
}

/// Serves the app through Airlock at the hostname in the certificate. Reconnects when the connection is lost, and only
/// returns when that is no use, such as with an expired certificate. Drop the future to stop.
pub async fn serve<S, B>(identity: Identity, app: S) -> Result<(), Error>
where
    S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: Into<BoxError>,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    Tunnel::new(identity).serve(app).await
}

/// Like [`serve`], for another Airlock than the one on Axiom
pub struct Tunnel {
    identity: Identity,
    address: String,
    roots: RootCertStore,
}

impl Tunnel {
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            address: ADDRESS.into(),
            roots: webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect(),
        }
    }

    /// `host:port`. The host has to be in Airlock's server certificate.
    pub fn address(mut self, address: impl Into<String>) -> Self {
        self.address = address.into();
        self
    }

    /// Trust only this CA for Airlock's server certificate, instead of the public ones
    pub fn root_certificate(mut self, pem: impl AsRef<[u8]>) -> Result<Self, Error> {
        self.roots = RootCertStore::empty();
        for certificate in CertificateDer::pem_slice_iter(pem.as_ref()) {
            let certificate = certificate.map_err(|e| Error::Read(e.into()))?;
            self.roots.add(certificate).map_err(|e| Error::Read(e.into()))?;
        }
        Ok(self)
    }

    /// See [`serve`]
    pub async fn serve<S, B>(self, app: S) -> Result<(), Error>
    where
        S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
        S::Future: Send,
        S::Error: Into<BoxError>,
        B: Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<BoxError>,
    {
        let (host, expires) = (self.identity.host(), self.identity.expires);
        let connector = self.connector()?;
        // dropping this ends every tunnel
        let mut tunnels = JoinSet::new();
        let mut replaced: Option<oneshot::Sender<()>> = None;
        let mut backoff = Duration::from_secs(1);

        loop {
            if SystemTime::now() >= expires {
                return Err(Error::Expired);
            }
            let connecting = time::timeout(CONNECT_TIMEOUT, connector.connect());
            let started = Instant::now();
            match connecting
                .await
                .unwrap_or_else(|_| Err(Failure::Retry("timed out".into())))
            {
                Ok(connection) => {
                    if let Some(old) = replaced.take() {
                        let _ = old.send(());
                    } else {
                        info!("serving https://{host} through Airlock");
                    }
                    let (retire, retired) = oneshot::channel();
                    let (ended, mut end) = oneshot::channel::<()>();
                    let app = app.clone();
                    tunnels.spawn(async move {
                        run(connection, app, retired).await;
                        drop(ended);
                    });
                    if time::timeout(REPLACE_AFTER, &mut end).await.is_err() {
                        replaced = Some(retire);
                        continue;
                    }
                    warn!("lost the connection to Airlock, reconnecting");
                }
                Err(Failure::Refused(reason)) => return Err(Error::Refused(reason)),
                Err(Failure::Retry(error)) => warn!("can't connect to Airlock, retrying: {error}"),
            }
            if started.elapsed() >= STABLE_AFTER + CONNECT_TIMEOUT {
                backoff = Duration::from_secs(1);
            }
            time::sleep(jitter(backoff)).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
            while tunnels.try_join_next().is_some() {}
        }
    }

    fn connector(self) -> Result<Connector, Error> {
        let host = self
            .address
            .rsplit_once(':')
            .map(|(host, _)| host.to_owned())
            .ok_or_else(|| Error::Address(self.address.clone()))?;
        // the same as Envoy's settings, see docs/crypto.yaml
        let mut tls = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("the provider supports TLS 1.3")
            .with_root_certificates(self.roots)
            .with_client_auth_cert(self.identity.certificates, self.identity.key)
            .map_err(|e| Error::Read(e.into()))?;
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Connector {
            tls: TlsConnector::from(Arc::new(tls)),
            server: ServerName::try_from(host.clone()).map_err(|_| Error::Address(self.address.clone()))?,
            host,
            address: self.address,
        })
    }
}

enum Failure {
    Refused(String),
    Retry(BoxError),
}

impl<E: Into<BoxError>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self::Retry(error.into())
    }
}

struct Connector {
    tls: TlsConnector,
    server: ServerName<'static>,
    host: String,
    address: String,
}

impl Connector {
    /// Asks Airlock to turn an HTTP/1.1 connection into a tunnel. From then on, Airlock is the client.
    async fn connect(&self) -> Result<Upgraded, Failure> {
        let tcp = TcpStream::connect(&self.address).await?;
        tcp.set_nodelay(true)?;
        let tls = self.tls.connect(self.server.clone(), tcp).await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
        let mut connecting = JoinSet::new();
        connecting.spawn(connection.with_upgrades());

        let request = Request::get("/tunnel")
            .header(header::HOST, &self.host)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, "airlock-tunnel")
            .body(Empty::<Bytes>::new())
            .expect("the address is a valid hostname");
        let response = sender.send_request(request).await?;
        match response.status() {
            StatusCode::SWITCHING_PROTOCOLS => Ok(hyper::upgrade::on(response).await?),
            StatusCode::FORBIDDEN => {
                let reason = Limited::new(response, 1024).collect().await?.to_bytes();
                Err(Failure::Refused(String::from_utf8_lossy(&reason).into_owned()))
            }
            status => Err(format!("got HTTP {status}").into()),
        }
    }
}

/// Answers requests on a connection that is a tunnel already, for the relay's tests
#[doc(hidden)]
pub async fn serve_connection<S, B>(connection: Upgraded, app: S)
where
    S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: Into<BoxError>,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    let (_keep, retired) = oneshot::channel();
    run(connection, app, retired).await;
}

/// Answers requests until the tunnel ends. When it is `retired`, only finishes those that are running.
async fn run<S, B>(connection: Upgraded, app: S, retired: oneshot::Receiver<()>)
where
    S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
    S::Future: Send,
    S::Error: Into<BoxError>,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<BoxError>,
{
    let service = service_fn(move |request| answer(app.clone(), request));
    let connection = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
        .timer(TokioTimer::new())
        .enable_connect_protocol()
        .adaptive_window(true)
        .max_concurrent_streams(1024)
        // also keeps the connection open in the NAT that the app may be behind
        .keep_alive_interval(Duration::from_secs(20))
        .keep_alive_timeout(Duration::from_secs(20))
        .serve_connection(connection, service);
    let mut connection = pin!(connection);
    let ended = tokio::select! {
        ended = &mut connection => ended,
        Ok(()) = retired => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = ended {
        tracing::debug!("tunnel ended: {error}");
    }
}

async fn answer<S, B>(app: S, mut request: Request<Incoming>) -> Result<Response<B>, BoxError>
where
    S: Service<Request<Incoming>, Response = Response<B>>,
    S::Error: Into<BoxError>,
{
    // HTTP/2 has no Host header, but apps look for it
    if let Some(host) = request.uri().authority().map(|a| HeaderValue::from_str(a.as_str())) {
        request.headers_mut().insert(header::HOST, host?);
    }
    let websocket = request.method() == Method::CONNECT
        && request
            .extensions()
            .get::<Protocol>()
            .is_some_and(|p| p.as_str() == "websocket");
    if !websocket {
        return app.oneshot(request).await.map_err(Into::into);
    }

    // HTTP/2 opens WebSockets with CONNECT. Apps with a route for GET wouldn't get those, so show them HTTP/1.1.
    *request.method_mut() = Method::GET;
    *request.version_mut() = Version::HTTP_11;
    request.extensions_mut().remove::<Protocol>();
    let headers = request.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    let mut response = app.oneshot(request).await.map_err(Into::into)?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        *response.status_mut() = StatusCode::OK;
        *response.version_mut() = Version::HTTP_2;
        response.headers_mut().remove(header::CONNECTION);
        response.headers_mut().remove(header::UPGRADE);
    } else if response.status().is_success() {
        // would look like an accepted WebSocket
        *response.status_mut() = StatusCode::BAD_REQUEST;
    }
    Ok(response)
}

/// Between half of the time and all of it, so that apps don't all come back at once when Airlock restarts
fn jitter(time: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |t| t.subsec_nanos());
    time / 2 + (time / 2).mul_f64(f64::from(nanos % 1_000_000) / 1e6)
}
