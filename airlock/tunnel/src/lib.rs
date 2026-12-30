//! Puts an Axum or Tower app behind Airlock, from anywhere that can reach it. The app connects *out* to Airlock, and
//! gets its requests over that connection. Nothing listens on a port.
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let app = axum::Router::new().route("/", axum::routing::get(|| async { "Hello" }));
//! let identity = airlock_tunnel::Identity::from_pem_file("hello.tunnel.pem")?;
//! airlock_tunnel::serve(identity, app).await?;
//! # Ok(())
//! # }
//! ```
//!
//! The certificate decides the hostname and who gets in, see `airlock provision` in docs/Airlock.md. Airlock sets the
//! header `X-Airlock-User` to the username of whoever makes the request. Visitors can't set it themselves.

pub mod certificate;
#[cfg(feature = "client")]
mod client;

#[cfg(feature = "client")]
#[doc(hidden)]
pub use client::serve_connection;
#[cfg(feature = "client")]
pub use client::{Error, Identity, Tunnel, serve};
