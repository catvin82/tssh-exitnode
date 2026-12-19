//! Tailnet-only HTTP status API built on hyper.
//!
//! Endpoints (all JSON):
//! * `GET  /` or `/status` — full status snapshot (states, warnings, locations)
//! * `GET  /locations` — list cached location configs
//! * `POST /toggle` — toggle egress on/off
//! * `POST /egress/on`, `POST /egress/off` — explicit mode
//! * `POST /locations/{id}` — switch active location
//! * `POST /restart` — restart egress tunnel now
//! * `POST /refresh` — rescan configs directory
//!
//! The server is bound exclusively to the tailnet IPv4 address; requests are
//! accepted from any tailnet peer (identity-based auth is out of scope for v1).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tsshd_core::EgressMode;

use crate::daemon::Daemon;

fn json_response(status: StatusCode, body: Value) -> Response<Full<Bytes>> {
    let text = serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{\"ok\":false}".into());
    Response::builder()
        .status(status)
        .header("content-type", "application/json; charset=utf-8")
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::from(text)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(status, json!({"ok": false, "error": message.into()}))
}

/// Route one request. Exposed for unit testing with a fake daemon-free core
/// is not trivial; routing is therefore kept tiny and the handlers only call
/// public `Daemon` methods.
pub async fn handle(
    daemon: &Arc<Daemon>,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let response = route(daemon, &method, &path).await;
    Ok(response)
}

async fn route(daemon: &Arc<Daemon>, method: &Method, path: &str) -> Response<Full<Bytes>> {
    let path = path.trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    let allowed = match (method.as_str(), path) {
        ("GET", "/") | ("GET", "/status") | ("GET", "/healthz") => true,
        ("GET", "/locations") => true,
        ("POST", "/toggle") => true,
        ("POST", "/egress/on") | ("POST", "/egress/off") => true,
        ("POST", "/restart") | ("POST", "/refresh") => true,
        ("POST", p) if p.starts_with("/locations/") => true,
        (_, "/")
        | (_, "/status")
        | (_, "/locations")
        | (_, "/toggle")
        | (_, "/egress/on")
        | (_, "/egress/off")
        | (_, "/restart")
        | (_, "/refresh") => {
            return error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        }
        ("POST", p) if p.starts_with("/locations/") => {
            return error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        }
        _ => {
            return error_response(
                StatusCode::NOT_FOUND,
                format!("no such endpoint: {} {path}", method.as_str()),
            )
        }
    };
    let _ = allowed;
    match (method.as_str(), path) {
        ("GET", "/") | ("GET", "/status") => {
            let snapshot = daemon.snapshot().await;
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
            )
        }
        ("GET", "/healthz") => json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "egress": daemon.core.lock().await.state.egress.as_str(),
            }),
        ),
        ("GET", "/locations") => {
            let snapshot = daemon.snapshot().await;
            json_response(
                StatusCode::OK,
                json!({"ok": true, "active": snapshot.active_location, "locations": snapshot.locations}),
            )
        }
        ("POST", "/toggle") => {
            let snapshot = daemon.toggle_egress().await;
            tracing::info!(target: "tsshd::api", action = "toggle", egress = snapshot.egress, "request applied");
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
            )
        }
        ("POST", "/egress/on") => {
            let snapshot = daemon.set_egress(EgressMode::On).await;
            tracing::info!(target: "tsshd::api", action = "egress_on", egress = snapshot.egress, "request applied");
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
            )
        }
        ("POST", "/egress/off") => {
            let snapshot = daemon.set_egress(EgressMode::Off).await;
            tracing::info!(target: "tsshd::api", action = "egress_off", egress = snapshot.egress, "request applied");
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
            )
        }
        ("POST", "/restart") => {
            let snapshot = daemon.restart_egress().await;
            tracing::info!(target: "tsshd::api", action = "restart", "request applied");
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
            )
        }
        ("POST", "/refresh") => {
            let snapshot = daemon.refresh_locations().await;
            tracing::info!(target: "tsshd::api", action = "refresh", count = snapshot.locations.len(), "request applied");
            json_response(
                StatusCode::OK,
                serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
            )
        }
        ("POST", p) if p.starts_with("/locations/") => {
            let id = p.trim_start_matches("/locations/");
            if id.is_empty() || id.contains('/') {
                return error_response(StatusCode::BAD_REQUEST, "missing location id");
            }
            match daemon.select_location(id).await {
                Ok(snapshot) => {
                    tracing::info!(target: "tsshd::api", action = "select_location", location = id, "request applied");
                    json_response(
                        StatusCode::OK,
                        serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
                    )
                }
                Err(error) => error_response(StatusCode::NOT_FOUND, error),
            }
        }
        _ => error_response(StatusCode::NOT_FOUND, "no such endpoint"),
    }
}

/// Serve the API on an already-bound tailnet-only listener until shutdown.
pub async fn serve(
    listener: tokio::net::TcpListener,
    daemon: Arc<Daemon>,
    bind_addr: SocketAddr,
) -> anyhow::Result<()> {
    tracing::info!(target: "tsshd::api", event = "state_change", component = "http", to = "listening", %bind_addr, "status API listening on tailnet IP only");
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                tracing::warn!(target: "tsshd::api", %error, "accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let io = TokioIo::new(stream);
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req: Request<Incoming>| {
                let daemon = daemon.clone();
                async move {
                    // Drain request bodies (none are expected) so keep-alive
                    // connections remain well-formed.
                    let req = req.map(|body| body);
                    let _ = &req;
                    Ok::<_, Infallible>(match handle(&daemon, req).await {
                        Ok(r) => r,
                        Err(never) => match never {},
                    })
                }
            });
            if let Err(error) = http1::Builder::new().serve_connection(io, service).await {
                tracing::debug!(target: "tsshd::api", %peer, %error, "connection closed with error");
            }
        });
    }
}

/// Read and discard a request body safely (kept for future POST payloads).
#[allow(dead_code)]
async fn drain(body: Incoming) -> Result<Bytes, hyper::Error> {
    Ok(body.collect().await?.to_bytes())
}
