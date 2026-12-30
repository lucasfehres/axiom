//! The relay with a real airlock-tunnel app, but without Envoy: `envoy` sets the headers that Envoy would.

use crate::{Tunnels, listen, people, tunnels};
use airlock_tunnel::certificate::Grant;
use axum::{
    Router,
    extract::ws::{WebSocket, WebSocketUpgrade},
    http::HeaderMap,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::{Request, StatusCode, body::Bytes, header::HeaderValue};
use hyper_util::rt::{TokioExecutor, TokioIo};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rcgen::{CertificateParams, KeyPair, PublicKeyData, SanType};
use std::{fs, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{net::TcpListener, net::TcpStream};

struct Relay {
    people: SocketAddr,
    tunnels: SocketAddr,
    revoked: PathBuf,
}

async fn relay(test: &str) -> Relay {
    let revoked = std::env::temp_dir().join(format!("airlock-relay-{}-{test}", std::process::id()));
    fs::write(&revoked, "").unwrap();
    let tunnels = Arc::new(Tunnels::new(revoked.clone()));
    let [people, apps] = [
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    ];
    let relay = Relay {
        people: people.local_addr().unwrap(),
        tunnels: apps.local_addr().unwrap(),
        revoked,
    };
    tokio::spawn(listen(people, tunnels.clone(), people::handle));
    tokio::spawn(listen(apps, tunnels, tunnels::handle));
    relay
}

/// The header that Envoy makes from an app's certificate, and the certificate's pin
fn certificate(name: &str, groups: &[&str]) -> (String, String) {
    let grant = Grant::new(name, groups.iter().map(|g| g.to_string()).collect(), vec![]).unwrap();
    let mut params = CertificateParams::default();
    params.subject_alt_names = vec![SanType::DnsName(grant.host().try_into().unwrap())];
    for uri in grant.uris() {
        params.subject_alt_names.push(SanType::URI(uri.try_into().unwrap()));
    }
    let key = KeyPair::generate().unwrap();
    let pem = params.self_signed(&key).unwrap().pem();
    let header = format!("Hash=0;Cert=\"{}\"", utf8_percent_encode(&pem, NON_ALPHANUMERIC));
    use base64::Engine;
    use sha2::Digest;
    let pin = base64::prelude::BASE64_STANDARD.encode(sha2::Sha256::digest(key.subject_public_key_info()));
    (header, pin)
}

/// What airlock-tunnel does after TLS. Its own code for that needs Envoy, so ci/chainsaw/airlock-tunnels tests it.
async fn dial(relay: &Relay, certificate: &str, app: Router) -> StatusCode {
    let stream = TcpStream::connect(relay.tunnels).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection.with_upgrades());
    let request = Request::get("/tunnel")
        .header("connection", "upgrade")
        .header("upgrade", "airlock-tunnel")
        .header("x-forwarded-client-cert", certificate)
        .body(Full::<Bytes>::default())
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    let status = response.status();
    if status == StatusCode::SWITCHING_PROTOCOLS {
        let upgraded = hyper::upgrade::on(response).await.unwrap();
        tokio::spawn(airlock_tunnel::serve_connection(upgraded, app));
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    status
}

/// A request as Envoy sends it, for someone in the group `family`
async fn envoy(
    relay: &Relay,
    host: &str,
    request: hyper::http::request::Builder,
    body: &str,
) -> (StatusCode, HeaderMap, String) {
    let stream = TcpStream::connect(relay.people).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection);
    let request = request
        .header("host", host)
        .header("x-airlock-user", "lucasf")
        .header("x-airlock-groups", r#"["family"]"#)
        .body(Full::new(Bytes::from(body.to_owned())))
        .unwrap();
    let (parts, body) = sender.send_request(request).await.unwrap().into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    (parts.status, parts.headers, String::from_utf8_lossy(&body).into_owned())
}

const HOST: &str = "hello.apps.internal.axiom.lucasfehres.nl";

fn app() -> Router {
    Router::new()
        .route(
            "/",
            get(|headers: HeaderMap| async move {
                let get = |name| {
                    headers
                        .get(name)
                        .and_then(|v: &HeaderValue| v.to_str().ok())
                        .unwrap_or("-")
                        .to_owned()
                };
                format!("{} {} {}", get("host"), get("x-airlock-user"), get("x-airlock-groups"))
            }),
        )
        .route("/echo", post(|body: String| async { body }))
        .route(
            "/cookies",
            get(|| async {
                axum::response::AppendHeaders([
                    ("set-cookie", "theme=dark"),
                    ("set-cookie", "__Secure-airlock-token=x"),
                    ("set-cookie", " __secure-AIRLOCK-hmac=x"),
                    ("set-cookie", "=__Secure-airlock-token=x"),
                    ("set-cookie", "lang=nl"),
                ])
            }),
        )
        .route("/ws", get(|ws: WebSocketUpgrade| async { ws.on_upgrade(echo) }))
}

async fn echo(mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        let _ = socket.send(message).await;
    }
}

#[tokio::test]
async fn passes_requests_to_the_app() {
    let relay = relay("requests").await;
    assert_eq!(dial(&relay, &certificate("hello", &["family"]).0, app()).await, 101);

    let (status, _, body) = envoy(&relay, HOST, Request::get("/"), "").await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, format!("{HOST} lucasf -").as_str())
    );
    let large = "x".repeat(1_500_000);
    let (status, _, body) = envoy(&relay, HOST, Request::post("/echo"), &large).await;
    assert!(status == 200 && body == large);
    assert_eq!(envoy(&relay, HOST, Request::get("/missing"), "").await.0, 404);
}

