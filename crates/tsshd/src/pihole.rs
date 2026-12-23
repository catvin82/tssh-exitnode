//! Minimal read-only Pi-hole v6 REST client for the web UI panel.
//!
//! Pi-hole is optional: when the CLI password file (`/etc/pihole/cli_pw`) is
//! missing or the API is unreachable the panel simply reports
//! `{"available": false}`. Only read-only endpoints are used — pausing,
//! gravity updates and list edits stay in Pi-hole's own admin UI.
//!
//! Flow (verified against Pi-hole v6.7):
//! * `POST /api/auth` with `{"password": <cli_pw>, "totp": null}` → `session.sid`
//! * `GET /api/stats/summary` (header `sid:`) → query + gravity summary
//! * `GET /api/config/dns` → upstream DNS servers, query-logging flag
//! * `GET /api/lists` → count of enabled block lists (adlists)
//! * version comes from the `/etc/pihole/versions` file (the REST API has no
//!   version endpoint in v6.x).
//!
//! Results are cached for [`CACHE_TTL`] so the SSE stream and the panel poll
//! never hammer the local API.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::CONTENT_TYPE;
use hyper::Method;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

/// Default location of the Pi-hole CLI API password (root-only, 0600).
pub const DEFAULT_CLI_PW_PATH: &str = "/etc/pihole/cli_pw";
/// Default location of the Pi-hole version file (`CORE_VERSION=...` lines).
pub const DEFAULT_VERSIONS_PATH: &str = "/etc/pihole/versions";
/// Default Pi-hole API base URL (admin UI listens on port 80 locally).
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1";

/// How long a fetched summary stays fresh.
const CACHE_TTL: Duration = Duration::from_secs(20);
/// Per-request timeout so an absent Pi-hole never stalls the panel or SSE.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Query tallies from `/api/stats/summary` (omitted when query logging is off
/// or the database is empty).
#[derive(Debug, Clone, Serialize)]
pub struct QueryStats {
    pub total: u64,
    pub blocked: u64,
    pub percent_blocked: f64,
}

/// Read-only Pi-hole summary shown by the web UI panel.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PiholeSummary {
    /// False when Pi-hole is absent, unauthenticated or unreachable.
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether the FTL API answered (FTL serves the v6 REST API, so a
    /// successful summary request is itself the liveness signal).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ftl_running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domains_being_blocked: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gravity_last_update: Option<u64>,
    /// Number of enabled block lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adlists: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstreams: Option<Vec<String>>,
    /// Present only when query logging produced tallies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queries: Option<QueryStats>,
}

impl PiholeSummary {
    /// The `{"available": false}` document shown as "Pi-hole not detected".
    pub fn unavailable() -> Value {
        json!({"available": false})
    }
}

/// Cached Pi-hole client. Cheap to clone behind the daemon's shared state.
pub struct PiholeClient {
    base_url: String,
    cli_pw_path: PathBuf,
    versions_path: PathBuf,
    cache: Mutex<Option<(Instant, Value)>>,
}

impl Default for PiholeClient {
    fn default() -> Self {
        Self::new(
            DEFAULT_BASE_URL.to_string(),
            PathBuf::from(DEFAULT_CLI_PW_PATH),
            PathBuf::from(DEFAULT_VERSIONS_PATH),
        )
    }
}

impl PiholeClient {
    pub fn new(base_url: impl Into<String>, cli_pw_path: PathBuf, versions_path: PathBuf) -> Self {
        PiholeClient {
            base_url: base_url.into(),
            cli_pw_path,
            versions_path,
            cache: Mutex::new(None),
        }
    }

    /// Current summary, refetching at most once per [`CACHE_TTL`].
    pub async fn summary(&self) -> Value {
        if let Some((fetched_at, cached)) = &*self.cache.lock().await {
            if fetched_at.elapsed() < CACHE_TTL {
                return cached.clone();
            }
        }
        let fresh = self.fetch().await;
        *self.cache.lock().await = Some((Instant::now(), fresh.clone()));
        fresh
    }

