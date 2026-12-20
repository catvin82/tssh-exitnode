//! Environment / `.env` configuration.

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

/// Default status port (tailnet-only HTTP endpoint).
pub const DEFAULT_STATUS_PORT: u16 = 8787;
/// Default port for the optional LAN web UI.
pub const DEFAULT_WEBUI_PORT: u16 = 8787;
/// Default hostname handed to `tailscaled`.
pub const DEFAULT_HOSTNAME: &str = "exitnode";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    BadBool { key: &'static str, value: String },
    BadBind { key: &'static str, value: String },
    BadPort { value: String },
    BadSeconds { key: &'static str, value: String },
    BadTunnelBackend { value: String },
    Empty { key: &'static str },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::BadBool { key, value } => write!(
                f,
                "invalid boolean for {key}: {value:?} (use true/false/1/0/yes/no)"
            ),
            ConfigError::BadBind { key, value } => {
                write!(f, "invalid socket address for {key}: {value:?}")
            }
            ConfigError::BadPort { value } => write!(f, "invalid STATUS_PORT: {value:?}"),
            ConfigError::BadSeconds { key, value } => {
                write!(f, "invalid number of seconds for {key}: {value:?}")
            }
            ConfigError::BadTunnelBackend { value } => write!(
                f,
                "invalid TUNNEL_BACKEND: {value:?} (use wg-quick or dausos)"
            ),
            ConfigError::Empty { key } => write!(f, "{key} must not be empty"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Fully resolved daemon configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Tailscale auth key (optional: tailscaled may already be logged in).
    pub ts_authkey: Option<String>,
    /// Hostname shown in the tailnet.
    pub ts_hostname: String,
    /// Surfshark WireGuard private key (base64). Optional if configs are pre-provisioned.
    pub surfshark_private_key: Option<String>,
    /// Arm the kill-switch when the egress tunnel is down.
    pub kill_switch: bool,
    /// Enable the auto-failover watchdog.
    pub failover: bool,
    /// Data directory for state.json, cached wg configs, generated keys.
    pub data_dir: PathBuf,
    /// Port for the tailnet-only HTTP status endpoint.
    pub status_port: u16,
    /// Serve the read-only web UI (disabled by default).
    pub webui_enabled: bool,
    /// Address the web UI listener binds to (default `0.0.0.0:8787`, LAN reachable).
    pub webui_bind: SocketAddr,
    /// Optional bearer token required on every web UI request.
    pub webui_token: Option<String>,
    /// Interface name of the egress tunnel (default `wg0`).
    pub egress_iface: String,
    /// Interface name of the tailnet interface (default `tailscale0`).
    pub tailnet_iface: String,
    /// Interface used to reach the internet before the tunnel (default `eth0`).
    pub upstream_iface: String,
    /// Seconds of continuous egress unhealthiness before failover (default 120).
    pub failover_after: u64,
    /// Seconds between health probes (default 10).
    pub health_interval: u64,
    /// Path to the tailscale CLI used to discover the tailnet IP (default `tailscale`).
    pub tailscale_bin: String,
    /// Path to wg-quick (default `wg-quick`).
    pub wg_quick_bin: String,
    /// Egress tunnel backend: `wg-quick` (default) or `dausos`.
    pub tunnel_backend: String,
    /// Path to the `dausos-cli` binary (default `/usr/local/bin/dausos-cli`).
    pub dausos_bin: String,
    /// Path to the dausos options file (default `/etc/dausos/options.json`).
    pub dausos_options: PathBuf,
    /// Path to the dausos auth file (default `/etc/dausos/auth.json`).
    pub dausos_auth: PathBuf,
    /// Path to the dausos post-quantum root certificate (default
    /// `/etc/dausos/pqs-root.pem`).
    pub dausos_pqs_root: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            ts_authkey: None,
            ts_hostname: DEFAULT_HOSTNAME.to_string(),
            surfshark_private_key: None,
            kill_switch: true,
            failover: true,
            data_dir: PathBuf::from("/var/lib/tsshd"),
            status_port: DEFAULT_STATUS_PORT,
            webui_enabled: false,
            webui_bind: SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_WEBUI_PORT)),
            webui_token: None,
            egress_iface: "wg0".to_string(),
            tailnet_iface: "tailscale0".to_string(),
            upstream_iface: "eth0".to_string(),
            failover_after: 120,
            health_interval: 10,
            tailscale_bin: "tailscale".to_string(),
            wg_quick_bin: "wg-quick".to_string(),
            tunnel_backend: "wg-quick".to_string(),
            dausos_bin: "/usr/local/bin/dausos-cli".to_string(),
            dausos_options: PathBuf::from("/etc/dausos/options.json"),
            dausos_auth: PathBuf::from("/etc/dausos/auth.json"),
            dausos_pqs_root: PathBuf::from("/etc/dausos/pqs-root.pem"),
        }
    }
}