#[tokio::test]
async fn refuses_people_that_the_certificate_does_not_let_in() {
    let relay = relay("people").await;
    assert_eq!(envoy(&relay, HOST, Request::get("/"), "").await.0, 503);
    dial(&relay, &certificate("hello", &["admin"]).0, app()).await;
    assert_eq!(envoy(&relay, HOST, Request::get("/"), "").await.0, 403);
    assert_eq!(
        envoy(
            &relay,
            "other.apps.internal.axiom.lucasfehres.nl",
            Request::get("/"),
            ""
        )
        .await
        .0,
        503
    );
}

#[tokio::test]
async fn refuses_revoked_certificates() {
    let relay = relay("revoked").await;
    let (header, pin) = certificate("hello", &["family"]);
    fs::write(&relay.revoked, format!("# lost laptop\n{pin} hello\n")).unwrap();
    assert_eq!(dial(&relay, &header, app()).await, 403);
    assert_eq!(dial(&relay, &certificate("hello", &["family"]).0, app()).await, 101);
    fs::remove_file(&relay.revoked).unwrap();
    assert_eq!(dial(&relay, &certificate("hello", &["family"]).0, app()).await, 403);
    assert_eq!(dial(&relay, "Hash=0", app()).await, 403);
}

#[tokio::test]
async fn an_app_cannot_replace_login_cookies() {
    let relay = relay("cookies").await;
    dial(&relay, &certificate("hello", &["family"]).0, app()).await;
    let (_, headers, _) = envoy(&relay, HOST, Request::get("/cookies"), "").await;
    let cookies: Vec<_> = headers.get_all("set-cookie").iter().collect();
    assert_eq!(cookies, ["theme=dark", "lang=nl"]);
}

#[tokio::test]
async fn websockets_work_with_a_get_route() {
    let relay = relay("websockets").await;
    dial(&relay, &certificate("hello", &["family"]).0, app()).await;
    let stream = TcpStream::connect(relay.people).await.unwrap();
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://{HOST}/ws").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("x-airlock-user", "lucasf".parse().unwrap());
    request
        .headers_mut()
        .insert("x-airlock-groups", r#"["family"]"#.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::client_async(request, stream).await.unwrap();
    socket.send("hello".into()).await.unwrap();
    assert_eq!(socket.next().await.unwrap().unwrap(), "hello".into());
}

#[tokio::test]
async fn uses_another_tunnel_when_one_ends() {
    let relay = relay("failover").await;
    let certificate = certificate("hello", &["family"]).0;
    // this one ends at once
    let stream = TcpStream::connect(relay.tunnels).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection.with_upgrades());
    let request = Request::get("/tunnel")
        .header("connection", "upgrade")
        .header("upgrade", "airlock-tunnel")
        .header("x-forwarded-client-cert", &certificate)
        .body(Full::<Bytes>::default())
        .unwrap();
    let upgraded = hyper::upgrade::on(sender.send_request(request).await.unwrap())
        .await
        .unwrap();
    let service = hyper::service::service_fn(|_| async { Err::<hyper::Response<String>, _>("never") });
    let mut ending =
        Box::pin(hyper::server::conn::http2::Builder::new(TokioExecutor::new()).serve_connection(upgraded, service));
    ending.as_mut().graceful_shutdown();
    let _ = ending.await;

    dial(&relay, &certificate, app()).await;
    for _ in 0..4 {
        assert_eq!(envoy(&relay, HOST, Request::get("/"), "").await.0, 200);
    }
}
