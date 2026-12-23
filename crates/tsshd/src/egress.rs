//! Egress tunnel supervisor: `wg-quick up/down` or a supervised `dausos-cli`
//! child, with health probing.
//!
//! `wg-quick` takes the kernel interface name from the config *file name*
//! (and `wg setconf` rejects a `Name =` key), so a location is never handed to
//! `wg-quick` directly: [`Egress::up`] stages it as `<EGRESS_IFACE>.conf` and
//! the resulting device is always exactly `EGRESS_IFACE`.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use serde_json::Value;
use tokio::process::{Child, Command};
use tsshd_core::{Location, TunnelPhase};

use crate::cmd;

/// Read the current dausos server (`"host:port"`) from an options.json file.
/// Returns `None` when the file is missing, unreadable or has no hostname.
pub fn read_dausos_server(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    let host = doc.get("server_hostname")?.as_str()?;
    if host.is_empty() {
        return None;
    }
    let port = doc.get("server_port").and_then(Value::as_u64);
    Some(match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// Validate a dausos server hostname: bare host (no scheme, port, path or
/// whitespace), DNS-safe characters only, at most 253 characters.
pub fn valid_dausos_hostname(hostname: &str) -> bool {
    !hostname.is_empty()
        && hostname.len() <= 253
        && !hostname.contains('@')
        && hostname
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !hostname.starts_with('.')
        && !hostname.ends_with('.')
        && !hostname.ends_with('-')
}

/// Pure rewrite of a dausos options document: set `server_hostname` and
/// `server_port`, preserving every other field. Errors on a non-object
/// document or an invalid hostname.
pub fn patch_dausos_options(doc: &Value, hostname: &str, port: u16) -> Result<Value, String> {
    if !valid_dausos_hostname(hostname) {
        return Err(format!("invalid dausos server hostname: {hostname:?}"));
    }
    if port == 0 {
        return Err("invalid dausos server port: must be 1-65535".into());
    }
    let Some(object) = doc.as_object() else {
        return Err("dausos options file is not a JSON object".into());
    };
    let mut patched = object.clone();
    patched.insert(
        "server_hostname".into(),
        Value::String(hostname.to_string()),
    );
    patched.insert("server_port".into(), Value::from(u64::from(port)));
    Ok(Value::Object(patched))
}

/// How the tunnel is brought up/down. WireGuard via `wg-quick`, or a
/// supervised `dausos-cli` child process.
pub trait TunnelBackend: Send + Sync {
    fn up_cmd(&self, iface: &str, config: &Path) -> (String, Vec<String>);
    fn down_cmd(&self, iface: &str, config: &Path) -> (String, Vec<String>);
    fn name(&self) -> &'static str;

    /// Whether this backend is a long-running process that `Egress` owns
    /// (spawned on `up`, polled for liveness, killed on `down`) instead of a
    /// one-shot `up`/`down` command pair.
    fn supports_supervision(&self) -> bool {
        false
    }

    /// Spawn the supervised tunnel process. Only called when
    /// [`TunnelBackend::supports_supervision`] returns true; backends that are
    /// driven by one-shot commands get the default, which reports that
    /// supervision is unsupported.
    fn spawn_child(&self, _iface: &str, _config: &Path) -> io::Result<Child> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{} backend does not support a supervised child",
                self.name()
            ),
        ))
    }
}

/// `wg-quick up <file>` / `wg-quick down <file>`.
pub struct WgQuickBackend {
    pub wg_quick_bin: String,
}

impl TunnelBackend for WgQuickBackend {
    fn up_cmd(&self, _iface: &str, config: &Path) -> (String, Vec<String>) {
        (
            self.wg_quick_bin.clone(),
            vec!["up".into(), config.display().to_string()],
        )
    }
    fn down_cmd(&self, _iface: &str, config: &Path) -> (String, Vec<String>) {
        (
            self.wg_quick_bin.clone(),
            vec!["down".into(), config.display().to_string()],
        )
    }
    fn name(&self) -> &'static str {
        "wg-quick"
    }
}

/// `dausos-cli -options <options.json> -auth <auth.json>` kept running as a
/// supervised child; the process owns the TUN (configured as `tun_name` in
/// `options.json`, which must equal `EGRESS_IFACE`).
pub struct DausosBackend {
    pub bin: String,
    pub options: PathBuf,
    pub auth: PathBuf,
}

