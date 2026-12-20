//! HTTP status API and optional LAN web UI, built on hyper.
//!
//! JSON API endpoints (bound to the tailnet IP only):
//! * `GET  /` or `/status` — full status snapshot (states, warnings, locations)
//! * `GET  /locations` — list cached location configs
//! * `POST /toggle` — toggle egress on/off
//! * `POST /egress/on`, `POST /egress/off` — explicit mode
//! * `POST /locations/{id}` — switch active location
//! * `POST /restart` — restart egress tunnel now
//! * `POST /refresh` — rescan configs directory
//!
//! Web UI (optional, own listener on `WEBUI_BIND`, LAN reachable):
//! * `GET  /` — single-page status UI (embedded HTML, no build step)
//! * `GET  /api/status` — read-only JSON snapshot consumed by the page
//!
//! Both servers share [`route`]; only the web UI listener additionally serves
//! the page and enforces `WEBUI_TOKEN` when one is configured. Identity-based
//! auth for the tailnet API remains out of scope for v1.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tsshd_core::EgressMode;

use crate::daemon::Daemon;

/// Embedded single-page status UI (dark theme, mobile friendly, no npm build).
const WEBUI_HTML: &str = include_str!("../assets/webui.html");
/// Embedded page shown when `WEBUI_TOKEN` is set and the request lacks it.
const WEBUI_LOGIN_HTML: &str = include_str!("../assets/webui_login.html");

/// Which listener handled a request. The web UI listener serves the embedded
/// page and, when a token is configured, requires it on every request; the
/// tailnet status listener keeps its original JSON-only behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// Tailnet-only JSON API (unchanged v1 behavior, no auth).
    StatusApi,
    /// LAN web UI listener with optional bearer-token auth.
    WebUi,
}

fn json_response(status: StatusCode, body: Value) -> Response<Full<Bytes>> {
    let text = serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{\"ok\":false}".into());
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(text)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn html_response(status: StatusCode, html: &'static str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        // The page is fully self-contained (inline CSS/JS); forbid everything
        // else so an injected string can never become a script source.
        .header(
            CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        )
        .body(Full::new(Bytes::from_static(html.as_bytes())))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b""))))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(status, json!({"ok": false, "error": message.into()}))
}

/// Constant-time-ish bearer-token comparison. Token auth on a LAN UI is a
/// coarse gate, not a cryptographic boundary, but comparing every byte keeps
/// the obvious timing signal out of the check.
fn token_matches(expected: &str, presented: &str) -> bool {
    let (a, b) = (expected.as_bytes(), presented.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Extract a `Bearer <token>` credential from the request headers.
fn bearer_token<B>(req: &Request<B>) -> Option<&str> {
    let value = req.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ").or_else(|| {
        // Scheme names are case-insensitive per RFC 7235.
        value
            .get(..7)
            .filter(|prefix| prefix.eq_ignore_ascii_case("bearer "))
            .map(|_| &value[7..])
    })?;
    Some(token.trim())
}

/// Whether a request to the web UI listener may proceed.
fn webui_authorized<B>(token: Option<&str>, req: &Request<B>) -> bool {
    match token {
        // Empty/unset token: no auth, as documented.
        None => true,
        Some(expected) => bearer_token(req).is_some_and(|given| token_matches(expected, given)),
    }
}

/// Route one request for a given listener surface. Handlers only call public
/// `Daemon` methods, so routing stays tiny and testable.
pub async fn route(
    daemon: &Arc<Daemon>,
    surface: Surface,
    token: Option<&str>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    if surface == Surface::WebUi && !webui_authorized(token, &req) {
        // Browsers cannot attach an Authorization header to a typed URL, so
        // serve a tiny token form instead of a bare 401 document.
        return if req.method() == Method::GET || req.method() == Method::HEAD {
            html_response(StatusCode::UNAUTHORIZED, WEBUI_LOGIN_HTML)
        } else {
            error_response(StatusCode::UNAUTHORIZED, "invalid or missing bearer token")
        };
    }
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    route_inner(daemon, surface, &method, &path).await
}

