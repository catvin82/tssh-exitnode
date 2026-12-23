//! `tsshd` — control daemon for a tailscale + Surfshark WireGuard exit node.
//!
//! Subcommands:
//! * `run` (default) — supervise tailscaled + egress tunnel, serve status API.
//! * `install` — install tailscale/wireguard-tools and the systemd unit.
//! * `generate-key` — print a fresh WireGuard keypair.
//! * `validate-config` — parse config and exit non-zero on errors.

mod api;
mod cmd;
mod daemon;
mod egress;
mod firewall;
mod log;
mod pihole;
mod tailscale;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use tsshd_core::Config;

const UNIT_NAME: &str = "tsshd.service";
const UNIT_PATH: &str = "/etc/systemd/system/tsshd.service";
const INSTALL_DIR: &str = "/usr/local/bin";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    log::init();
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "run".to_string());
    match command.as_str() {
        "run" | "daemon" => run().await,
        "install" => install(args.collect()),
        "generate-key" => generate_key().await,
        "validate-config" => validate_config().await,
        "-h" | "--help" | "help" => {
            print_help();
            Ok(())
        }
        "-V" | "--version" => {
            println!("tsshd {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        other => {
            eprintln!("unknown command: {other}\n");
            print_help();
            std::process::exit(2);
        }
    }
}