    /// One uncached fetch: auth, then the read-only summary endpoints.
    async fn fetch(&self) -> Value {
        let Ok(password) = tokio::fs::read_to_string(&self.cli_pw_path).await else {
            return PiholeSummary::unavailable();
        };
        let password = password.trim();
        if password.is_empty() {
            return PiholeSummary::unavailable();
        }
        let client: Client<HttpConnector, Full<Bytes>> =
            Client::builder(TokioExecutor::new()).build(HttpConnector::new());

        let auth = match self
            .request(
                &client,
                &Method::POST,
                "/api/auth",
                Some(json!({"password": password, "totp": Value::Null})),
                None,
            )
            .await
        {
            Ok(value) => value,
            Err(_) => return PiholeSummary::unavailable(),
        };
        let sid = auth
            .pointer("/session/sid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if sid.is_empty() {
            // Wrong/missing password: nothing readable.
            return PiholeSummary::unavailable();
        }

        // FTL serves the v6 REST API: a successful summary request is the
        // liveness signal. A failure here means FTL is down or the API errored.
        let summary = match self
            .request(
                &client,
                &Method::GET,
                "/api/stats/summary",
                None,
                Some(&sid),
            )
            .await
        {
            Ok(value) => value,
            Err(_) => {
                // Authenticated but FTL not answering: report what we know.
                return json!({"available": true, "ftl_running": false});
            }
        };

        let dns = self
            .request(&client, &Method::GET, "/api/config/dns", None, Some(&sid))
            .await
            .ok();
        let lists = self
            .request(&client, &Method::GET, "/api/lists", None, Some(&sid))
            .await
            .ok();

        let mut out = PiholeSummary {
            available: true,
            version: read_core_version(&self.versions_path).await,
            ftl_running: Some(true),
            domains_being_blocked: summary
                .pointer("/gravity/domains_being_blocked")
                .and_then(Value::as_u64),
            gravity_last_update: summary
                .pointer("/gravity/last_update")
                .and_then(Value::as_u64),
            adlists: lists.as_ref().map(|lists| {
                lists["lists"]
                    .as_array()
                    .map(|entries| {
                        entries
                            .iter()
                            .filter(|entry| {
                                entry["type"].as_str() == Some("block")
                                    && entry["enabled"].as_bool() == Some(true)
                            })
                            .count() as u64
                    })
                    .unwrap_or(0)
            }),
            upstreams: dns.as_ref().and_then(|dns| {
                dns.pointer("/config/dns/upstreams")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
            }),
            queries: None,
        };

        // Query tallies only when logging actually produced data; with
        // QUERY_LOGGING=false the summary stays empty and the field is
        // omitted so the panel does not show a misleading zero.
        let query_logging_off = dns
            .as_ref()
            .and_then(|dns| dns.pointer("/config/dns/queryLogging"))
            .and_then(Value::as_bool)
            == Some(false);
        if !query_logging_off {
            if let Some(queries) = summary.get("queries") {
                let total = queries.get("total").and_then(Value::as_u64).unwrap_or(0);
                if total > 0 {
                    out.queries = Some(QueryStats {
                        total,
                        blocked: queries.get("blocked").and_then(Value::as_u64).unwrap_or(0),
                        percent_blocked: (queries
                            .get("percent_blocked")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                            * 10.0)
                            .round()
                            / 10.0,
                    });
                }
            }
        }

        serde_json::to_value(out).unwrap_or_else(|_| PiholeSummary::unavailable())
    }

    /// One JSON request against the Pi-hole API with [`REQUEST_TIMEOUT`].
    async fn request(
        &self,
        client: &Client<HttpConnector, Full<Bytes>>,
        method: &Method,
        path: &str,
        body: Option<Value>,
        sid: Option<&str>,
    ) -> Result<Value, ()> {
        let url: hyper::Uri = format!("{}{path}", self.base_url).parse().map_err(|_| ())?;
        let mut builder = hyper::Request::builder().method(method.clone()).uri(url);
        if let Some(sid) = sid {
            builder = builder.header("sid", sid);
        }
        let request = match body {
            Some(body) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(body.to_string()))),
            None => builder.body(Full::new(Bytes::new())),
        }
        .map_err(|_| ())?;
        let response = tokio::time::timeout(REQUEST_TIMEOUT, client.request(request))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .map_err(|_| ())?
            .to_bytes();
        serde_json::from_slice(&bytes).map_err(|_| ())
    }
}

/// Parse `CORE_VERSION=` out of the Pi-hole versions file (best effort).
async fn read_core_version(path: &Path) -> Option<String> {
    let text = tokio::fs::read_to_string(path).await.ok()?;
    for line in text.lines() {
        if let Some(value) = line.trim().strip_prefix("CORE_VERSION=") {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_is_the_absent_panel_document() {
        assert_eq!(PiholeSummary::unavailable(), json!({"available": false}));
    }

    #[tokio::test]
    async fn missing_cli_password_yields_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let client = PiholeClient::new(
            DEFAULT_BASE_URL.to_string(),
            dir.path().join("cli_pw"),
            dir.path().join("versions"),
        );
        assert_eq!(client.summary().await, PiholeSummary::unavailable());
    }

    #[tokio::test]
    async fn unreachable_api_yields_unavailable_without_hanging() {
        // Port 1 on loopback: connection refused immediately.
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("cli_pw"), "hunter2\n").expect("write pw");
        let client = PiholeClient::new(
            "http://127.0.0.1:1",
            dir.path().join("cli_pw"),
            dir.path().join("versions"),
        );
        let value = tokio::time::timeout(Duration::from_secs(10), client.summary())
            .await
            .expect("summary must not hang");
        assert_eq!(value, PiholeSummary::unavailable());
    }

    #[tokio::test]
    async fn version_file_parses_core_version() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("versions");
        std::fs::write(
            &path,
            "CORE_VERSION=v6.7\nWEB_VERSION=v6.6.2\nFTL_VERSION=v6.9.1\n",
        )
        .expect("write versions");
        assert_eq!(read_core_version(&path).await.as_deref(), Some("v6.7"));
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(read_core_version(&path).await, None);
    }
}