/// Parse a `HOST:PORT` socket address for a listener. Port 0 is rejected
/// because an ephemeral port would make the UI unreachable at a known address.
pub fn parse_bind(key: &'static str, value: &str) -> Result<SocketAddr, ConfigError> {
    match value.parse::<SocketAddr>() {
        Ok(addr) if addr.port() != 0 => Ok(addr),
        _ => Err(ConfigError::BadBind {
            key,
            value: value.to_string(),
        }),
    }
}

/// Parse common boolean spellings. Case-insensitive.
pub fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl Config {
    /// Parse `.env` text into a key/value map. Blank lines and `#` comments are
    /// skipped, an optional `export ` prefix is stripped, and a single pair of
    /// matching surrounding quotes is removed. First occurrence wins.
    pub fn parse_dotenv(text: &str) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line
                .strip_prefix("export ")
                .map(str::trim_start)
                .unwrap_or(line);
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let value = value.trim();
            let unquoted = if value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"'))
                    || (value.starts_with('\'') && value.ends_with('\'')))
            {
                &value[1..value.len() - 1]
            } else {
                value
            };
            map.entry(key.to_string())
                .or_insert_with(|| unquoted.to_string());
        }
        map
    }

    /// Build a configuration from a key/value map (environment plus `.env`).
    /// Unknown keys are ignored so the same `.env` can be shared with tooling.
    pub fn from_map(map: &BTreeMap<String, String>) -> Result<Config, ConfigError> {
        let def = Config::default();
        let get = |k: &str| map.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());

        let bool_of = |key: &'static str, default: bool| -> Result<bool, ConfigError> {
            match get(key) {
                None => Ok(default),
                Some(v) => parse_bool(v).ok_or_else(|| ConfigError::BadBool {
                    key,
                    value: v.to_string(),
                }),
            }
        };
        let secs_of = |key: &'static str, default: u64| -> Result<u64, ConfigError> {
            match get(key) {
                None => Ok(default),
                Some(v) => {
                    let n: u64 = v.parse().map_err(|_| ConfigError::BadSeconds {
                        key,
                        value: v.to_string(),
                    })?;
                    if n == 0 {
                        Err(ConfigError::BadSeconds {
                            key,
                            value: v.to_string(),
                        })
                    } else {
                        Ok(n)
                    }
                }
            }
        };

        let status_port = match get("STATUS_PORT") {
            None => def.status_port,
            Some(v) => v
                .parse::<u16>()
                .ok()
                .filter(|p| *p >= 1024)
                .ok_or_else(|| ConfigError::BadPort {
                    value: v.to_string(),
                })?,
        };

        let hostname = get("TS_HOSTNAME").unwrap_or(&def.ts_hostname).to_string();
        if hostname.is_empty() {
            return Err(ConfigError::Empty { key: "TS_HOSTNAME" });
        }

        let webui_bind = match get("WEBUI_BIND") {
            None => def.webui_bind,
            Some(v) => parse_bind("WEBUI_BIND", v)?,
        };

        let tunnel_backend = match get("TUNNEL_BACKEND") {
            None => def.tunnel_backend.clone(),
            Some(v) => match v {
                "wg-quick" | "dausos" => v.to_string(),
                _ => {
                    return Err(ConfigError::BadTunnelBackend {
                        value: v.to_string(),
                    })
                }
            },
        };

        Ok(Config {
            ts_authkey: get("TS_AUTHKEY").map(str::to_string),
            ts_hostname: hostname,
            surfshark_private_key: get("SURFSHARK_PRIVATE_KEY").map(str::to_string),
            kill_switch: bool_of("KILL_SWITCH", def.kill_switch)?,
            failover: bool_of("FAILOVER", def.failover)?,
            data_dir: get("DATA_DIR").map(PathBuf::from).unwrap_or(def.data_dir),
            status_port,
            webui_enabled: bool_of("WEBUI_ENABLED", def.webui_enabled)?,
            webui_bind,
            webui_token: get("WEBUI_TOKEN").map(str::to_string),
            egress_iface: get("EGRESS_IFACE").unwrap_or(&def.egress_iface).to_string(),
            tailnet_iface: get("TAILNET_IFACE")
                .unwrap_or(&def.tailnet_iface)
                .to_string(),
            upstream_iface: get("UPSTREAM_IFACE")
                .unwrap_or(&def.upstream_iface)
                .to_string(),
            failover_after: secs_of("FAILOVER_AFTER", def.failover_after)?,
            health_interval: secs_of("HEALTH_INTERVAL", def.health_interval)?,
            tailscale_bin: get("TAILSCALE_BIN")
                .unwrap_or(&def.tailscale_bin)
                .to_string(),
            wg_quick_bin: get("WG_QUICK_BIN").unwrap_or(&def.wg_quick_bin).to_string(),
            tunnel_backend,
            dausos_bin: get("DAUSOS_BIN").unwrap_or(&def.dausos_bin).to_string(),
            dausos_options: get("DAUSOS_OPTIONS")
                .map(PathBuf::from)
                .unwrap_or_else(|| def.dausos_options.clone()),
            dausos_auth: get("DAUSOS_AUTH")
                .map(PathBuf::from)
                .unwrap_or_else(|| def.dausos_auth.clone()),
            dausos_pqs_root: get("DAUSOS_PQS_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| def.dausos_pqs_root.clone()),
        })
    }

    /// Load `.env` (if present) then overlay the process environment on top.
    pub fn load(dotenv: Option<&str>) -> Result<Config, ConfigError> {
        let mut map = match dotenv {
            Some(text) => Config::parse_dotenv(text),
            None => BTreeMap::new(),
        };
        for key in CONFIG_KEYS {
            if let Ok(value) = std::env::var(key) {
                if !value.trim().is_empty() {
                    map.insert(key.to_string(), value);
                }
            }
        }
        Config::from_map(&map)
    }

    /// Validate an IPv4 address the HTTP status server may bind to: it must be
    /// inside the tailnet CGNAT range 100.64.0.0/10 and must never be 0.0.0.0.
    pub fn validate_status_bind(ip: Ipv4Addr) -> Result<(), String> {
        let octets = ip.octets();
        if octets[0] == 100 && (64..=127).contains(&octets[1]) {
            Ok(())
        } else {
            Err(format!(
                "refusing to bind status endpoint to {ip}: not a tailnet 100.64.0.0/10 address"
            ))
        }
    }

    /// Path to the persisted state file.
    pub fn state_path(&self) -> PathBuf {
        self.data_dir.join("state.json")
    }

    /// Directory holding cached WireGuard configs.
    pub fn configs_dir(&self) -> PathBuf {
        self.data_dir.join("configs")
    }
}