fn print_help() {
    println!(
        "tsshd {} — tailscale + WireGuard exit node control daemon\n\n\
         USAGE:\n  tsshd [run]                 Run the control daemon (default)\n  \
         tsshd install [--no-start]  Install tailscale, wireguard-tools and {UNIT_NAME}\n  \
         tsshd generate-key          Print a fresh WireGuard keypair (private/public)\n  \
         tsshd validate-config       Validate environment / .env configuration\n  \
         tsshd --version | --help    Show version or this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn load_config() -> anyhow::Result<Config> {
    let dotenv_path = std::env::var("DOTENV_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(".env"));
    let dotenv = std::fs::read_to_string(&dotenv_path).ok();
    if dotenv.is_some() {
        tracing::debug!(target: "tsshd", path = %dotenv_path.display(), "loaded .env file");
    }
    Config::load(dotenv.as_deref()).map_err(|e| anyhow::anyhow!("invalid configuration: {e}"))
}

async fn validate_config() -> anyhow::Result<()> {
    let cfg = load_config()?;
    println!("configuration:");
    println!("  data_dir:       {}", cfg.data_dir.display());
    println!("  status_port:    {}", cfg.status_port);
    println!("  kill_switch:    {}", cfg.kill_switch);
    println!(
        "  failover:       {} (after {}s, probe every {}s)",
        cfg.failover, cfg.failover_after, cfg.health_interval
    );
    println!("  egress_iface:   {}", cfg.egress_iface);
    println!("  tailnet_iface:  {}", cfg.tailnet_iface);
    println!("  upstream_iface: {}", cfg.upstream_iface);
    println!("  tunnel_backend: {}", cfg.tunnel_backend);
    println!(
        "  webui:          {} (bind {}, token {})",
        if cfg.webui_enabled {
            "enabled"
        } else {
            "disabled"
        },
        cfg.webui_bind,
        if cfg.webui_token.is_some() {
            "set"
        } else {
            "not set"
        }
    );
    let mut problems = 0usize;
    let mut warnings = 0usize;
    if cfg.webui_enabled {
        // The web UI is intentionally LAN-reachable; without a token anyone
        // on the network who can reach WEBUI_BIND can read the status page.
        // This is a warning, not an error: a trusted single-host LAN may be
        // fine with it, and the daemon must still start.
        if cfg.webui_token.is_none() {
            warnings += 1;
            println!(
                "  WARNING: WEBUI_ENABLED=true but WEBUI_TOKEN is empty; the web UI on {} is reachable from the whole LAN without authentication (read-only status, but it reveals interface names, locations and error text). Set WEBUI_TOKEN or bind WEBUI_BIND to 127.0.0.1",
                cfg.webui_bind
            );
        }
        if cfg.webui_bind.ip().is_unspecified() {
            warnings += 1;
            println!(
                "  WARNING: WEBUI_BIND {} listens on every interface; confirm the host firewall and that this LAN is trusted",
                cfg.webui_bind
            );
        }
        if cfg.webui_bind.port() == cfg.status_port {
            println!(
                "  note: WEBUI_BIND port {} equals STATUS_PORT; that is fine because the web UI has its own listener",
                cfg.webui_bind.port()
            );
        }
    }
    if cfg.tunnel_backend == "dausos" {
        println!("  dausos_bin:     {}", cfg.dausos_bin);
        println!("  dausos_options: {}", cfg.dausos_options.display());
        println!("  dausos_auth:    {}", cfg.dausos_auth.display());
        println!("  dausos_pqs_root: {}", cfg.dausos_pqs_root.display());
        for path in [&cfg.dausos_options, &cfg.dausos_auth] {
            if let Some(warning) = secret_file_warning(path) {
                problems += 1;
                println!("  WARNING: {warning}");
            }
        }
        if !cfg.dausos_pqs_root.exists() {
            problems += 1;
            println!(
                "  WARNING: DAUSOS_PQS_ROOT '{}' does not exist; dausos-cli may refuse to start",
                cfg.dausos_pqs_root.display()
            );
        }
    }
    if !tsshd_core::firewall::valid_iface_name(&cfg.egress_iface) {
        problems += 1;
        println!(
            "  WARNING: EGRESS_IFACE '{}' is not a valid Linux interface name (1-15 chars of [A-Za-z0-9_.-], not starting with '-'); tsshd run will refuse to start",
            cfg.egress_iface
        );
    }
    // wg-quick names the kernel device after the config file name, so tsshd
    // stages every selected config as <EGRESS_IFACE>.conf. The location file
    // names themselves are free-form; check each config for what would really
    // make wg-quick / wg setconf fail instead.
    let configs_dir = cfg.configs_dir();
    match std::fs::read_dir(&configs_dir) {
        Ok(entries) => {
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("conf"))
                .collect();
            paths.sort();
            if tsshd_core::firewall::valid_iface_name(&cfg.egress_iface) {
                println!(
                    "  configs:        {} found in {} (staged on up as {} -> interface {})",
                    paths.len(),
                    configs_dir.display(),
                    cfg.data_dir
                        .join("run")
                        .join(format!("{}.conf", cfg.egress_iface))
                        .display(),
                    cfg.egress_iface
                );
            } else {
                println!(
                    "  configs:        {} found in {}",
                    paths.len(),
                    configs_dir.display()
                );
            }
            for path in paths {
                let content = match std::fs::read_to_string(&path) {
                    Ok(content) => content,
                    Err(error) => {
                        problems += 1;
                        println!("  WARNING: {}: cannot read: {error}", path.display());
                        continue;
                    }
                };
                for warning in config_warnings(&content, &cfg.egress_iface) {
                    problems += 1;
                    println!("  WARNING: {}: {warning}", path.display());
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            println!(
                "  configs:        {} does not exist yet (no WireGuard location configs cached)",
                configs_dir.display()
            );
        }
        Err(error) => {
            problems += 1;
            println!("  WARNING: cannot read {}: {error}", configs_dir.display());
        }
    }
    if problems == 0 {
        if warnings > 0 {
            println!("configuration OK with {warnings} warning(s); review them above");
        } else {
            println!("configuration OK");
        }
    } else {
        println!("{problems} problem(s) found; fix the warnings above");
    }
    Ok(())
}

/// Return a warning when a secret file (dausos options/auth) is missing or is
/// readable by anyone but its owner. `None` when the file is present and 0600.
fn secret_file_warning(path: &std::path::Path) -> Option<String> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode != 0o600 {
                    return Some(format!(
                        "{} has mode {:03o}; dausos files hold credentials and must be mode 600",
                        path.display(),
                        mode
                    ));
                }
            }
            #[cfg(not(unix))]
            let _ = meta;
            None
        }
        Err(error) => Some(format!("{}: cannot stat: {error}", path.display())),
    }
}

/// Return human-readable problems that would make a location config fail to
/// load through wg-quick/wg. Empty when the config looks usable.
fn config_warnings(content: &str, egress_iface: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let has_section = |name: &str| {
        content
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case(name))
    };
    if !has_section("[Interface]") {
        warnings.push("missing [Interface] section".to_string());
    }
    if !has_section("[Peer]") {
        warnings.push("missing [Peer] section".to_string());
    }
    if let Some(name) = tsshd_core::firewall::config_iface_name(content) {
        warnings.push(format!(
            "remove `Name = {name}` from [Interface]: wg-quick ignores it and passes it to wg, which rejects the file (Line unrecognized). The tunnel interface is EGRESS_IFACE={egress_iface}; nothing needs to be set in the file"
        ));
    }
    warnings
}

