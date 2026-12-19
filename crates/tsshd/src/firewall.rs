//! Applies the pure iptables rules from `tsshd-core` through the `iptables`
//! binary (argv only, never a shell).

use tokio::sync::Mutex;

use tsshd_core::firewall::{
    forwarding_sysctl, hook_commands, iptables_rules, prepare_commands, rule_argv,
    teardown_commands, ForwardMode, Ruleset,
};

use crate::cmd;

/// Serializes firewall reconciles so concurrent transitions cannot interleave
/// a flush + append pair.
static FIREWALL_LOCK: std::sync::LazyLock<Mutex<()>> = std::sync::LazyLock::new(|| Mutex::new(()));

/// Firewall engine bound to interface names.
#[derive(Debug, Clone)]
pub struct Firewall {
    pub tailnet_iface: String,
    pub egress_iface: String,
    pub upstream_iface: String,
    pub iptables_bin: String,
}

impl Firewall {
    pub fn new(
        tailnet_iface: impl Into<String>,
        egress_iface: impl Into<String>,
        upstream_iface: impl Into<String>,
    ) -> Self {
        Firewall {
            tailnet_iface: tailnet_iface.into(),
            egress_iface: egress_iface.into(),
            upstream_iface: upstream_iface.into(),
            iptables_bin: std::env::var("IPTABLES_BIN").unwrap_or_else(|_| "iptables".into()),
        }
    }

    /// Compute the ruleset for a mode.
    pub fn rules(&self, mode: ForwardMode) -> Ruleset {
        iptables_rules(
            &self.egress_iface,
            &self.tailnet_iface,
            &self.upstream_iface,
            mode,
        )
    }

    /// Ensure IPv4 forwarding is enabled and the dedicated chains exist.
    async fn ensure_base(&self) -> anyhow::Result<()> {
        let (key, value) = forwarding_sysctl();
        if let Ok(out) = cmd::run("sysctl", &["-w".into(), format!("{key}={value}")]).await {
            if !out.success {
                tracing::warn!(target: "tsshd::firewall", stderr = %out.combined(), "sysctl -w {key} failed; forwarding may need to be enabled manually");
            }
        } else {
            tracing::warn!(target: "tsshd::firewall", "could not run sysctl; ensure {key}={value} is set");
        }
        for args in prepare_commands() {
            // `-N` fails with "Chain already exists"; that is fine because we
            // immediately flush the chain afterwards.
            if let Err(error) = cmd::run(&self.iptables_bin, &args).await {
                tracing::warn!(target: "tsshd::firewall", %error, ?args, "iptables prepare invocation failed to spawn");
            }
        }
        Ok(())
    }

    /// Hook our chains into FORWARD/POSTROUTING if they are not yet hooked.
    async fn ensure_hooks(&self) -> anyhow::Result<()> {
        for (check, insert) in hook_commands() {
            let present = match cmd::run(&self.iptables_bin, &check).await {
                Ok(out) => out.success,
                Err(error) => {
                    tracing::warn!(target: "tsshd::firewall", %error, ?check, "iptables hook check could not spawn");
                    false
                }
            };
            if !present {
                match cmd::run(&self.iptables_bin, &insert).await {
                    Ok(out) if !out.success => {
                        tracing::warn!(target: "tsshd::firewall", stderr = %out.combined(), ?insert, "iptables hook insert failed");
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(target: "tsshd::firewall", %error, ?insert, "iptables hook insert could not spawn");
                    }
                }
            }
        }
        Ok(())
    }

    /// Make the kernel rules match `mode` exactly. Idempotent.
    pub async fn apply(&self, mode: ForwardMode) -> anyhow::Result<()> {
        let _guard = FIREWALL_LOCK.lock().await;
        let rules = self.rules(mode);
        self.ensure_base().await?;
        for rule in rules.forward.iter().chain(rules.nat.iter()) {
            let argv = rule_argv(rule);
            match cmd::run(&self.iptables_bin, &argv).await {
                Ok(out) if !out.success => {
                    anyhow::bail!("iptables failed for rule `{rule}`: {}", out.combined());
                }
                Ok(_) => {}
                Err(error) => {
                    anyhow::bail!("iptables could not spawn for rule `{rule}`: {error}");
                }
            }
        }
        if rules.is_empty() && mode == ForwardMode::Off {
            // Still keep hooks removed when we are off: teardown is idempotent.
            let _ = self.teardown_locked().await;
        } else {
            self.ensure_hooks().await?;
        }
        tracing::info!(target: "tsshd::firewall", mode = mode.as_str(), forward_rules = rules.forward.len(), nat_rules = rules.nat.len(), "firewall rules applied");
        Ok(())
    }

    async fn teardown_locked(&self) -> anyhow::Result<()> {
        for args in teardown_commands() {
            if let Err(error) = cmd::run(&self.iptables_bin, &args).await {
                tracing::warn!(target: "tsshd::firewall", %error, ?args, "iptables teardown could not spawn");
            }
        }
        Ok(())
    }

    /// Remove all hooks and chains (used on shutdown).
    pub async fn teardown(&self) -> anyhow::Result<()> {
        let _guard = FIREWALL_LOCK.lock().await;
        self.teardown_locked().await
    }
}

/// Translate daemon state into the forwarding mode.
pub fn forward_mode(egress_on: bool, tunnel_up: bool, kill_switch: bool) -> ForwardMode {
    match (egress_on, tunnel_up, kill_switch) {
        (true, true, _) => ForwardMode::Active,
        (true, false, true) => ForwardMode::Blocked,
        (true, false, false) => ForwardMode::Bypass,
        (false, _, true) => ForwardMode::Blocked,
        (false, _, false) => ForwardMode::Bypass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_matrix() {
        // On + tunnel up => active regardless of kill switch.
        assert_eq!(forward_mode(true, true, true), ForwardMode::Active);
        assert_eq!(forward_mode(true, true, false), ForwardMode::Active);
        // Tunnel unexpectedly down: kill switch blocks, otherwise bypass with warning.
        assert_eq!(forward_mode(true, false, true), ForwardMode::Blocked);
        assert_eq!(forward_mode(true, false, false), ForwardMode::Bypass);
        // Deliberately off: kill switch blocks, otherwise bypass.
        assert_eq!(forward_mode(false, false, true), ForwardMode::Blocked);
        assert_eq!(forward_mode(false, false, false), ForwardMode::Bypass);
        // A stale "up" while toggled off must never keep active rules.
        assert_eq!(forward_mode(false, true, true), ForwardMode::Blocked);
        assert_eq!(forward_mode(false, true, false), ForwardMode::Bypass);
    }
}