async fn route_inner(
    daemon: &Arc<Daemon>,
    surface: Surface,
    method: &Method,
    path: &str,
) -> Response<Full<Bytes>> {
    let path = path.trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };

    // The web UI listener serves the embedded page and a read-only JSON
    // snapshot. Everything else is the shared status API.
    if surface == Surface::WebUi {
        match (method.as_str(), path) {
            ("GET", "/") | ("GET", "/index.html") => {
                return html_response(StatusCode::OK, WEBUI_HTML)
            }
            ("GET", "/api/status") => {
                let snapshot = daemon.snapshot().await;
                return json_response(
                    StatusCode::OK,
                    serde_json::to_value(snapshot).unwrap_or_else(|_| json!({"ok": true})),
                );
            }
            _ => {}
        }
    }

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

/// Accept connections on `listener` and answer them with `surface` semantics.
///
/// Shared by the tailnet status API and the optional LAN web UI listener; the
/// only difference is the route surface and whether a token is enforced.
pub async fn serve_listener(
    listener: tokio::net::TcpListener,
    daemon: Arc<Daemon>,
    surface: Surface,
    token: Option<Arc<str>>,
) -> anyhow::Result<()> {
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
        let token = token.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req: Request<Incoming>| {
                let daemon = daemon.clone();
                let token = token.clone();
                async move { Ok::<_, Infallible>(route(&daemon, surface, token.as_deref(), req).await) }
            });
            if let Err(error) = http1::Builder::new().serve_connection(io, service).await {
                tracing::debug!(target: "tsshd::api", %peer, %error, "connection closed with error");
            }
        });
    }
}

/// Serve the API on an already-bound tailnet-only listener until shutdown.
pub async fn serve(
    listener: tokio::net::TcpListener,
    daemon: Arc<Daemon>,
    bind_addr: SocketAddr,
) -> anyhow::Result<()> {
    tracing::info!(target: "tsshd::api", event = "state_change", component = "http", to = "listening", %bind_addr, "status API listening on tailnet IP only");
    serve_listener(listener, daemon, Surface::StatusApi, None).await
}

/// Serve the optional LAN web UI on an already-bound listener until shutdown.
pub async fn serve_webui(
    listener: tokio::net::TcpListener,
    daemon: Arc<Daemon>,
    bind_addr: SocketAddr,
    token: Option<Arc<str>>,
) -> anyhow::Result<()> {
    tracing::info!(
        target: "tsshd::api",
        event = "state_change",
        component = "webui",
        to = "listening",
        %bind_addr,
        auth = if token.is_some() { "bearer" } else { "none" },
        "web UI listening (LAN reachable)"
    );
    serve_listener(listener, daemon, Surface::WebUi, token).await
}