impl TunnelBackend for DausosBackend {
    fn up_cmd(&self, _iface: &str, _config: &Path) -> (String, Vec<String>) {
        (
            self.bin.clone(),
            vec![
                "-options".into(),
                self.options.display().to_string(),
                "-auth".into(),
                self.auth.display().to_string(),
            ],
        )
    }
    /// Teardown is the child kill performed by [`Egress::down`]; there is no
    /// `down` command to run.
    fn down_cmd(&self, _iface: &str, _config: &Path) -> (String, Vec<String>) {
        (String::new(), Vec::new())
    }
    fn name(&self) -> &'static str {
        "dausos"
    }
    fn supports_supervision(&self) -> bool {
        true
    }
    fn spawn_child(&self, iface: &str, config: &Path) -> io::Result<Child> {
        let (bin, args) = self.up_cmd(iface, config);
        Command::new(&bin)
            .args(&args)
            .kill_on_drop(true)
            // Piped so future reconnect/stats commands can be written to the
            // child; its own logging goes to the journal via inherit.
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
    }
}

/// Runtime status of the egress tunnel.
#[derive(Debug, Clone)]
pub struct EgressStatus {
    pub phase: TunnelPhase,
    pub active_location: Option<String>,
    pub interface_present: bool,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub restarts: u32,
}

impl Default for EgressStatus {
    fn default() -> Self {
        EgressStatus {
            phase: TunnelPhase::Stopped,
            active_location: None,
            interface_present: false,
            consecutive_failures: 0,
            last_error: None,
            restarts: 0,
        }
    }
}

/// Outcome of one liveness probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// The tunnel interface exists in the kernel.
    pub present: bool,
    /// Interface exists and WireGuard reports a configured peer.
    pub healthy: bool,
}

/// Owns the currently loaded location and performs tunnel lifecycle actions.
pub struct Egress {
    pub iface: String,
    pub backend: Box<dyn TunnelBackend>,
    /// Directory the active location config is staged into under the name
    /// `<iface>.conf`.
    stage_dir: PathBuf,
    status: EgressStatus,
    loaded_config: Option<PathBuf>,
    loaded_location: Option<String>,
    /// Supervised backend process (`supports_supervision()` only).
    child: Option<Child>,
}

impl Egress {
    pub fn new(
        iface: impl Into<String>,
        stage_dir: impl Into<PathBuf>,
        backend: Box<dyn TunnelBackend>,
    ) -> Self {
        Egress {
            iface: iface.into(),
            stage_dir: stage_dir.into(),
            backend,
            status: EgressStatus::default(),
            loaded_config: None,
            loaded_location: None,
            child: None,
        }
    }

    pub fn status(&self) -> &EgressStatus {
        &self.status
    }

    pub fn set_status<F: FnOnce(&mut EgressStatus)>(&mut self, f: F) {
        f(&mut self.status);
    }

    /// `ip link show dev <iface>` to see whether the tunnel interface exists.
    pub async fn interface_present(&self) -> bool {
        matches!(
            cmd::run("ip", &["link".into(), "show".into(), "dev".into(), self.iface.clone()]).await,
            Ok(out) if out.success
        )
    }

    /// Liveness probe: does the interface exist and does WireGuard report a
    /// configured peer? Interface presence alone is not health: a wg device
    /// can exist with a dead handshake (that is `Degraded`, which the kill
    /// switch treats as down).
    pub async fn probe(&mut self) -> Probe {
        let present = self.interface_present().await;
        if self.backend.supports_supervision() {
            // A supervised backend *is* the tunnel: it must still be running
            // and the interface it created must exist.
            let alive = self.child_alive();
            return Probe {
                present,
                healthy: present && alive,
            };
        }
        if !present {
            return Probe {
                present: false,
                healthy: false,
            };
        }
        match cmd::run("wg", &["show".into(), self.iface.clone()]).await {
            Ok(out) if out.success => {
                let has_peer = out.stdout.contains("peer:");
                if !has_peer {
                    tracing::debug!(target: "tsshd::egress", iface = %self.iface, "wg show returned no peers yet");
                }
                Probe {
                    present: true,
                    healthy: has_peer,
                }
            }
            // `wg show` ran but failed: a present interface without a
            // readable WireGuard device is not healthy.
            Ok(_) => Probe {
                present: true,
                healthy: false,
            },
            // Only when the `wg` binary itself cannot be spawned do we fall
            // back to interface presence as the sole signal.
            Err(_) => Probe {
                present: true,
                healthy: true,
            },
        }
    }

