//! Egress tunnel supervisor: `wg-quick up/down` with health probing.
//!
//! `wg-quick` takes the kernel interface name from the config *file name*
//! (and `wg setconf` rejects a `Name =` key), so a location is never handed to
//! `wg-quick` directly: [`Egress::up`] stages it as `<EGRESS_IFACE>.conf` and
//! the resulting device is always exactly `EGRESS_IFACE`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use tsshd_core::{Location, TunnelPhase};

use crate::cmd;

/// How the tunnel is brought up/down. WireGuard via `wg-quick` in v1.
pub trait TunnelBackend: Send + Sync {
    fn up_cmd(&self, iface: &str, config: &Path) -> (String, Vec<String>);
    fn down_cmd(&self, iface: &str, config: &Path) -> (String, Vec<String>);
    fn name(&self) -> &'static str;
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
    pub async fn probe(&self) -> Probe {
        let present = self.interface_present().await;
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

    /// Tear the tunnel down if it was loaded.
    pub async fn down(&mut self) -> anyhow::Result<()> {
        let Some(config) = self.loaded_config.take() else {
            return Ok(());
        };
        let previous = self.loaded_location.take();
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
