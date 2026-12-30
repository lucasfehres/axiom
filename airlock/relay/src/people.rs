//! The people's side: sends requests of people who logged in to the right app, if its certificate lets them in

use crate::{Body, BoxError, text, tunnels::Tunnels};
use http_body_util::{BodyExt, Empty};
use hyper::{
    Method, Request, Response, StatusCode, Uri, Version,
    body::Incoming,
    ext::Protocol,
    header::{self, HeaderMap, HeaderName, HeaderValue},
};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tracing::{debug, info};

/// Envoy's login cookies start with this, for every app
const LOGIN_COOKIES: &[u8] = b"__secure-airlock-";
const USER: HeaderName = HeaderName::from_static("x-airlock-user");
const GROUPS: HeaderName = HeaderName::from_static("x-airlock-groups");
/// These belong to a connection rather than a request, and HTTP/2 doesn't allow them
const CONNECTION_HEADERS: [HeaderName; 6] = [
    header::CONNECTION,
    header::UPGRADE,
    header::TRANSFER_ENCODING,
    header::TE,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
];

pub async fn handle(tunnels: Arc<Tunnels>, mut request: Request<Incoming>) -> Response<Body> {
    let Some((user, groups)) = person(request.headers()) else {
        return text(StatusCode::FORBIDDEN, "Airlock doesn't know who you are.");
    };
    let Some(host) = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return text(StatusCode::BAD_REQUEST, "The request has no hostname.");
    };
    let host = host.split(':').next().unwrap_or_default().to_ascii_lowercase();

    let mut candidates = tunnels.get(&host);
    if candidates.is_empty() {
        return text(StatusCode::SERVICE_UNAVAILABLE, "This app isn't connected to Airlock.");
    }
    // copies of an app can have certificates with different rules, such as while those change
    candidates.retain(|t| t.grant.allows(&user, &groups));
    if candidates.is_empty() {
        info!(host, user, "refused someone that the app's certificate doesn't let in");
        return text(StatusCode::FORBIDDEN, "You don't have access to this app.");
    }

    let websocket = request
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|u| u.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let visitor = websocket.then(|| hyper::upgrade::on(&mut request));
    let Some(mut request) = for_app(request, &host, websocket) else {
        return text(StatusCode::BAD_REQUEST, "Airlock can't pass on this request.");
    };
    let mut response = None;
    for tunnel in candidates {
        match tunnel.sender.clone().try_send_request(request).await {
            Ok(r) => {
                response = Some(r);
                break;
            }
            Err(mut error) => match error.take_message() {
                // it never left, because the tunnel just closed
                Some(unsent) => request = unsent,
                None => {
                    debug!(host, error = %error.error(), "request failed");
                    break;
                }
            },
        }
    }
    let Some(mut response) = response else {
        return text(StatusCode::BAD_GATEWAY, "The app didn't answer.");
    };

    remove_connection_headers(response.headers_mut());
    keep_login_cookies(response.headers_mut());
    match visitor {
        Some(visitor) if response.status() == StatusCode::OK => {
            let app = hyper::upgrade::on(&mut response);
            tokio::spawn(async move {
                if let (Ok(visitor), Ok(app)) = tokio::join!(visitor, app) {
                    let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(visitor), &mut TokioIo::new(app)).await;
                }
            });
            *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            let headers = response.headers_mut();
            headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            response.map(|_| Empty::new().map_err(|never| match never {}).boxed())
        }
        _ => {
            *response.version_mut() = Version::HTTP_11;
            response.map(|body| body.map_err(BoxError::from).boxed())
        }
    }
}

/// Who Envoy says it is: the username, and the groups as a JSON list
fn person(headers: &HeaderMap) -> Option<(String, Vec<String>)> {
    let user = headers.get(USER)?.to_str().ok().filter(|u| !u.is_empty())?;
    let groups = serde_json::from_slice(headers.get(GROUPS)?.as_bytes()).ok()?;
    Some((user.to_owned(), groups))
}

/// Turns Envoy's HTTP/1.1 request into one for the tunnel
fn for_app(request: Request<Incoming>, host: &str, websocket: bool) -> Option<Request<Body>> {
    let (mut parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    parts.uri = Uri::builder()
        .scheme("https")
        .authority(host)
        .path_and_query(path)
        .build()
        .ok()?;
    parts.version = Version::HTTP_2;
    remove_connection_headers(&mut parts.headers);
    parts.headers.remove(header::HOST);
    parts.headers.remove(GROUPS);
    parts.extensions.clear();
    if parts.method == Method::CONNECT {
        return None;
    }
    if !websocket {
        return Some(Request::from_parts(parts, body.map_err(BoxError::from).boxed()));
    }
    // how HTTP/2 opens a WebSocket (RFC 8441)
    parts.method = Method::CONNECT;
    parts.extensions.insert(Protocol::from_static("websocket"));
    Some(Request::from_parts(
        parts,
        Empty::new().map_err(|never| match never {}).boxed(),
    ))
}

fn remove_connection_headers(headers: &mut HeaderMap) {
    // Connection can name more of them
    let named: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| name.trim().parse::<HeaderName>().ok())
        .collect();
    for name in named.iter().chain(&CONNECTION_HEADERS) {
        headers.remove(name);
    }
}

/// All apps share one login, so an app must not be able to replace someone's login cookies with others
fn keep_login_cookies(headers: &mut HeaderMap) {
    let header::Entry::Occupied(cookies) = headers.entry(header::SET_COOKIE) else {
        return;
    };
    let (name, cookies) = cookies.remove_entry_mult();
    let cookies: Vec<_> = cookies
        .filter(|c| {
            let c = c.as_bytes().trim_ascii_start();
            // a cookie without a name can look like one with a name to the server
            let c = c.strip_prefix(b"=").unwrap_or(c).trim_ascii_start();
            !c.get(..LOGIN_COOKIES.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(LOGIN_COOKIES))
        })
        .collect();
    for cookie in cookies {
        headers.append(name.clone(), cookie);
    }
}
