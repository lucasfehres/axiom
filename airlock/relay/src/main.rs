//! Passes requests from Airlock's Envoy to apps that dialled in with airlock-tunnel, see docs/Airlock.md.
//!
//! Envoy does TLS, checks the apps' certificates and logs people in. Both ports are on loopback, where only Envoy can
//! reach them, so the headers that it sets can be trusted. What is left for the relay is to read from the certificate
//! which hostname an app has and who may open it.

mod people;
mod tunnels;

use anyhow::{Context, Result};
use hyper::{Request, Response, body::Incoming, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{convert::Infallible, env, path::PathBuf, sync::Arc};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};
use tunnels::Tunnels;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Body = http_body_util::combinators::BoxBody<bytes::Bytes, BoxError>;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().json().flatten_event(true).init();
    let revoked = env::var_os("AIRLOCK_REVOKED").context("AIRLOCK_REVOKED isn't set")?;
    let tunnels = Arc::new(Tunnels::new(PathBuf::from(revoked)));
    let mut stop = signal(SignalKind::terminate())?;

    let people = TcpListener::bind("127.0.0.1:8080").await?;
    let apps = TcpListener::bind("127.0.0.1:8081").await?;
    tokio::select! {
        result = listen(people, tunnels.clone(), people::handle) => result,
        result = listen(apps, tunnels, tunnels::handle) => result,
        // apps connect again by themselves
        _ = stop.recv() => Ok(()),
    }
}

async fn listen<F, R>(listener: TcpListener, tunnels: Arc<Tunnels>, handle: F) -> Result<()>
where
    F: Fn(Arc<Tunnels>, Request<Incoming>) -> R + Copy + Send + 'static,
    R: Future<Output = Response<Body>> + Send + 'static,
{
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // such as too many open files, which passes
                tracing::error!(%error, "can't accept a connection");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let tunnels = tunnels.clone();
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let response = handle(tunnels.clone(), request);
                async move { Ok::<_, Infallible>(response.await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

fn text(status: hyper::StatusCode, message: impl Into<String>) -> Response<Body> {
    use http_body_util::{BodyExt, Full};
    let body = Full::new(bytes::Bytes::from(message.into()));
    let mut response = Response::new(body.map_err(|never| match never {}).boxed());
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

#[cfg(test)]
mod tests;
