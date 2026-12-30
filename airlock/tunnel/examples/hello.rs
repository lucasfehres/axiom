//! `cargo run --example hello -- hello.tunnel.pem`

use axum::{
    Router,
    extract::ws::{WebSocket, WebSocketUpgrade},
    http::HeaderMap,
    routing::get,
};
use std::{env, error::Error, fs};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt::init();
    let app = Router::new()
        .route("/", get(hello))
        .route("/echo", get(|ws: WebSocketUpgrade| async { ws.on_upgrade(echo) }));

    let identity = airlock_tunnel::Identity::from_pem_file(env::args().nth(1).ok_or("usage: hello <certificate>")?)?;
    let mut tunnel = airlock_tunnel::Tunnel::new(identity);
    // for CI, which has its own CA
    if let Ok(ca) = env::var("AIRLOCK_CA") {
        tunnel = tunnel.root_certificate(fs::read(ca)?)?;
    }
    Ok(tunnel.serve(app).await?)
}

async fn hello(headers: HeaderMap) -> String {
    let user = headers.get("x-airlock-user").and_then(|u| u.to_str().ok());
    let mut names: Vec<_> = headers.keys().map(|k| k.as_str()).collect();
    names.sort_unstable();
    format!("Hello {}\nheaders: {}\n", user.unwrap_or("nobody"), names.join(" "))
}

async fn echo(mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        if socket.send(message).await.is_err() {
            break;
        }
    }
}
