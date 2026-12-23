//! The control daemon: owns state, coordinates children, firewall and watchdog.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::Mutex;
use tsshd_core::firewall::ForwardMode;
use tsshd_core::{
    Config, EgressMode, Location, PersistedState, StateStore, TunnelPhase, Watchdog,
    WatchdogAction, WatchdogConfig,
};

use crate::egress::{
    patch_dausos_options, read_dausos_server, DausosBackend, Egress, TunnelBackend, WgQuickBackend,
};
use crate::firewall::{forward_mode, Firewall};
use crate::pihole::PiholeClient;
use crate::tailscale::Tailscale;

/// Mutable core protected by one async mutex so transitions are serialized.
pub struct Core {
    pub state: PersistedState,
    pub watchdog: Watchdog,
    pub egress: Egress,
    pub locations: Vec<Location>,
    pub firewall_mode: ForwardMode,
}

/// Shared daemon handle cloned into background tasks and the HTTP server.
pub struct Daemon {
    pub cfg: Config,
    pub store: StateStore,
    pub firewall: Firewall,
    pub core: Mutex<Core>,
    pub tailscale: Mutex<Tailscale>,
    /// Read-only Pi-hole v6 API client for the web UI panel (cached).
    pub pihole: PiholeClient,
    pub started_at: u64,
    pub bind_ip: Mutex<Option<Ipv4Addr>>,
    pub shutting_down: AtomicBool,
    pub health_ticks: AtomicU64,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Daemon {
    /// Build the daemon from configuration: load state and cached locations.
    pub async fn new(cfg: Config) -> anyhow::Result<Arc<Daemon>> {
        std::fs::create_dir_all(&cfg.data_dir)?;
        std::fs::create_dir_all(cfg.configs_dir())?;
        let store = StateStore::new(cfg.state_path());
        let mut state = store.load()?;
        let locations = Egress::discover_locations(&cfg.configs_dir()).await;
        let ids: Vec<String> = locations.iter().map(|l| l.id.clone()).collect();
        state.set_locations(ids);
        if state.updated_at == 0 {
            state.updated_at = now_unix();
        }
        store.save(&state)?;
        tracing::info!(
            target: "tsshd::daemon",
            event = "state_change",
            data_dir = %cfg.data_dir.display(),
            locations = state.locations.len(),
            egress = state.egress.as_str(),
            active_location = state.active_location().unwrap_or(""),
            kill_switch = cfg.kill_switch,
            failover = cfg.failover,
            "state loaded"
        );
        let firewall = Firewall::new(
            cfg.tailnet_iface.clone(),
            cfg.egress_iface.clone(),
            cfg.upstream_iface.clone(),
        );
        let ts_hostname = cfg.ts_hostname.clone();
        let tailscale_daemon =
            std::env::var("TAILSCALED_BIN").unwrap_or_else(|_| "tailscaled".into());
        let tailscale = Tailscale::new(
            tailscale_daemon,
            cfg.tailscale_bin.clone(),
            cfg.tailnet_iface.clone(),
            ts_hostname,
            cfg.ts_authkey.clone(),
        );
        let backup_count = locations.len().max(1);
        let watchdog = Watchdog::new(WatchdogConfig {
            failover_after_ms: cfg.failover_after.saturating_mul(1000),
            restart_cooldown_ms: 60_000,
            backup_count,
        });
        let backend: Box<dyn TunnelBackend> = match cfg.tunnel_backend.as_str() {
            "dausos" => Box::new(DausosBackend {
                bin: cfg.dausos_bin.clone(),
                options: cfg.dausos_options.clone(),
                auth: cfg.dausos_auth.clone(),
            }),
            _ => Box::new(WgQuickBackend {
                wg_quick_bin: cfg.wg_quick_bin.clone(),
            }),
        };
        tracing::info!(target: "tsshd::daemon", backend = backend.name(), "egress tunnel backend selected");
        let egress = Egress::new(cfg.egress_iface.clone(), cfg.data_dir.join("run"), backend);
        let core = Core {
            state,
            watchdog,
            egress,
            locations,
            firewall_mode: ForwardMode::Off,
        };
        Ok(Arc::new(Daemon {
            cfg,
            store,
            firewall,
            core: Mutex::new(core),
            tailscale: Mutex::new(tailscale),
            pihole: PiholeClient::default(),
            started_at: now_unix(),
            bind_ip: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
            health_ticks: AtomicU64::new(0),
        }))
    }

    fn path_for(cfg: &Config, id: &str) -> PathBuf {
        cfg.configs_dir().join(format!("{id}.conf"))
    }

    /// Recompute and apply the firewall for the current state/tunnel phase.
    /// Returns the applied mode.
    pub async fn reconcile_firewall(self: &Arc<Self>) -> ForwardMode {
        let mut core = self.core.lock().await;
        let tunnel_up = core.egress.status().phase.is_usable();
        let mode = forward_mode(
            core.state.egress == EgressMode::On,
            tunnel_up,
            self.cfg.kill_switch,
        );
        let mut changed = false;
        if mode != core.firewall_mode {
            changed = true;
            tracing::info!(target: "tsshd::daemon", event = "state_change", from = core.firewall_mode.as_str(), to = mode.as_str(), egress = core.state.egress.as_str(), tunnel_up, kill_switch = self.cfg.kill_switch, "firewall mode transition");
            core.firewall_mode = mode;
        }
        let bypass = mode == ForwardMode::Bypass;
        if core.state.bypass_warning != bypass {
            core.state.bypass_warning = bypass;
            changed = true;
        }
        // Always reapply on a transition; otherwise reapply is cheap as well and
        // heals out-of-band flushes, so apply every tick.
        match self.firewall.apply(mode).await {
            Ok(()) => {}
            Err(error) => {
                tracing::error!(target: "tsshd::daemon", %error, mode = mode.as_str(), "failed to apply firewall rules");
            }
        }
        if changed {
            self.persist_locked(&mut core);
        }
        mode
    }

    fn persist_locked(&self, core: &mut Core) {
        core.state.updated_at = now_unix();
        if let Err(error) = self.store.save(&core.state) {
            tracing::error!(target: "tsshd::daemon", %error, "failed to persist state");
        }
    }

    /// Bring the egress tunnel up using the current selection (no-op when off).
    pub async fn bring_egress_up_locked(
        core: &mut Core,
        cfg: &Config,
        prefer_index: Option<usize>,
    ) -> anyhow::Result<()> {
        if core.locations.is_empty() {
            anyhow::bail!(
                "no location configs available in {}",
                cfg.configs_dir().display()
            );
        }
        let index = match prefer_index {
            Some(i) => i % core.locations.len(),
            None => core
                .state
                .active_location()
                .and_then(|id| core.locations.iter().position(|l| l.id == id))
                .unwrap_or(0),
        };
        let location = core.locations[index].clone();
        let path = Daemon::path_for(cfg, &location.id);
        core.state.location = Some(location.id.clone());
        match core.egress.up(&path, &location.id).await {
            Ok(()) => Ok(()),
            Err(error) => {
                tracing::error!(target: "tsshd::daemon", %error, location = %location.id, "egress up failed");
                Err(error)
            }
        }
    }

    /// One watchdog/health tick. Called every `HEALTH_INTERVAL` seconds.
    pub async fn health_tick(self: &Arc<Self>) {
        let tick_no = self.health_ticks.fetch_add(1, Ordering::Relaxed) + 1;
        let probed = {
            let mut core = self.core.lock().await;
            if core.egress.is_loaded() {
                Some(core.egress.probe().await)
            } else {
                None
            }
        };
        {
            let mut core = self.core.lock().await;
            let egress_on = core.state.egress == EgressMode::On;
            let phase = match probed {
                Some(probe) => core.egress.record_probe(probe.present, probe.healthy),
                None => {
                    core.egress.record_probe(false, false);
                    TunnelPhase::Stopped
                }
            };
            let unhealthy = matches!(probed, Some(probe) if !probe.healthy);
            // Keep the watchdog's rotation cursor aligned with the location
            // that is actually active so the next failover picks the neighbour
            // of what is running, not of a stale index.
            let active_index = core
                .state
                .active_location()
                .and_then(|id| core.locations.iter().position(|l| l.id == id))
                .unwrap_or(0);
            let location_count = core.locations.len();
            core.watchdog
                .set_current_index(active_index, location_count);
            let action = if unhealthy && egress_on && phase != TunnelPhase::Stopped {
                core.watchdog.observe(false, now_ms())
            } else {
                core.watchdog.observe(true, now_ms());
                WatchdogAction::None
            };
            if tick_no.is_multiple_of(30) || unhealthy {
                tracing::debug!(target: "tsshd::daemon", tick = tick_no, phase = phase.as_str(), unhealthy, action = ?action, "health tick");
            }
            if let WatchdogAction::Restart {
                next_index,
                unhealthy_for_ms,
            } = action
            {
                if self.cfg.failover {
                    tracing::warn!(target: "tsshd::daemon", event = "state_change", component = "watchdog", unhealthy_for_ms, next_index, "egress unhealthy past failover threshold; restarting tunnel");
                    let location = core
                        .locations
                        .get(next_index % core.locations.len().max(1))
                        .cloned();
                    if let Some(loc) = location {
                        let path = Daemon::path_for(&self.cfg, &loc.id);
                        // Persist the rotated location before attempting
                        // the restart so a crash mid-failover resumes on
                        // the backup rather than the dead primary.
                        core.state.location = Some(loc.id.clone());
                        self.persist_locked(&mut core);
                        match core.egress.up(&path, &loc.id).await {
                            Ok(()) => {
                                core.egress
                                    .set_status(|s| s.restarts = s.restarts.saturating_add(1));
                                tracing::info!(target: "tsshd::daemon", event = "state_change", component = "egress", to = "up", location = %loc.id, restart = core.egress.status().restarts, "failover restart completed");
                            }
                            Err(error) => {
                                tracing::error!(target: "tsshd::daemon", %error, location = %loc.id, "failover restart failed");
                            }
                        }
                        self.persist_locked(&mut core);
                    }
                } else {
                    tracing::warn!(target: "tsshd::daemon", unhealthy_for_ms, "egress unhealthy past threshold but FAILOVER=false; not restarting");
                }
            }
        }
        self.reconcile_firewall().await;
    }

    /// Status snapshot serialized by the HTTP API.
    pub async fn snapshot(self: &Arc<Self>) -> StatusSnapshot {
        let core = self.core.lock().await;
        let ts = self.tailscale.lock().await.status().clone();
        let bind_ip = *self.bind_ip.lock().await;
        let egress_on = core.state.egress == EgressMode::On;
        let phase = core.egress.status().phase;
        let mode = core.firewall_mode;
        let mut warnings = Vec::new();
        if mode == ForwardMode::Bypass {
            let why = if egress_on {
                "egress tunnel is down and KILL_SWITCH is off"
            } else {
                "egress is toggled off and KILL_SWITCH is off"
            };
            warnings.push(format!(
                "BYPASS ACTIVE: {why}; exit-node clients use the upstream internet connection"
            ));
            if egress_on && !self.cfg.failover {
                warnings.push(
                    "FAILOVER is disabled; the tunnel will not be restarted automatically".into(),
                );
            }
        } else if mode == ForwardMode::Blocked {
            let why = if egress_on {
                "egress tunnel is down"
            } else {
                "egress is toggled off"
            };
            warnings.push(format!(
                "KILL SWITCH ARMED: {why}; exit-node clients have no internet access"
            ));
        }
        if ts.tailnet_ip.is_none() {
            warnings.push("tailscale is not authenticated yet".into());
        }
        if core.locations.is_empty() {
            warnings.push(format!(
                "no WireGuard location configs found in {}",
                self.cfg.configs_dir().display()
            ));
        }
        let locations: Vec<LocationView> = core
            .locations
            .iter()
            .map(|l| LocationView {
                id: l.id.clone(),
                name: l.name.clone(),
                country: l.country.clone(),
                active: core.state.location.as_deref() == Some(l.id.as_str()),
            })
            .collect();
        StatusSnapshot {
            ok: true,
            version: env!("CARGO_PKG_VERSION"),
            uptime_seconds: now_unix().saturating_sub(self.started_at),
            egress: core.state.egress.as_str(),
            egress_enabled: egress_on,
            tunnel: TunnelView {
                phase: phase.as_str(),
                backend: core.egress.backend.name().to_string(),
                interface: self.cfg.egress_iface.clone(),
                active_location: core.egress.status().active_location.clone(),
                consecutive_failures: core.egress.status().consecutive_failures,
                restarts: core.egress.status().restarts,
                last_error: core.egress.status().last_error.clone(),
            },
            tailscale: TailscaleView {
                phase: ts.phase.clone(),
                hostname: ts.hostname.clone(),
                tailnet_ip: ts.tailnet_ip.map(|ip| ip.to_string()),
                advertise_exit_node: ts.advertise_exit_node,
                last_error: ts.last_error.clone(),
            },
            kill_switch: self.cfg.kill_switch,
            failover: FailoverView {
                enabled: self.cfg.failover,
                threshold_seconds: self.cfg.failover_after,
                health_interval_seconds: self.cfg.health_interval,
                unhealthy_for_ms: core
                    .watchdog
                    .state()
                    .unhealthy_since_ms
                    .map(|since| now_ms().saturating_sub(since)),
                restart_count: core.watchdog.state().restart_count,
                last_restart_ms: core.watchdog.state().last_restart_ms,
            },
            firewall: FirewallView {
                mode: mode.as_str(),
                tailnet_interface: self.cfg.tailnet_iface.clone(),
                egress_interface: self.cfg.egress_iface.clone(),
                upstream_interface: self.cfg.upstream_iface.clone(),
            },
            locations,
            active_location: core.state.location.clone(),
            dausos_server: if self.cfg.tunnel_backend == "dausos" {
                read_dausos_server(&self.cfg.dausos_options)
            } else {
                None
            },
            bypass_warning: core.state.bypass_warning,
            warnings,
            status_bind: bind_ip.map(|ip| format!("{ip}:{}", self.cfg.status_port)),
            state_file: self.store.path().display().to_string(),
            updated_at: core.state.updated_at,
        }
    }

    /// Toggle egress on/off, start/stop the tunnel and reapply firewall.
    pub async fn toggle_egress(self: &Arc<Self>) -> StatusSnapshot {
        let mode = {
            let mut core = self.core.lock().await;
            let new_mode = core.state.toggle_egress();
            tracing::info!(target: "tsshd::daemon", event = "state_change", component = "egress", from = new_mode.toggled().as_str(), to = new_mode.as_str(), "egress toggled");
            core.watchdog.reset();
            self.persist_locked(&mut core);
            new_mode
        };
        self.apply_egress_mode(mode).await;
        self.snapshot().await
    }

    /// Explicitly set egress on or off.
    pub async fn set_egress(self: &Arc<Self>, mode: EgressMode) -> StatusSnapshot {
        {
            let mut core = self.core.lock().await;
            let previous = core.state.egress;
            core.state.set_egress(mode);
            if previous != mode {
                tracing::info!(target: "tsshd::daemon", event = "state_change", component = "egress", from = previous.as_str(), to = mode.as_str(), "egress mode set");
                core.watchdog.reset();
            }
            self.persist_locked(&mut core);
        }
        self.apply_egress_mode(mode).await;
        self.snapshot().await
    }

    async fn apply_egress_mode(self: &Arc<Self>, mode: EgressMode) {
        let mut core = self.core.lock().await;
        match mode {
            EgressMode::On => {
                match Daemon::bring_egress_up_locked(&mut core, &self.cfg, None).await {
                    Ok(()) => {
                        core.watchdog.note_manual_restart(now_ms());
                    }
                    Err(error) => {
                        core.egress
                            .set_status(|s| s.last_error = Some(error.to_string()));
                    }
                }
            }
            EgressMode::Off => {
                if let Err(error) = core.egress.down().await {
                    tracing::warn!(target: "tsshd::daemon", %error, "egress down failed");
                }
            }
        }
        drop(core);
        self.reconcile_firewall().await;
    }

    /// Switch the active location. Restarts the tunnel immediately if egress is on.
    pub async fn select_location(self: &Arc<Self>, id: &str) -> Result<StatusSnapshot, String> {
        let mut core = self.core.lock().await;
        core.state.select_location(id).map_err(|e| e.to_string())?;
        tracing::info!(target: "tsshd::daemon", event = "state_change", component = "location", to = id, "location selected");
        self.persist_locked(&mut core);
        if core.state.egress == EgressMode::On {
            let path = Daemon::path_for(&self.cfg, id);
            match core.egress.up(&path, id).await {
                Ok(()) => {
                    core.egress
                        .set_status(|s| s.restarts = s.restarts.saturating_add(1));
                }
                Err(error) => {
                    tracing::error!(target: "tsshd::daemon", %error, location = id, "switching location failed");
                    core.egress
                        .set_status(|s| s.last_error = Some(error.to_string()));
                }
            }
            core.watchdog.note_manual_restart(now_ms());
            self.persist_locked(&mut core);
        }
        drop(core);
        self.reconcile_firewall().await;
        Ok(self.snapshot().await)
    }

    /// Manual egress restart with the active location.
    pub async fn restart_egress(self: &Arc<Self>) -> StatusSnapshot {
        {
            let mut core = self.core.lock().await;
            if core.state.egress == EgressMode::On {
                tracing::info!(target: "tsshd::daemon", event = "state_change", component = "egress", to = "restarting", "manual egress restart requested");
                core.watchdog.note_manual_restart(now_ms());
                if let Err(error) = Daemon::bring_egress_up_locked(&mut core, &self.cfg, None).await
                {
                    core.egress
                        .set_status(|s| s.last_error = Some(error.to_string()));
                } else {
                    core.egress
                        .set_status(|s| s.restarts = s.restarts.saturating_add(1));
                }
                self.persist_locked(&mut core);
            }
        }
        self.reconcile_firewall().await;
        self.snapshot().await
    }

    /// Cached read-only Pi-hole summary for the web UI panel.
    pub async fn pihole_summary(&self) -> serde_json::Value {
        self.pihole.summary().await
    }

    /// Point the dausos backend at a different Surfshark server.
    ///
    /// Rewrites `server_hostname`/`server_port` in the options file (every
    /// other field is preserved) and, when the backend is dausos and egress
    /// is on, restarts the supervised tunnel so the new server takes effect.
    /// The wg-quick backend is untouched by this and keeps using its location
    /// configs.
    pub async fn set_dausos_server(
        self: &Arc<Self>,
        hostname: &str,
        port: u16,
    ) -> Result<StatusSnapshot, String> {
        let options_path = self.cfg.dausos_options.clone();
        let text = std::fs::read_to_string(&options_path)
            .map_err(|e| format!("cannot read {}: {e}", options_path.display()))?;
        let doc: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("{} is not valid JSON: {e}", options_path.display()))?;
        let patched = patch_dausos_options(&doc, hostname, port)?;
        let serialized = serde_json::to_string_pretty(&patched)
            .map_err(|e| format!("cannot serialize options: {e}"))?;
        std::fs::write(&options_path, format!("{serialized}\n"))
            .map_err(|e| format!("cannot write {}: {e}", options_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // The options file sits beside the dausos auth file; keep it
            // owner-only like the rest of /etc/dausos.
            let _ = std::fs::set_permissions(&options_path, std::fs::Permissions::from_mode(0o600));
        }
        tracing::info!(target: "tsshd::daemon", event = "state_change", component = "dausos", server = %format!("{hostname}:{port}"), "dausos server updated");

        // Restart the supervised tunnel only when this backend is actually
        // dausos and egress is on; otherwise the file change simply applies
        // at the next up/restart.
        {
            let mut core = self.core.lock().await;
            let restartable = core.egress.backend.name() == "dausos"
                && core.state.egress == EgressMode::On
                && !core.locations.is_empty();
            if restartable {
                tracing::info!(target: "tsshd::daemon", event = "state_change", component = "egress", to = "restarting", "restarting dausos tunnel for new server");
                core.watchdog.note_manual_restart(now_ms());
                if let Err(error) = Daemon::bring_egress_up_locked(&mut core, &self.cfg, None).await
                {
                    core.egress
                        .set_status(|s| s.last_error = Some(error.to_string()));
                } else {
                    core.egress
                        .set_status(|s| s.restarts = s.restarts.saturating_add(1));
                }
                self.persist_locked(&mut core);
            } else if core.egress.backend.name() == "dausos" && core.state.egress == EgressMode::On
            {
                tracing::warn!(target: "tsshd::daemon", "dausos server updated but the tunnel was not restarted: no location configs available");
            }
        }
        self.reconcile_firewall().await;
        Ok(self.snapshot().await)
    }

    /// Re-scan the configs directory for new/removed location files.
    pub async fn refresh_locations(self: &Arc<Self>) -> StatusSnapshot {
        let locations = Egress::discover_locations(&self.cfg.configs_dir()).await;
        {
            let mut core = self.core.lock().await;
            let ids: Vec<String> = locations.iter().map(|l| l.id.clone()).collect();
            core.locations = locations;
            core.state.set_locations(ids);
            let backup_count = core.locations.len().max(1);
            let threshold = self.cfg.failover_after.saturating_mul(1000);
            core.watchdog = Watchdog::new(WatchdogConfig {
                failover_after_ms: threshold,
                restart_cooldown_ms: 60_000,
                backup_count,
            });
            tracing::info!(target: "tsshd::daemon", event = "state_change", component = "locations", count = core.locations.len(), "locations refreshed");
            self.persist_locked(&mut core);
        }
        self.snapshot().await
    }

    /// Wait until `tailscale ip -4` yields an address, ticking the child.
    pub async fn wait_for_tailnet_ip(self: &Arc<Self>, timeout: Duration) -> Option<Ipv4Addr> {
        let mut ts = self.tailscale.lock().await;
        ts.wait_for_ip(timeout).await
    }

    /// Drive the tailscale child (respawn + up + discovery) every 2 seconds.
    pub async fn tailscale_loop(self: &Arc<Self>) {
        loop {
            if self.shutting_down.load(Ordering::Relaxed) {
                break;
            }
            {
                let mut ts = self.tailscale.lock().await;
                ts.tick().await;
                let ip = ts.status().tailnet_ip;
                if ip.is_some() {
                    let mut bind = self.bind_ip.lock().await;
                    if bind.is_none() {
                        *bind = ip;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// Graceful shutdown: firewall teardown, egress down, tailscale stop.
    pub async fn shutdown(self: &Arc<Self>) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        tracing::info!(target: "tsshd::daemon", event = "state_change", to = "shutting_down", "shutdown requested");
        {
            let mut core = self.core.lock().await;
            let _ = core.egress.down().await;
        }
        if let Err(error) = self.firewall.teardown().await {
            tracing::warn!(target: "tsshd::daemon", %error, "firewall teardown failed");
        }
        self.tailscale.lock().await.shutdown().await;
        tracing::info!(target: "tsshd::daemon", event = "state_change", to = "stopped", "tsshd stopped");
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusSnapshot {
    pub ok: bool,
    pub version: &'static str,
    pub uptime_seconds: u64,
    pub egress: &'static str,
    pub egress_enabled: bool,
    pub tunnel: TunnelView,
    pub tailscale: TailscaleView,
    pub kill_switch: bool,
    pub failover: FailoverView,
    pub firewall: FirewallView,
    pub locations: Vec<LocationView>,
    pub active_location: Option<String>,
    /// Current dausos server (`"host:port"`), only when `TUNNEL_BACKEND=dausos`.
    pub dausos_server: Option<String>,
    pub bypass_warning: bool,
    pub warnings: Vec<String>,
    pub status_bind: Option<String>,
    pub state_file: String,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TunnelView {
    pub phase: &'static str,
    /// Selected `TUNNEL_BACKEND` implementation (`wg-quick` or `dausos`).
    pub backend: String,
    pub interface: String,
    pub active_location: Option<String>,
    pub consecutive_failures: u32,
    pub restarts: u32,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TailscaleView {
    pub phase: String,
    pub hostname: String,
    pub tailnet_ip: Option<String>,
    pub advertise_exit_node: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailoverView {
    pub enabled: bool,
    pub threshold_seconds: u64,
    pub health_interval_seconds: u64,
    pub unhealthy_for_ms: Option<u64>,
    pub restart_count: u32,
    pub last_restart_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FirewallView {
    pub mode: &'static str,
    pub tailnet_interface: String,
    pub egress_interface: String,
    pub upstream_interface: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocationView {
    pub id: String,
    pub name: String,
    pub country: Option<String>,
    pub active: bool,
}
