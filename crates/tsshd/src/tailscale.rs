//! `tailscaled` child supervisor and `tailscale` CLI helpers.

use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::process::{Child, Command};

use crate::cmd;

/// Runtime view of the tailnet side.
#[derive(Debug, Clone, Default)]
pub struct TailscaleStatus {
    pub phase: String,
    pub pid: Option<u32>,
    pub tailnet_ip: Option<Ipv4Addr>,
    pub advertise_exit_node: bool,
    pub hostname: String,
    pub last_error: Option<String>,
}

/// Supervises the `tailscaled` child and advertises this host as an exit node.
pub struct Tailscale {
    daemon_bin: String,
    cli_bin: String,
    iface: String,
    hostname: String,
    authkey: Option<String>,
    child: Option<Child>,
    status: TailscaleStatus,
    up_issued: bool,
}

impl Tailscale {
    pub fn new(
        daemon_bin: impl Into<String>,
        cli_bin: impl Into<String>,
        iface: impl Into<String>,
        hostname: impl Into<String>,
        authkey: Option<String>,
    ) -> Self {
        let hostname = hostname.into();
        Tailscale {
            daemon_bin: daemon_bin.into(),
            cli_bin: cli_bin.into(),
            iface: iface.into(),
            hostname: hostname.clone(),
            authkey,
            child: None,
            status: TailscaleStatus {
                phase: "stopped".into(),
                hostname,
                ..Default::default()
            },
            up_issued: false,
        }
    }

    pub fn status(&self) -> &TailscaleStatus {
        &self.status
    }

    /// Discover the tailnet IPv4 address via `tailscale ip -4`.
    pub async fn discover_ip(&self) -> Option<Ipv4Addr> {
        let out = cmd::run(&self.cli_bin, &["ip".into(), "-4".into()])
            .await
            .ok()?;
        if !out.success {
            return None;
        }
        out.stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .find_map(|l| l.parse::<Ipv4Addr>().ok())
    }

    /// Ensure the child process is running; (re)spawn it when needed.
    pub async fn ensure_running(&mut self) {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(exit)) => {
                    tracing::warn!(target: "tsshd::tailscale", status = ?exit.code(), "tailscaled exited; will respawn");
                    self.child = None;
                    self.status.pid = None;
                    self.status.phase = "down".into();
                    self.up_issued = false;
                }
                Ok(None) => return,
                Err(error) => {
                    tracing::warn!(target: "tsshd::tailscale", %error, "could not poll tailscaled child");
                }
            }
        }
        let mut command = Command::new(&self.daemon_bin);
        command.arg(format!("--tun={}", self.iface));
        command.kill_on_drop(true);
        match command.spawn() {
            Ok(child) => {
                let pid = child.id();
                tracing::info!(target: "tsshd::tailscale", event = "state_change", component = "tailscaled", from = %self.status.phase, to = "starting", pid, "spawned tailscaled child");
                self.child = Some(child);
                self.status.pid = pid;
                self.status.phase = "starting".into();
                self.status.last_error = None;
                self.up_issued = false;
            }
            Err(error) => {
                self.status.phase = "error".into();
                self.status.last_error = Some(format!("spawn {0}: {1}", self.daemon_bin, error));
                tracing::error!(target: "tsshd::tailscale", %error, bin = %self.daemon_bin, "failed to spawn tailscaled");
            }
        }
    }

    /// Called after the child is up: discover the IP and run `tailscale up`
    /// with `--advertise-exit-node` once per daemon lifetime.
    pub async fn tick(&mut self) {
        self.ensure_running().await;
        if self.child.is_none() {
            return;
        }
        if let Some(ip) = self.discover_ip().await {
            let changed = self.status.tailnet_ip != Some(ip);
            self.status.tailnet_ip = Some(ip);
            if changed {
                tracing::info!(target: "tsshd::tailscale", event = "state_change", component = "tailscale", to = "up", tailnet_ip = %ip, "tailnet address discovered");
            }
            self.status.phase = "running".into();
            if !self.up_issued {
                let mut args = vec![
                    "up".to_string(),
                    "--advertise-exit-node".to_string(),
                    format!("--hostname={}", self.hostname),
                ];
                if let Some(key) = self.authkey.as_ref().filter(|k| !k.is_empty()) {
                    args.push(format!("--auth-key={key}"));
                }
                // Never log the auth key: redact it from the command line copy.
                let logged: Vec<String> = args
                    .iter()
                    .map(|a| {
                        if a.starts_with("--auth-key=") {
                            "--auth-key=<redacted>".to_string()
                        } else {
                            a.clone()
                        }
                    })
                    .collect();
                match cmd::run(&self.cli_bin, &args).await {
                    Ok(out) if out.success => {
                        self.up_issued = true;
                        self.status.advertise_exit_node = true;
                        tracing::info!(target: "tsshd::tailscale", event = "state_change", component = "tailscale", to = "exit-node-advertised", ?logged, "tailscale up --advertise-exit-node succeeded");
                    }
                    Ok(out) => {
                        self.status.last_error = Some(out.combined());
                        tracing::warn!(target: "tsshd::tailscale", stderr = %out.combined(), ?logged, "tailscale up failed; will retry");
                    }
                    Err(error) => {
                        self.status.last_error = Some(error.to_string());
                        tracing::warn!(target: "tsshd::tailscale", %error, ?logged, "could not spawn tailscale up");
                    }
                }
            }
        } else {
            self.status.phase = "waiting-auth".into();
        }
    }

    /// Wait for the tailnet IP to become available (used at boot).
    pub async fn wait_for_ip(&mut self, timeout: Duration) -> Option<Ipv4Addr> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            self.tick().await;
            if let Some(ip) = self.status.tailnet_ip {
                return Some(ip);
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Stop the child process (graceful kill).
    pub async fn shutdown(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        self.status.pid = None;
        self.status.phase = "stopped".into();
    }
}

impl Drop for Tailscale {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}