async fn generate_key() -> anyhow::Result<()> {
    let private = cmd::run("wg", &["genkey".into()])
        .await
        .context("run `wg genkey` (is wireguard-tools installed?)")?;
    if !private.success {
        anyhow::bail!("wg genkey failed: {}", private.combined());
    }
    let private = private.stdout.trim().to_string();
    let mut child = tokio::process::Command::new("wg")
        .arg("pubkey")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("run `wg pubkey`")?;
    use tokio::io::AsyncWriteExt;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(format!("{private}\n").as_bytes()).await?;
        drop(stdin);
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        anyhow::bail!("wg pubkey failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    println!("SURFSHARK_PRIVATE_KEY={private}");
    println!(
        "WIREGUARD_PUBLIC_KEY={}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
    Ok(())
}

async fn run() -> anyhow::Result<()> {
    let cfg = load_config()?;
    if !tsshd_core::firewall::valid_iface_name(&cfg.egress_iface) {
        anyhow::bail!("invalid EGRESS_IFACE: {}", cfg.egress_iface);
    }
    if !tsshd_core::firewall::valid_iface_name(&cfg.tailnet_iface) {
        anyhow::bail!("invalid TAILNET_IFACE: {}", cfg.tailnet_iface);
    }
    if !tsshd_core::firewall::valid_iface_name(&cfg.upstream_iface) {
        anyhow::bail!("invalid UPSTREAM_IFACE: {}", cfg.upstream_iface);
    }
    let daemon = daemon::Daemon::new(cfg.clone()).await?;

    // Install the firewall hooks immediately with fail-closed rules. While the
    // egress tunnel is not yet loaded the daemon is "on but down", so with the
    // kill switch armed clients are blocked from the very first tick rather
    // than receiving a brief unprotected window.
    daemon.reconcile_firewall().await;

    if let Some(ip) = daemon.wait_for_tailnet_ip(Duration::from_secs(60)).await {
        if let Err(reason) = Config::validate_status_bind(ip) {
            anyhow::bail!("{reason}");
        }
    } else {
        tracing::warn!(target: "tsshd::main", "tailnet IP not discovered within 60s; status API will bind once tailscale comes up");
    }

    // Bring the desired egress state up at boot.
    {
        let mut core = daemon.core.lock().await;
        if core.state.egress == tsshd_core::EgressMode::On {
            if let Err(error) = daemon::Daemon::bring_egress_up_locked(&mut core, &cfg, None).await
            {
                tracing::warn!(target: "tsshd::main", %error, "initial egress up failed; watchdog/API can retry");
            }
        }
    }
    daemon.reconcile_firewall().await;

    // Background loops.
    let health = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            let interval = Duration::from_secs(daemon.cfg.health_interval.max(1));
            loop {
                if daemon
                    .shutting_down
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    break;
                }
                daemon.health_tick().await;
                tokio::time::sleep(interval).await;
            }
        })
    };
    let ts_loop = {
        let daemon = daemon.clone();
        tokio::spawn(async move { daemon.tailscale_loop().await })
    };

    // Status HTTP server: bind lazily to the tailnet IP once known.
    let http_task = {
        let daemon = daemon.clone();
        tokio::spawn(async move {
            loop {
                if daemon
                    .shutting_down
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    return;
                }
                let Some(ip) = daemon.tailscale.lock().await.status().tailnet_ip else {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                };
                if let Err(reason) = Config::validate_status_bind(ip) {
                    tracing::error!(target: "tsshd::main", %reason, "refusing to bind status API");
                    return;
                }
                let addr = SocketAddr::from((ip, cfg.status_port));
                match tokio::net::TcpListener::bind(addr).await {
                    Ok(listener) => {
                        *daemon.bind_ip.lock().await = Some(ip);
                        if let Err(error) = api::serve(listener, daemon.clone(), addr).await {
                            tracing::error!(target: "tsshd::main", %error, %addr, "status API stopped with error");
                        }
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(target: "tsshd::main", %error, %addr, "could not bind status API on tailnet IP; retrying");
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        })
    };

    // Optional LAN web UI: its own listener on WEBUI_BIND (default
    // 0.0.0.0:8787), independent of the tailnet-only status API so it stays
    // reachable even when the status API is bound to a loopback/tailnet IP.
    // A bind failure is retried and never takes the exit node down.
    let webui_task = if cfg.webui_enabled {
        let addr = cfg.webui_bind;
        let token: Option<Arc<str>> = cfg.webui_token.as_deref().map(Arc::from);
        if token.is_none() {
            tracing::warn!(
                target: "tsshd::main",
                %addr,
                "WEBUI_ENABLED=true without WEBUI_TOKEN; the web UI is reachable from the LAN without authentication"
            );
        }
        let daemon = daemon.clone();
        Some(tokio::spawn(async move {
            loop {
                if daemon
                    .shutting_down
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    return;
                }
                match tokio::net::TcpListener::bind(addr).await {
                    Ok(listener) => {
                        if let Err(error) =
                            api::serve_webui(listener, daemon.clone(), addr, token.clone()).await
                        {
                            tracing::error!(target: "tsshd::main", %error, %addr, "web UI stopped with error; retrying");
                        }
                    }
                    Err(error) => {
                        tracing::error!(target: "tsshd::main", %error, %addr, "could not bind web UI on WEBUI_BIND; retrying");
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }))
    } else {
        None
    };

    tracing::info!(target: "tsshd::main", event = "state_change", component = "daemon", to = "running", pid = std::process::id(), "tsshd started");

    let mut http_task = http_task;
    tokio::select! {
        _ = wait_for_signal() => {
            tracing::info!(target: "tsshd::main", signal = "shutdown", "termination signal received");
        }
        result = &mut http_task => {
            match result {
                Ok(()) => tracing::error!(target: "tsshd::main", "status API task ended unexpectedly; shutting down"),
                Err(error) => tracing::error!(target: "tsshd::main", %error, "status API task failed; shutting down"),
            }
        }
    }
    daemon.shutdown().await;
    health.abort();
    ts_loop.abort();
    http_task.abort();
    if let Some(task) = webui_task {
        task.abort();
    }
    Ok(())
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) {
            (Ok(mut term), Ok(mut int)) => {
                tokio::select! {
                    _ = term.recv() => {},
                    _ = int.recv() => {},
                }
            }
            _ => {
                tracing::warn!(target: "tsshd::main", "could not install SIGTERM/SIGINT handlers; falling back to ctrl_c");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn install(args: Vec<String>) -> anyhow::Result<()> {
    let no_start = args.iter().any(|a| a == "--no-start");
    let binary = std::env::current_exe().context("resolve current executable")?;
    let unit = systemd_unit(&binary.display().to_string());
    println!("Installing tsshd from {}\n", binary.display());

    // 1. Packages (idempotent: package managers are no-ops when already installed).
    run_inherit("sh", &["-c", "if ! command -v tailscale >/dev/null 2>&1; then curl -fsSL https://tailscale.com/install.sh | sh; fi"])?;
    run_inherit("sh", &["-c", "if command -v apt-get >/dev/null 2>&1; then apt-get install -y wireguard-tools iptables; elif command -v dnf >/dev/null 2>&1; then dnf install -y wireguard-tools iptables; elif command -v pacman >/dev/null 2>&1; then pacman -S --needed --noconfirm wireguard-tools iptables; else echo 'unsupported package manager; install wireguard-tools manually' >&2; exit 1; fi"])?;
    run_best_effort("systemctl", &["enable", "--now", "tailscaled"]);

    // 2. Install binary and unit file.
    let target = PathBuf::from(INSTALL_DIR).join("tsshd");
    std::fs::create_dir_all(INSTALL_DIR).ok();
    if binary != target {
        std::fs::copy(&binary, &target)
            .with_context(|| format!("copy binary to {}", target.display()))?;
    }
    std::fs::write(UNIT_PATH, unit).with_context(|| format!("write {UNIT_PATH}"))?;
    run_inherit("systemctl", &["daemon-reload"])?;

    // 3. Environment file with placeholder values only when missing.
    let env_path = std::env::var("TSSHD_ENV_FILE").unwrap_or_else(|_| "/etc/tsshd.env".to_string());
    if !std::path::Path::new(&env_path).exists() {
        std::fs::write(&env_path, env_template()).with_context(|| format!("write {env_path}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o600));
        }
        println!("Wrote environment template to {env_path} (permissions 600). Edit it before starting tsshd.");
    } else {
        println!("Keeping existing {env_path}");
    }

    if no_start {
        println!("Skipping service start (--no-start).");
    } else if std::path::Path::new(&env_path).exists() {
        let has_values = std::fs::read_to_string(&env_path)
            .map(|s| {
                s.lines()
                    .any(|l| l.starts_with("TS_AUTHKEY=") && l.len() > "TS_AUTHKEY=".len())
            })
            .unwrap_or(false);
        if has_values {
            run_best_effort("systemctl", &["enable", "--now", UNIT_NAME]);
        } else {
            println!("{env_path} has no TS_AUTHKEY yet; skipping service start. Fill it in and run: systemctl enable --now {UNIT_NAME}");
        }
    }
    println!("Install complete.");
    Ok(())
}

/// Placeholder `/etc/tsshd.env` written by `install()`. No real credentials,
/// and every key in [`tsshd_core::config::CONFIG_KEYS`] is represented.
fn env_template() -> String {
    [
        "# Fill in before starting tsshd. Keep this file chmod 600.",
        "TS_AUTHKEY=",
        "TS_HOSTNAME=exitnode",
        "SURFSHARK_PRIVATE_KEY=",
        "KILL_SWITCH=true",
        "FAILOVER=true",
        "DATA_DIR=/var/lib/tsshd",
        "STATUS_PORT=8787",
        "# Optional LAN web UI (read-only status page). Defaults shown.",
        "# Keep WEBUI_TOKEN empty to disable auth; set it for anything but a trusted LAN.",
        "WEBUI_ENABLED=false",
        "WEBUI_BIND=0.0.0.0:8787",
        "WEBUI_TOKEN=",
        "TUNNEL_BACKEND=wg-quick",
        "DAUSOS_BIN=/usr/local/bin/dausos-cli",
        "DAUSOS_OPTIONS=/etc/dausos/options.json",
        "DAUSOS_AUTH=/etc/dausos/auth.json",
        "DAUSOS_PQS_ROOT=/etc/dausos/pqs-root.pem",
        "",
    ]
    .join("\n")
}

fn run_inherit(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("spawn {program}"))?;
    if !status.success() {
        anyhow::bail!("{program} {} exited with {}", args.join(" "), status);
    }
    Ok(())
}

fn run_best_effort(program: &str, args: &[&str]) {
    let _ = std::process::Command::new(program).args(args).status();
}

fn systemd_unit(binary: &str) -> String {
    format!(
        "[Unit]\n\
Description=tsshd tailscale + WireGuard exit node control daemon\n\
After=network-online.target\n\
Wants=network-online.target\n\n\
[Service]\n\
Type=simple\n\
EnvironmentFile=-/etc/tsshd.env\n\
ExecStart={binary} run\n\
Restart=always\n\
RestartSec=3\n\
LimitNOFILE=65536\n\
StandardOutput=journal\n\
StandardError=journal\n\n\
[Install]\n\
WantedBy=multi-user.target\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_file_points_at_binary_and_env() {
        let unit = systemd_unit("/usr/local/bin/tsshd");
        assert!(unit.contains("ExecStart=/usr/local/bin/tsshd run\n"));
        assert!(unit.contains("EnvironmentFile=-/etc/tsshd.env\n"));
        assert!(unit.contains("Restart=always\n"));
        assert!(unit.contains("WantedBy=multi-user.target\n"));
    }

    #[test]
    fn env_template_documents_every_webui_key() {
        let template = env_template();
        for line in [
            "WEBUI_ENABLED=false\n",
            "WEBUI_BIND=0.0.0.0:8787\n",
            "WEBUI_TOKEN=\n",
            "STATUS_PORT=8787\n",
        ] {
            assert!(template.contains(line), "template missing {line:?}");
        }
        // Placeholders only: no real credentials in the template.
        assert!(template.contains("TS_AUTHKEY=\n"));
        assert!(template.contains("SURFSHARK_PRIVATE_KEY=\n"));
        // The three web UI keys are described in the installed template.
        for key in ["WEBUI_ENABLED", "WEBUI_BIND", "WEBUI_TOKEN"] {
            assert!(
                template.contains(&format!("\n{key}=")),
                "{key} missing from the installed env template"
            );
            assert!(tsshd_core::config::CONFIG_KEYS.contains(&key));
        }
        // The placeholder file itself parses, and leaves the UI disabled.
        let parsed = Config::parse_dotenv(&template);
        let cfg = Config::from_map(&parsed).expect("template must be valid config");
        assert!(!cfg.webui_enabled);
        assert_eq!(cfg.webui_bind.to_string(), "0.0.0.0:8787");
        assert!(cfg.webui_token.is_none());
    }
}
