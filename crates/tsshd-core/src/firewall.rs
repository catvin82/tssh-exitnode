//! Pure generation of the iptables rules that bridge the tailnet interface to
//! the egress tunnel. The daemon executes the returned argv strings directly
//! (never through a shell).
//!
//! All rules live in two dedicated chains so reconciling is idempotent:
//!
//! * `TSSHD-FWD` (filter table) is jumped to from `FORWARD`.
//! * `TSSHD-NAT` (nat table) is jumped to from `POSTROUTING`.
//!
//! On every reconcile the daemon creates the chains if missing, flushes them,
//! appends the rules below and inserts the jump rules if absent.

/// Chain holding forwarding decisions for exit-node traffic.
pub const FWD_CHAIN: &str = "TSSHD-FWD";
/// Chain holding source NAT decisions for exit-node traffic.
pub const NAT_CHAIN: &str = "TSSHD-NAT";
/// Tailscale CGNAT source range that gets masqueraded.
pub const TAILNET_CIDR: &str = "100.64.0.0/10";
/// Placeholder shown in documentation where the upstream interface is unknown.
pub const EXT_IFACE_PLACEHOLDER: &str = "<upstream-iface>";

/// What the forwarding plane should do right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardMode {
    /// Egress tunnel is up: send tailnet clients out through it and block leaks.
    Active,
    /// Egress is supposed to be up (or was toggled off) but the tunnel is down
    /// and the kill switch is armed: drop all forwarded client traffic.
    Blocked,
    /// Egress is intentionally off and the kill switch is disarmed (or the
    /// kill switch is off while the tunnel is down): NAT out of the upstream
    /// interface and show a bypass warning in the status API.
    Bypass,
    /// Nothing to bridge (tailnet is down): chains stay empty.
    Off,
}

impl ForwardMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ForwardMode::Active => "active",
            ForwardMode::Blocked => "blocked",
            ForwardMode::Bypass => "bypass",
            ForwardMode::Off => "off",
        }
    }
}