/// Every environment key the daemon understands.
pub const CONFIG_KEYS: &[&str] = &[
    "TS_AUTHKEY",
    "TS_HOSTNAME",
    "SURFSHARK_PRIVATE_KEY",
    "KILL_SWITCH",
    "FAILOVER",
    "DATA_DIR",
    "STATUS_PORT",
    "WEBUI_ENABLED",
    "WEBUI_BIND",
    "WEBUI_TOKEN",
    "EGRESS_IFACE",
    "TAILNET_IFACE",
    "UPSTREAM_IFACE",
    "FAILOVER_AFTER",
    "HEALTH_INTERVAL",
    "TAILSCALE_BIN",
    "WG_QUICK_BIN",
    "TUNNEL_BACKEND",
    "DAUSOS_BIN",
    "DAUSOS_OPTIONS",
    "DAUSOS_AUTH",
    "DAUSOS_PQS_ROOT",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn default_config_is_kill_switch_on_and_failover_on() {
        let c = Config::from_map(&map(&[])).unwrap();
        assert!(c.kill_switch);
        assert!(c.failover);
        assert_eq!(c.status_port, DEFAULT_STATUS_PORT);
        assert_eq!(c.failover_after, 120);
        assert_eq!(c.egress_iface, "wg0");
    }

    #[test]
    fn parses_all_fields_and_overrides_defaults() {
        let c = Config::from_map(&map(&[
            ("TS_AUTHKEY", "tskey-auth-placeholder"),
            ("TS_HOSTNAME", "my-exit"),
            ("SURFSHARK_PRIVATE_KEY", "private-key-placeholder"),
            ("KILL_SWITCH", "false"),
            ("FAILOVER", "0"),
            ("DATA_DIR", "/srv/tsshd"),
            ("STATUS_PORT", "9090"),
            ("FAILOVER_AFTER", "90"),
            ("HEALTH_INTERVAL", "5"),
            ("EGRESS_IFACE", "dausos"),
            ("UPSTREAM_IFACE", "end0"),
        ]))
        .unwrap();
        assert_eq!(c.ts_authkey.as_deref(), Some("tskey-auth-placeholder"));
        assert_eq!(c.ts_hostname, "my-exit");
        assert_eq!(
            c.surfshark_private_key.as_deref(),
            Some("private-key-placeholder")
        );
        assert!(!c.kill_switch);
        assert!(!c.failover);
        assert_eq!(c.data_dir, PathBuf::from("/srv/tsshd"));
        assert_eq!(c.status_port, 9090);
        assert_eq!(c.failover_after, 90);
        assert_eq!(c.health_interval, 5);
        assert_eq!(c.egress_iface, "dausos");
        assert_eq!(c.upstream_iface, "end0");
    }

    #[test]
    fn webui_defaults_to_disabled_on_lan_bind_without_token() {
        let c = Config::from_map(&map(&[])).unwrap();
        assert!(!c.webui_enabled);
        assert_eq!(
            c.webui_bind,
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, DEFAULT_WEBUI_PORT))
        );
        assert_eq!(c.webui_bind.to_string(), "0.0.0.0:8787");
        assert!(c.webui_token.is_none());
    }

    #[test]
    fn parses_webui_overrides() {
        let c = Config::from_map(&map(&[
            ("WEBUI_ENABLED", "yes"),
            ("WEBUI_BIND", "127.0.0.1:9001"),
            ("WEBUI_TOKEN", "token-placeholder"),
        ]))
        .unwrap();
        assert!(c.webui_enabled);
        assert_eq!(c.webui_bind, "127.0.0.1:9001".parse().unwrap());
        assert_eq!(c.webui_token.as_deref(), Some("token-placeholder"));
    }

    #[test]
    fn webui_token_empty_means_no_auth() {
        let c = Config::from_map(&map(&[("WEBUI_ENABLED", "true"), ("WEBUI_TOKEN", "")])).unwrap();
        assert!(c.webui_enabled);
        assert!(c.webui_token.is_none());
    }

    #[test]
    fn rejects_bad_webui_inputs() {
        assert!(matches!(
            Config::from_map(&map(&[("WEBUI_ENABLED", "sometimes")])),
            Err(ConfigError::BadBool {
                key: "WEBUI_ENABLED",
                ..
            })
        ));
        for bad in [
            "localhost:8787",
            "0.0.0.0",
            "0.0.0.0:0",
            "999.1.1.1:80",
            ":8787",
        ] {
            assert!(
                matches!(
                    Config::from_map(&map(&[("WEBUI_BIND", bad)])),
                    Err(ConfigError::BadBind {
                        key: "WEBUI_BIND",
                        ..
                    })
                ),
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn config_keys_cover_every_field_parsed_from_the_environment() {
        for key in ["WEBUI_ENABLED", "WEBUI_BIND", "WEBUI_TOKEN", "STATUS_PORT"] {
            assert!(CONFIG_KEYS.contains(&key), "{key} missing from CONFIG_KEYS");
        }
    }

    #[test]
    fn rejects_bad_inputs() {
        assert!(matches!(
            Config::from_map(&map(&[("KILL_SWITCH", "maybe")])),
            Err(ConfigError::BadBool { .. })
        ));
        assert!(matches!(
            Config::from_map(&map(&[("STATUS_PORT", "80")])),
            Err(ConfigError::BadPort { .. })
        ));
        assert!(matches!(
            Config::from_map(&map(&[("STATUS_PORT", "abc")])),
            Err(ConfigError::BadPort { .. })
        ));
        assert!(matches!(
            Config::from_map(&map(&[("FAILOVER_AFTER", "0")])),
            Err(ConfigError::BadSeconds { .. })
        ));
        assert!(matches!(
            Config::from_map(&map(&[("HEALTH_INTERVAL", "-5")])),
            Err(ConfigError::BadSeconds { .. })
        ));
    }

    #[test]
    fn tunnel_backend_defaults_to_wg_quick_with_dausos_paths() {
        let c = Config::from_map(&map(&[])).unwrap();
        assert_eq!(c.tunnel_backend, "wg-quick");
        assert_eq!(c.dausos_bin, "/usr/local/bin/dausos-cli");
        assert_eq!(c.dausos_options, PathBuf::from("/etc/dausos/options.json"));
        assert_eq!(c.dausos_auth, PathBuf::from("/etc/dausos/auth.json"));
        assert_eq!(c.dausos_pqs_root, PathBuf::from("/etc/dausos/pqs-root.pem"));
    }

    #[test]
    fn parses_dausos_backend_overrides() {
        let c = Config::from_map(&map(&[
            ("TUNNEL_BACKEND", "dausos"),
            ("DAUSOS_BIN", "/opt/dausos/bin/dausos-cli"),
            ("DAUSOS_OPTIONS", "/srv/dausos/options.json"),
            ("DAUSOS_AUTH", "/srv/dausos/auth.json"),
            ("DAUSOS_PQS_ROOT", "/srv/dausos/pqs-root.pem"),
        ]))
        .unwrap();
        assert_eq!(c.tunnel_backend, "dausos");
        assert_eq!(c.dausos_bin, "/opt/dausos/bin/dausos-cli");
        assert_eq!(c.dausos_options, PathBuf::from("/srv/dausos/options.json"));
        assert_eq!(c.dausos_auth, PathBuf::from("/srv/dausos/auth.json"));
        assert_eq!(c.dausos_pqs_root, PathBuf::from("/srv/dausos/pqs-root.pem"));
    }

    #[test]
    fn rejects_unknown_tunnel_backend() {
        assert!(matches!(
            Config::from_map(&map(&[("TUNNEL_BACKEND", "wireguard")])),
            Err(ConfigError::BadTunnelBackend { .. })
        ));
        assert!(matches!(
            Config::from_map(&map(&[("TUNNEL_BACKEND", "Dausos")])),
            Err(ConfigError::BadTunnelBackend { .. })
        ));
    }

    #[test]
    fn bool_parser_accepts_common_spellings() {
        for t in ["1", "true", "TRUE", "Yes", "on", " on "] {
            assert_eq!(parse_bool(t), Some(true), "{t}");
        }
        for f in ["0", "false", "NO", "off"] {
            assert_eq!(parse_bool(f), Some(false), "{f}");
        }
        assert_eq!(parse_bool("2"), None);
    }

    #[test]
    fn dotenv_parsing_skips_comments_blank_lines_and_quotes() {
        let text = "\n# comment\nTS_HOSTNAME = \"node-1\"\nexport KILL_SWITCH=false\nSTATUS_PORT=9000\nEMPTY=\nnot a pair\n";
        let m = Config::parse_dotenv(text);
        assert_eq!(m.get("TS_HOSTNAME").map(String::as_str), Some("node-1"));
        assert_eq!(m.get("KILL_SWITCH").map(String::as_str), Some("false"));
        assert_eq!(m.get("STATUS_PORT").map(String::as_str), Some("9000"));
        assert_eq!(m.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(m.len(), 4);
    }

    #[test]
    fn dotenv_single_quotes_and_first_wins() {
        let m = Config::parse_dotenv("A='x y'\nA=second\nB=plain value\n");
        assert_eq!(m.get("A").map(String::as_str), Some("x y"));
        assert_eq!(m.get("B").map(String::as_str), Some("plain value"));
    }

    #[test]
    fn status_bind_must_be_tailnet_ipv4() {
        assert!(Config::validate_status_bind("100.64.0.1".parse().unwrap()).is_ok());
        assert!(Config::validate_status_bind("100.101.102.103".parse().unwrap()).is_ok());
        assert!(Config::validate_status_bind("100.63.255.255".parse().unwrap()).is_err());
        assert!(Config::validate_status_bind("100.128.0.1".parse().unwrap()).is_err());
        assert!(Config::validate_status_bind("0.0.0.0".parse().unwrap()).is_err());
        assert!(Config::validate_status_bind("192.168.1.5".parse().unwrap()).is_err());
    }

    #[test]
    fn config_parses_when_no_env_is_set_and_daemon_load_keeps_dotenv() {
        // `Config::load` overlays real process env; only assert the dotenv path.
        let c = Config::load(Some("TS_HOSTNAME=from-dotenv\n")).unwrap();
        assert_eq!(c.ts_hostname, "from-dotenv");
        assert!(c.kill_switch);
    }
}