    /// Record a probe result and update the phase.
    pub fn record_probe(&mut self, present: bool, healthy: bool) -> TunnelPhase {
        let previous = self.status.phase;
        self.status.interface_present = present;
        if self.loaded_config.is_none() {
            self.status.phase = TunnelPhase::Stopped;
            return self.status.phase;
        }
        if healthy {
            self.status.consecutive_failures = 0;
            self.status.phase = TunnelPhase::Up;
            self.status.last_error = None;
        } else {
            self.status.consecutive_failures = self.status.consecutive_failures.saturating_add(1);
            self.status.phase = if present {
                TunnelPhase::Degraded
            } else {
                TunnelPhase::Down
            };
        }
        if previous != self.status.phase {
            tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", from = previous.as_str(), to = self.status.phase.as_str(), location = self.status.active_location.as_deref().unwrap_or(""), failures = self.status.consecutive_failures, "egress phase changed");
        }
        self.status.phase
    }

    /// Bring a location up (tearing down any previous one first).
    ///
    /// `wg-quick` names the kernel device after the config *filename*, so the
    /// selected config is first staged as `<iface>.conf`; the device is then
    /// always the interface name the daemon probes and the firewall matches.
    pub async fn up(&mut self, config_path: &Path, location_id: &str) -> anyhow::Result<()> {
        let _ = self.down().await;
        let previous = self.status.phase;
        self.status.phase = TunnelPhase::Starting;
        self.status.active_location = Some(location_id.to_string());
        let staged = match self.stage_config(config_path).await {
            Ok(path) => path,
            Err(error) => {
                self.status.phase = TunnelPhase::Down;
                self.status.last_error = Some(error.to_string());
                self.loaded_config = None;
                self.loaded_location = None;
                tracing::error!(target: "tsshd::egress", event = "state_change", component = "egress", from = "starting", to = "down", location = location_id, %error, "could not stage tunnel config");
                return Err(error);
            }
        };
        let (bin, args) = self.backend.up_cmd(&self.iface, &staged);
        tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", backend = self.backend.name(), from = previous.as_str(), to = "starting", location = location_id, bin = %bin, ?args, "bringing egress tunnel up");
        if self.backend.supports_supervision() {
            return self.up_supervised(staged, location_id, previous).await;
        }
        match cmd::run(&bin, &args).await {
            Ok(out) if out.success => {
                self.loaded_config = Some(staged);
                self.loaded_location = Some(location_id.to_string());
                self.status.interface_present = true;
                self.status.consecutive_failures = 0;
                self.status.phase = TunnelPhase::Up;
                self.status.last_error = None;
                if !self.wait_interface(Duration::from_secs(5)).await {
                    tracing::debug!(target: "tsshd::egress", iface = %self.iface, "tunnel interface did not appear within 5s of up");
                }
                tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", from = "starting", to = "up", location = location_id, "egress tunnel is up");
                Ok(())
            }
            Ok(out) => {
                self.status.phase = TunnelPhase::Down;
                self.status.last_error = Some(out.combined());
                self.loaded_config = None;
                self.loaded_location = None;
                // A failed `wg-quick up` can leave a half-configured link
                // behind; remove it so the next attempt starts clean.
                let _ = cmd::run(
                    "ip",
                    &[
                        "link".into(),
                        "delete".into(),
                        "dev".into(),
                        self.iface.clone(),
                    ],
                )
                .await;
                // The staged copy holds the private key and is only needed for
                // this attempt; do not leave it behind on failure.
                let _ = tokio::fs::remove_file(&staged).await;
                tracing::error!(target: "tsshd::egress", event = "state_change", component = "egress", from = "starting", to = "down", location = location_id, stderr = %out.combined(), "egress tunnel failed to come up");
                anyhow::bail!("{} up failed: {}", self.backend.name(), out.combined())
            }
            Err(error) => {
                self.status.phase = TunnelPhase::Down;
                self.status.last_error = Some(error.to_string());
                self.loaded_config = None;
                self.loaded_location = None;
                let _ = tokio::fs::remove_file(&staged).await;
                tracing::error!(target: "tsshd::egress", event = "state_change", component = "egress", from = "starting", to = "down", location = location_id, %error, "could not spawn tunnel up command");
                Err(anyhow::anyhow!(
                    "{0} up could not spawn: {1}",
                    self.backend.name(),
                    error
                ))
            }
        }
    }