/// Validation helper: Linux interface names are 1..=15 bytes of
/// alphanumerics plus `_`, `-` and `.`, and must not start with `-`.
pub fn valid_iface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Value of an explicit `Name = <x>` key inside the `[Interface]` section of
/// a wg-quick config, if any.
///
/// `wg-quick` does not understand this key: it derives the kernel device name
/// from the config *file name* and forwards the rest of `[Interface]` to
/// `wg setconf`, which rejects `Name` with "Line unrecognized". `tsshd` itself
/// stages every config as `<EGRESS_IFACE>.conf`; this helper only lets
/// `validate-config` and the daemon warn about configs that would fail to load.
/// Commented lines such as `# Name: Tokyo` are ignored.
pub fn config_iface_name(config_text: &str) -> Option<String> {
    let mut in_interface = false;
    for raw in config_text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_interface = line.eq_ignore_ascii_case("[interface]");
            continue;
        }
        if !in_interface {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("Name") {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// Generated rule arguments, one string per rule, already scoped to a chain.
/// Each string starts with `-A <CHAIN>` and can be passed to `iptables -t
/// <filter|nat>` as space-separated argv (no value contains whitespace).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ruleset {
    /// Rules for the `filter` table chain [`FWD_CHAIN`].
    pub forward: Vec<String>,
    /// Rules for the `nat` table chain [`NAT_CHAIN`].
    pub nat: Vec<String>,
}

impl Ruleset {
    pub fn is_empty(&self) -> bool {
        self.forward.is_empty() && self.nat.is_empty()
    }
}

/// Build the filter/nat rules for `mode`. Interface names are assumed valid
/// (see [`valid_iface_name`]); invalid names produce an empty [`Ruleset`] so a
/// bad environment value can never inject options into iptables.
pub fn iptables_rules(
    egress_iface: &str,
    tailnet_iface: &str,
    upstream_iface: &str,
    mode: ForwardMode,
) -> Ruleset {
    if !valid_iface_name(egress_iface)
        || !valid_iface_name(tailnet_iface)
        || !valid_iface_name(upstream_iface)
    {
        return Ruleset::default();
    }
    let mut r = Ruleset::default();
    let accept = format!("-A {FWD_CHAIN} -i {tailnet_iface} -o {tailnet_iface} -j ACCEPT");
    match mode {
        ForwardMode::Active => {
            r.forward.push(format!(
                "-A {FWD_CHAIN} -i {tailnet_iface} -o {egress_iface} -j ACCEPT"
            ));
            r.forward.push(format!(
                "-A {FWD_CHAIN} -i {egress_iface} -o {tailnet_iface} -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT"
            ));
            r.forward.push(accept);
            // Anything else a client tries to forward (for example straight out
            // of the upstream NIC if the tunnel drops mid-flight) is dropped.
            r.forward
                .push(format!("-A {FWD_CHAIN} -i {tailnet_iface} -j DROP"));
            r.nat.push(format!(
                "-A {NAT_CHAIN} -s {TAILNET_CIDR} -o {egress_iface} -j MASQUERADE"
            ));
        }
        ForwardMode::Blocked => {
            // Keep tailnet-internal traffic working, drop everything else.
            r.forward.push(accept);
            r.forward
                .push(format!("-A {FWD_CHAIN} -i {tailnet_iface} -j DROP"));
        }
        ForwardMode::Bypass => {
            r.forward.push(format!(
                "-A {FWD_CHAIN} -i {tailnet_iface} -o {upstream_iface} -j ACCEPT"
            ));
            r.forward.push(format!(
                "-A {FWD_CHAIN} -i {upstream_iface} -o {tailnet_iface} -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT"
            ));
            r.forward.push(accept);
            r.nat.push(format!(
                "-A {NAT_CHAIN} -s {TAILNET_CIDR} -o {upstream_iface} -j MASQUERADE"
            ));
        }
        ForwardMode::Off => {}
    }
    r
}

/// Sysctl setting that must be enabled for forwarding to work at all.
pub fn forwarding_sysctl() -> (&'static str, &'static str) {
    ("net.ipv4.ip_forward", "1")
}

/// Commands that create (if missing) and flush both dedicated chains.
/// `N` fails harmlessly when the chain already exists; the daemon ignores that
/// specific failure and then flushes.
pub fn prepare_commands() -> Vec<Vec<String>> {
    vec![
        vec!["-t".into(), "filter".into(), "-N".into(), FWD_CHAIN.into()],
        vec!["-t".into(), "filter".into(), "-F".into(), FWD_CHAIN.into()],
        vec!["-t".into(), "nat".into(), "-N".into(), NAT_CHAIN.into()],
        vec!["-t".into(), "nat".into(), "-F".into(), NAT_CHAIN.into()],
    ]
}

/// Check-then-insert commands wiring the dedicated chains into the built-in
/// `FORWARD` and `POSTROUTING` chains. `-C` is probed first by the daemon.
pub fn hook_commands() -> Vec<(Vec<String>, Vec<String>)> {
    vec![
        (
            vec![
                "-t".into(),
                "filter".into(),
                "-C".into(),
                "FORWARD".into(),
                "-j".into(),
                FWD_CHAIN.into(),
            ],
            vec![
                "-t".into(),
                "filter".into(),
                "-I".into(),
                "FORWARD".into(),
                "1".into(),
                "-j".into(),
                FWD_CHAIN.into(),
            ],
        ),
        (
            vec![
                "-t".into(),
                "nat".into(),
                "-C".into(),
                "POSTROUTING".into(),
                "-j".into(),
                NAT_CHAIN.into(),
            ],
            vec![
                "-t".into(),
                "nat".into(),
                "-I".into(),
                "POSTROUTING".into(),
                "1".into(),
                "-j".into(),
                NAT_CHAIN.into(),
            ],
        ),
    ]
}

/// Commands that remove our hooks, flush and delete the chains.
pub fn teardown_commands() -> Vec<Vec<String>> {
    vec![
        vec![
            "-t".into(),
            "filter".into(),
            "-D".into(),
            "FORWARD".into(),
            "-j".into(),
            FWD_CHAIN.into(),
        ],
        vec![
            "-t".into(),
            "nat".into(),
            "-D".into(),
            "POSTROUTING".into(),
            "-j".into(),
            NAT_CHAIN.into(),
        ],
        vec!["-t".into(), "filter".into(), "-F".into(), FWD_CHAIN.into()],
        vec!["-t".into(), "nat".into(), "-F".into(), NAT_CHAIN.into()],
        vec!["-t".into(), "filter".into(), "-X".into(), FWD_CHAIN.into()],
        vec!["-t".into(), "nat".into(), "-X".into(), NAT_CHAIN.into()],
    ]
}

/// Render a rule string as the argv vector handed to `iptables`.
pub fn rule_argv(rule: &str) -> Vec<String> {
    rule.split_whitespace().map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: &str = "wg0";
    const T: &str = "tailscale0";
    const U: &str = "eth0";

    #[test]
    fn active_mode_routes_tailnet_to_egress_and_masquerades_on_egress() {
        let r = iptables_rules(E, T, U, ForwardMode::Active);
        assert_eq!(
            r.forward,
            vec![
                "-A TSSHD-FWD -i tailscale0 -o wg0 -j ACCEPT",
                "-A TSSHD-FWD -i wg0 -o tailscale0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT",
                "-A TSSHD-FWD -i tailscale0 -o tailscale0 -j ACCEPT",
                "-A TSSHD-FWD -i tailscale0 -j DROP",
            ]
        );
        assert_eq!(
            r.nat,
            vec!["-A TSSHD-NAT -s 100.64.0.0/10 -o wg0 -j MASQUERADE"]
        );
    }

    #[test]
    fn blocked_mode_drops_all_client_forwarding_but_keeps_tailnet_internal() {
        let r = iptables_rules(E, T, U, ForwardMode::Blocked);
        assert_eq!(
            r.forward,
            vec![
                "-A TSSHD-FWD -i tailscale0 -o tailscale0 -j ACCEPT",
                "-A TSSHD-FWD -i tailscale0 -j DROP",
            ]
        );
        assert!(r.nat.is_empty(), "kill switch must not masquerade anywhere");
        assert!(!r.forward.iter().any(|x| x.contains("wg0")));
        assert!(!r.forward.iter().any(|x| x.contains("MASQUERADE")));
    }

    #[test]
    fn bypass_mode_nats_out_of_upstream_interface() {
        let r = iptables_rules(E, T, U, ForwardMode::Bypass);
        assert_eq!(
            r.forward,
            vec![
                "-A TSSHD-FWD -i tailscale0 -o eth0 -j ACCEPT",
                "-A TSSHD-FWD -i eth0 -o tailscale0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT",
                "-A TSSHD-FWD -i tailscale0 -o tailscale0 -j ACCEPT",
            ]
        );
        assert_eq!(
            r.nat,
            vec!["-A TSSHD-NAT -s 100.64.0.0/10 -o eth0 -j MASQUERADE"]
        );
    }

    #[test]
    fn off_mode_and_invalid_iface_produce_no_rules() {
        assert!(iptables_rules(E, T, U, ForwardMode::Off).is_empty());
        assert!(iptables_rules("wg0;rm -rf /", T, U, ForwardMode::Active).is_empty());
        assert!(iptables_rules(E, "tailscale0 -j ACCEPT\n", U, ForwardMode::Active).is_empty());
        assert!(iptables_rules(E, T, "-eth0", ForwardMode::Active).is_empty());
        assert!(iptables_rules(E, T, "a_very_long_interface_name", ForwardMode::Active).is_empty());
    }

    #[test]
    fn iface_name_validation() {
        assert!(valid_iface_name("wg0"));
        assert!(valid_iface_name("dausos"));
        assert!(valid_iface_name("br-1a2b3c.4"));
        assert!(!valid_iface_name(""));
        assert!(!valid_iface_name("1234567890123456"));
        assert!(!valid_iface_name("a b"));
    }

    #[test]
    fn custom_iface_names_appear_in_rules() {
        let r = iptables_rules("dausos", "tailscale0", "end0", ForwardMode::Active);
        assert!(r.forward[0].contains("-i tailscale0 -o dausos -j ACCEPT"));
        assert!(r.nat[0].contains("-o dausos -j MASQUERADE"));
        let b = iptables_rules("dausos", "tailscale0", "end0", ForwardMode::Bypass);
        assert!(b.forward[0].contains("-o end0 -j ACCEPT"));
        assert!(b.nat[0].contains("-o end0 -j MASQUERADE"));
    }

    #[test]
    fn hook_and_teardown_commands_are_consistent() {
        let hooks = hook_commands();
        assert_eq!(hooks.len(), 2);
        assert_eq!(
            hooks[0].0,
            vec!["-t", "filter", "-C", "FORWARD", "-j", "TSSHD-FWD"]
        );
        assert_eq!(
            hooks[0].1,
            vec!["-t", "filter", "-I", "FORWARD", "1", "-j", "TSSHD-FWD"]
        );
        assert_eq!(
            hooks[1].1,
            vec!["-t", "nat", "-I", "POSTROUTING", "1", "-j", "TSSHD-NAT"]
        );
        let td = teardown_commands();
        assert!(td.contains(&vec![
            "-t".into(),
            "filter".into(),
            "-D".into(),
            "FORWARD".into(),
            "-j".into(),
            "TSSHD-FWD".into()
        ]));
        assert!(td.contains(&vec![
            "-t".into(),
            "nat".into(),
            "-X".into(),
            "TSSHD-NAT".into()
        ]));
        assert_eq!(forwarding_sysctl(), ("net.ipv4.ip_forward", "1"));
    }

    #[test]
    fn config_iface_name_reads_uncommented_name_in_interface_section() {
        let text = "[Interface]\nPrivateKey = abc\nName = wg0\nAddress = 10.0.0.2/32\n[Peer]\nPublicKey = def\n";
        assert_eq!(config_iface_name(text).as_deref(), Some("wg0"));
        let text = "[Interface]\n  name =  wg9  \n";
        assert_eq!(config_iface_name(text).as_deref(), Some("wg9"));
    }

    #[test]
    fn config_iface_name_is_none_when_absent_commented_or_outside_interface() {
        let absent =
            "[Interface]\nPrivateKey = abc\nAddress = 10.0.0.2/32\n[Peer]\nPublicKey = def\n";
        assert_eq!(config_iface_name(absent), None);
        let commented = "[Interface]\n# Name = wg0\n# Name: Tokyo\nPrivateKey = abc\n";
        assert_eq!(config_iface_name(commented), None);
        let inline = "[Interface]\nPrivateKey = abc # Name = wg0\n";
        assert_eq!(config_iface_name(inline), None);
        let in_peer = "[Interface]\nPrivateKey = abc\n[Peer]\nName = wg0\n";
        assert_eq!(config_iface_name(in_peer), None);
        assert_eq!(config_iface_name(""), None);
    }

    #[test]
    fn rule_strings_split_back_to_argv() {
        let argv = rule_argv("-A TSSHD-FWD -i tailscale0 -o wg0 -j ACCEPT");
        assert_eq!(argv[0], "-A");
        assert_eq!(argv[1], "TSSHD-FWD");
        assert_eq!(argv[2], "-i");
        let rules = iptables_rules(E, T, U, ForwardMode::Active);
        assert_eq!(rule_argv(&rules.forward[0]).len(), 8);
        assert_eq!(rule_argv(&rules.nat[0]).len(), 8);
        for rule in rules.forward.iter().chain(rules.nat.iter()) {
            assert!(!rule.contains('\n'));
            assert!(rule.starts_with("-A TSSHD-"));
            assert_eq!(rule_argv(rule)[0], "-A");
        }
    }
}