/// Read and discard a request body safely (kept for future POST payloads).
#[allow(dead_code)]
async fn drain(body: Incoming) -> Result<Bytes, hyper::Error> {
    Ok(body.collect().await?.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_webui_is_self_contained_html() {
        let page = WEBUI_HTML.trim_start();
        assert!(
            page.starts_with("<!doctype html>"),
            "page must be a full document"
        );
        assert!(page.contains("<title>tsshd status</title>"));
        // No external assets: everything is inline, so no build step or CDN.
        assert!(!page.contains("src=\"http"));
        assert!(!page.contains("href=\"http"));
        assert!(page.contains("setInterval(fetchStatus, 5000)"));
        assert!(page.contains("/api/status"));
        for field in [
            "tunnel.backend",
            "tunnel.phase",
            "tailscale",
            "firewall",
            "last_error",
            "uptime_seconds",
        ] {
            assert!(page.contains(field), "page does not render {field}");
        }
        let login = WEBUI_LOGIN_HTML.trim_start();
        assert!(login.starts_with("<!doctype html>"));
        assert!(login.contains("WEBUI_TOKEN"));
    }

    #[test]
    fn html_response_is_html_with_locked_down_csp() {
        let response = html_response(StatusCode::OK, WEBUI_HTML);
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(
            headers.get(CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
        assert_eq!(headers.get(CACHE_CONTROL).unwrap(), "no-store");
        let csp = headers
            .get(CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains("frame-ancestors 'none'"));
        assert!(!csp.contains("https:"));
    }

    #[test]
    fn token_comparison_is_exact() {
        assert!(token_matches("secret", "secret"));
        assert!(!token_matches("secret", "secreT"));
        assert!(!token_matches("secret", "secret "));
        assert!(!token_matches("secret", ""));
        assert!(!token_matches("secret", "secre"));
        assert!(token_matches("", ""));
    }

    #[test]
    fn bearer_header_is_parsed_case_insensitively() {
        let req = Request::builder()
            .header(AUTHORIZATION, "bearer abc123")
            .body(())
            .unwrap();
        assert_eq!(bearer_token(&req), Some("abc123"));

        let req = Request::builder()
            .header(AUTHORIZATION, "Bearer abc123")
            .body(())
            .unwrap();
        assert_eq!(bearer_token(&req), Some("abc123"));

        let req = Request::builder()
            .header(AUTHORIZATION, "Basic abc123")
            .body(())
            .unwrap();
        assert_eq!(bearer_token(&req), None);

        let req = Request::builder().body(()).unwrap();
        assert_eq!(bearer_token(&req), None);
    }

    #[test]
    fn webui_auth_matrix() {
        let anon = Request::builder().body(()).unwrap();
        let good = Request::builder()
            .header(AUTHORIZATION, "Bearer tok")
            .body(())
            .unwrap();
        let bad = Request::builder()
            .header(AUTHORIZATION, "Bearer nope")
            .body(())
            .unwrap();
        // No token configured: everything is allowed.
        assert!(webui_authorized(None, &anon));
        assert!(webui_authorized(None, &bad));
        // Token configured: every request, including the page, needs it.
        assert!(webui_authorized(Some("tok"), &good));
        assert!(!webui_authorized(Some("tok"), &anon));
        assert!(!webui_authorized(Some("tok"), &bad));
    }

    /// Build a daemon whose state lives in a throwaway directory. Nothing is
    /// spawned (no tailscaled, no wg-quick) until a handler asks for it.
    async fn test_daemon() -> (tempfile::TempDir, Arc<Daemon>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = tsshd_core::Config {
            data_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        let daemon = Daemon::new(cfg).await.expect("daemon");
        (dir, daemon)
    }

    /// Minimal HTTP/1.1 GET over a real socket; returns (status, raw response).
    async fn get(addr: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{auth}\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write request");
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.expect("read response");
        let text = String::from_utf8_lossy(&buf).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        (status, text)
    }

    #[tokio::test]
    async fn webui_listener_serves_html_and_status_json() {
        let (_dir, daemon) = test_daemon().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve_webui(listener, daemon, addr, None).await;
        });

        let (status, body) = get(addr, "/", None).await;
        assert_eq!(status, 200, "{body}");
        assert!(
            body.to_ascii_lowercase()
                .contains("content-type: text/html; charset=utf-8"),
            "{body}"
        );
        assert!(body.contains("<title>tsshd status</title>"), "{body}");

        let (status, body) = get(addr, "/api/status", None).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"ok\": true"), "{body}");
        assert!(body.contains("\"tunnel\""), "{body}");
    }

    #[tokio::test]
    async fn webui_listener_requires_the_token_everywhere_when_configured() {
        let (_dir, daemon) = test_daemon().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve_webui(listener, daemon, addr, Some(Arc::from("s3cret"))).await;
        });

        // The page itself is protected too, and answers with the token form.
        let (status, body) = get(addr, "/", None).await;
        assert_eq!(status, 401, "{body}");
        assert!(body.contains("WEBUI_TOKEN"), "{body}");

        let (status, _body) = get(addr, "/api/status", Some("wrong")).await;
        assert_eq!(status, 401);

        let (status, body) = get(addr, "/", Some("s3cret")).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("<title>tsshd status</title>"), "{body}");

        let (status, body) = get(addr, "/api/status", Some("s3cret")).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"ok\": true"), "{body}");
    }

    #[tokio::test]
    async fn status_api_listener_stays_json_only() {
        let (_dir, daemon) = test_daemon().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = serve(listener, daemon, addr).await;
        });

        // `/` on the tailnet listener is still the JSON snapshot, not the page.
        let (status, body) = get(addr, "/", None).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("application/json"), "{body}");
        assert!(!body.contains("<title>tsshd status</title>"), "{body}");
    }
}