    /// Start a supervised backend: the tunnel is a long-running child that
    /// `Egress` owns, so there is no command to wait on.
    async fn up_supervised(
        &mut self,
        staged: PathBuf,
        location_id: &str,
        previous: TunnelPhase,
    ) -> anyhow::Result<()> {
        let child = match self.backend.spawn_child(&self.iface, &staged) {
            Ok(child) => child,
            Err(error) => {
                self.status.phase = TunnelPhase::Down;
                self.status.last_error = Some(error.to_string());
                self.loaded_config = None;
                self.loaded_location = None;
                let _ = tokio::fs::remove_file(&staged).await;
                tracing::error!(target: "tsshd::egress", event = "state_change", component = "egress", from = "starting", to = "down", location = location_id, %error, "could not spawn supervised tunnel child");
                return Err(anyhow::anyhow!(
                    "{0} could not spawn: {1}",
                    self.backend.name(),
                    error
                ));
            }
        };
        let pid = child.id();
        self.child = Some(child);
        self.loaded_config = Some(staged);
        self.loaded_location = Some(location_id.to_string());
        self.status.interface_present = true;
        self.status.consecutive_failures = 0;
        self.status.phase = TunnelPhase::Up;
        self.status.last_error = None;
        tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", backend = self.backend.name(), pid, from = previous.as_str(), to = "up", location = location_id, "supervised egress tunnel child started");
        if !self.wait_interface(Duration::from_secs(5)).await {
            tracing::debug!(target: "tsshd::egress", iface = %self.iface, "tunnel interface did not appear within 5s of up");
        }
        Ok(())
    }

    /// Is the supervised child still running? Polls (and reaps) the child and
    /// drops the handle once it has exited.
    fn child_alive(&mut self) -> bool {
        let exited = match self.child.as_mut() {
            None => return false,
            Some(child) => match child.try_wait() {
                Ok(None) => false,
                Ok(Some(status)) => {
                    tracing::warn!(target: "tsshd::egress", code = status.code(), "supervised egress tunnel child exited");
                    true
                }
                Err(error) => {
                    tracing::warn!(target: "tsshd::egress", %error, "could not poll supervised egress tunnel child");
                    true
                }
            },
        };
        if exited {
            self.child = None;
        }
        !exited
    }

    /// Kill the supervised child, if any, and reap it.
    async fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            match child.kill().await {
                Ok(()) => {
                    tracing::info!(target: "tsshd::egress", pid, "killed supervised egress tunnel child")
                }
                Err(error) => {
                    tracing::warn!(target: "tsshd::egress", %error, pid, "could not kill supervised egress tunnel child")
                }
            }
            let _ = child.wait().await;
        }
    }

    /// Tear the tunnel down if it was loaded.
    pub async fn down(&mut self) -> anyhow::Result<()> {
        let supervised = self.backend.supports_supervision();
        if supervised {
            // A supervised tunnel is torn down by killing its child.
            self.kill_child().await;
        }
        let Some(config) = self.loaded_config.take() else {
            return Ok(());
        };
        let previous = self.loaded_location.take();
        if supervised {
            // `down_cmd` is empty for a supervised backend: teardown already
            // happened above. Keep the same state/file cleanup as wg-quick.
            tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", backend = self.backend.name(), from = "up", to = "down", location = previous.as_deref().unwrap_or(""), "bringing supervised egress tunnel down");
            self.status.phase = TunnelPhase::Stopped;
            self.status.interface_present = false;
            self.status.consecutive_failures = 0;
            let _ = tokio::fs::remove_file(&config).await;
            tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", from = "up", to = "stopped", "egress tunnel stopped");
            return Ok(());
        }
        let (bin, args) = self.backend.down_cmd(&self.iface, &config);
        tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", backend = self.backend.name(), from = "up", to = "down", location = previous.as_deref().unwrap_or(""), "bringing egress tunnel down");
        match cmd::run(&bin, &args).await {
            Ok(out) if out.success => {}
            Ok(out) => {
                tracing::warn!(target: "tsshd::egress", stderr = %out.combined(), "tunnel down command failed; forcing interface link delete");
                let _ = cmd::run(
                    "ip",
                    &[
                        "link".into(),
                        "delete".into(),
                        "dev".into(),
                        self.iface.clone(),
                    ],
                )
                .await;
            }
            Err(error) => {
                tracing::warn!(target: "tsshd::egress", %error, "could not spawn tunnel down command");
            }
        }
        self.status.phase = TunnelPhase::Stopped;
        self.status.interface_present = false;
        self.status.consecutive_failures = 0;
        // The staged copy holds the private key; it is no longer needed.
        let _ = tokio::fs::remove_file(&config).await;
        tracing::info!(target: "tsshd::egress", event = "state_change", component = "egress", from = "up", to = "stopped", "egress tunnel stopped");
        Ok(())
    }

    /// Copy `config_path` to `<stage_dir>/<iface>.conf` so `wg-quick` creates a
    /// device named exactly `iface`: it takes the interface name from the file
    /// name, and any `[Interface] Name =` key is rejected by `wg setconf`.
    async fn stage_config(&self, config_path: &Path) -> anyhow::Result<PathBuf> {
        let content = tokio::fs::read(config_path)
            .await
            .with_context(|| format!("read tunnel config {}", config_path.display()))?;
        tokio::fs::create_dir_all(&self.stage_dir)
            .await
            .with_context(|| format!("create {}", self.stage_dir.display()))?;
        let staged = self.stage_dir.join(format!("{}.conf", self.iface));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // The staged config contains the private key; keep it owner-only.
            std::fs::set_permissions(&self.stage_dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("chmod 700 {}", self.stage_dir.display()))?;
            tokio::fs::write(&staged, &content)
                .await
                .with_context(|| format!("write {}", staged.display()))?;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("chmod 600 {}", staged.display()))?;
        }
        #[cfg(not(unix))]
        {
            tokio::fs::write(&staged, &content)
                .await
                .with_context(|| format!("write {}", staged.display()))?;
        }
        tracing::info!(target: "tsshd::egress", source = %config_path.display(), staged = %staged.display(), "staged tunnel config under the egress interface name");
        Ok(staged)
    }

    /// Stop the tunnel only if its backend was ever loaded.
    pub fn is_loaded(&self) -> bool {
        self.loaded_config.is_some()
    }

    /// Load cached locations from `configs/*.conf`.
    pub async fn discover_locations(dir: &std::path::Path) -> Vec<Location> {
        let mut out = Vec::new();
        let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
            return out;
        };
        let mut paths = Vec::new();
        while let Ok(Some(entry)) = rd.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("conf") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            let content = match tokio::fs::read_to_string(&path).await {
                Ok(c) => c,
                Err(error) => {
                    tracing::warn!(target: "tsshd::egress", %error, path = %path.display(), "could not read location config");
                    continue;
                }
            };
            let name = content
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("# Name:")
                        .map(|s| s.trim().to_string())
                })
                .or_else(|| {
                    content.lines().find_map(|l| {
                        l.trim()
                            .strip_prefix("# Name =")
                            .map(|s| s.trim().to_string())
                    })
                })
                .unwrap_or_else(|| id.clone());
            let country = content
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("# Country:")
                        .map(|s| s.trim().to_string())
                })
                .filter(|s| !s.is_empty());
            out.push(Location {
                id,
                name,
                country,
                config: content,
            });
        }
        out
    }

    /// Wait briefly for the interface to appear after `up`.
    pub async fn wait_interface(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.interface_present().await {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wg_quick_backend_is_not_supervised() {
        let backend = WgQuickBackend {
            wg_quick_bin: "wg-quick".into(),
        };
        assert_eq!(backend.name(), "wg-quick");
        assert!(!backend.supports_supervision());
        assert_eq!(
            backend.up_cmd("wg0", Path::new("/tmp/wg0.conf")),
            (
                "wg-quick".to_string(),
                vec!["up".to_string(), "/tmp/wg0.conf".to_string()]
            )
        );
        assert_eq!(
            backend.down_cmd("wg0", Path::new("/tmp/wg0.conf")),
            (
                "wg-quick".to_string(),
                vec!["down".to_string(), "/tmp/wg0.conf".to_string()]
            )
        );
        match backend.spawn_child("wg0", Path::new("/tmp/wg0.conf")) {
            Ok(_) => panic!("wg-quick must not spawn a supervised child"),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::Unsupported),
        }
    }

    #[test]
    fn dausos_backend_is_supervised_and_builds_its_arguments() {
        let backend = DausosBackend {
            bin: "/usr/local/bin/dausos-cli".into(),
            options: PathBuf::from("/etc/dausos/options.json"),
            auth: PathBuf::from("/etc/dausos/auth.json"),
        };
        assert_eq!(backend.name(), "dausos");
        assert!(backend.supports_supervision());
        assert_eq!(
            backend.up_cmd("dausos", Path::new("/tmp/dausos.conf")),
            (
                "/usr/local/bin/dausos-cli".to_string(),
                vec![
                    "-options".to_string(),
                    "/etc/dausos/options.json".to_string(),
                    "-auth".to_string(),
                    "/etc/dausos/auth.json".to_string(),
                ]
            )
        );
        // Teardown is the child kill, not a command.
        assert_eq!(
            backend.down_cmd("dausos", Path::new("/tmp/dausos.conf")),
            (String::new(), Vec::new())
        );
    }

    // Spawns /bin/true, which only exists on unix-like systems; the daemon
    // target is Linux, so the test is gated accordingly.
    #[cfg(unix)]
    #[tokio::test]
    async fn dausos_spawn_child_runs_the_binary_with_piped_stdin() {
        let backend = DausosBackend {
            bin: "/bin/true".into(),
            options: PathBuf::from("/etc/dausos/options.json"),
            auth: PathBuf::from("/etc/dausos/auth.json"),
        };
        let mut child = backend
            .spawn_child("dausos", Path::new("/tmp/dausos.conf"))
            .expect("spawn /bin/true");
        assert!(child.stdin.is_some(), "stdin must be piped");
        let status = child.wait().await.expect("wait for /bin/true");
        assert!(status.success());
    }

    #[test]
    fn dausos_server_is_read_from_the_options_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("options.json");
        std::fs::write(
            &path,
            r#"{"server_hostname":"hk-hkg.prod.surfshark.com","server_port":17000,"dns":["1.1.1.1"]}"#,
        )
        .expect("write options");
        assert_eq!(
            read_dausos_server(&path).as_deref(),
            Some("hk-hkg.prod.surfshark.com:17000")
        );
        assert_eq!(read_dausos_server(&dir.path().join("missing.json")), None);
        std::fs::write(&path, "{not json").expect("write garbage");
        assert_eq!(read_dausos_server(&path), None);
    }

    #[test]
    fn dausos_hostname_validation_rejects_urls_and_ports() {
        assert!(valid_dausos_hostname("hk-hkg.prod.surfshark.com"));
        assert!(valid_dausos_hostname("a-b.c"));
        assert!(!valid_dausos_hostname(""));
        assert!(!valid_dausos_hostname("https://host"));
        assert!(!valid_dausos_hostname("host:17000"));
        assert!(!valid_dausos_hostname("host/path"));
        assert!(!valid_dausos_hostname("has space"));
        assert!(!valid_dausos_hostname("user@host"));
        assert!(!valid_dausos_hostname(".leading"));
        assert!(!valid_dausos_hostname("trailing."));
        assert!(!valid_dausos_hostname(&"x".repeat(254)));
    }

    #[test]
    fn dausos_options_patch_preserves_every_other_field() {
        let doc = serde_json::json!({
            "server_hostname": "hk-hkg.prod.surfshark.com",
            "server_port": 17000,
            "alpn": ["dausos-pq/1"],
            "dns": ["1.1.1.1", "1.0.0.1"],
            "tun_name": "wg0",
            "firewall": false,
        });
        let patched =
            patch_dausos_options(&doc, "nl-ams.prod.surfshark.com", 17001).expect("patch");
        assert_eq!(
            patched["server_hostname"].as_str(),
            Some("nl-ams.prod.surfshark.com")
        );
        assert_eq!(patched["server_port"].as_u64(), Some(17001));
        // Everything else survives untouched.
        assert_eq!(patched["alpn"], doc["alpn"]);
        assert_eq!(patched["dns"], doc["dns"]);
        assert_eq!(patched["tun_name"], doc["tun_name"]);
        assert_eq!(patched["firewall"], doc["firewall"]);
        // Input document is not mutated.
        assert_eq!(
            doc["server_hostname"],
            serde_json::json!("hk-hkg.prod.surfshark.com")
        );
    }

    #[test]
    fn dausos_options_patch_rejects_bad_input() {
        let doc = serde_json::json!({"server_hostname": "h", "server_port": 1});
        assert!(patch_dausos_options(&doc, "", 17000).is_err());
        assert!(patch_dausos_options(&doc, "host:17000", 17000).is_err());
        assert!(patch_dausos_options(&doc, "host", 0).is_err());
        assert!(patch_dausos_options(&serde_json::json!([1, 2]), "host", 17000).is_err());
    }
}
