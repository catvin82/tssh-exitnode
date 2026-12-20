#!/usr/bin/env bash
# tssh-exitnode one-and-done setup script.
#
# Does everything on a fresh minimal Debian/Armbian install:
#   1. installs build + runtime packages (build-essential, pkg-config,
#      libssl-dev, git, curl, wireguard-tools, iptables)
#   2. installs tailscale if missing
#   3. installs a Rust toolchain via rustup if cargo is missing
#   4. builds tsshd (release) and installs it to /usr/local/bin
#   5. writes the systemd unit and enables the service
#   6. prompts for TS_AUTHKEY, generates SURFSHARK_PRIVATE_KEY, and installs
#      a Surfshark WireGuard location config, then fills /etc/tsshd.env (600)
# Safe to re-run: every step is idempotent and skips what is already done.
#
# Usage: sudo ./setup.sh [--no-start] [--skip-prompts] [--repo-dir DIR]
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="/usr/local/bin"
ENV_FILE="/etc/tsshd.env"
STATE_DIR="/var/lib/tsshd"
UNIT_NAME="tsshd.service"
UNIT_PATH="/etc/systemd/system/${UNIT_NAME}"
DO_START=1
SKIP_PROMPTS=0

log()  { printf '[setup] %s\n' "$*"; }
warn() { printf '[setup] WARN: %s\n' "$*" >&2; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-start) DO_START=0 ;;
    --skip-prompts) SKIP_PROMPTS=1 ;;
    --repo-dir) REPO_DIR="$2"; shift ;;
    -h|--help)
      sed -n '2,15p' "$0"; exit 0 ;;
    *) warn "unknown argument: $1"; exit 2 ;;
  esac
  shift
done

if [[ "$(id -u)" -ne 0 ]]; then
  warn "must run as root (use sudo)"
  exit 1
fi

# ── 1. packages ──────────────────────────────────────────────────────────────
PKGS_MISSING=0
for cmd in cargo wg iptables curl git cc; do
  command -v "$cmd" >/dev/null 2>&1 || PKGS_MISSING=1
done
if [[ "$PKGS_MISSING" -eq 0 ]]; then
  log "base packages already present"
else
  if command -v apt-get >/dev/null 2>&1; then
    log "installing packages via apt"
    DEBIAN_FRONTEND=noninteractive apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
      build-essential pkg-config libssl-dev git curl wireguard-tools iptables ca-certificates
  elif command -v dnf >/dev/null 2>&1; then
    log "installing packages via dnf"
    dnf install -y gcc make pkgconf-pkg-config openssl-devel git curl wireguard-tools iptables
  elif command -v pacman >/dev/null 2>&1; then
    log "installing packages via pacman"
    pacman -S --needed --noconfirm base-devel pkgconf openssl git curl wireguard-tools iptables
  else
    warn "no supported package manager found; install build-essential, wireguard-tools and iptables manually"
    exit 1
  fi
fi

# ── 2. tailscale ─────────────────────────────────────────────────────────────
if command -v tailscale >/dev/null 2>&1 && command -v tailscaled >/dev/null 2>&1; then
  log "tailscale already installed: $(tailscale version 2>/dev/null | head -1 || true)"
else
  log "installing tailscale"
  curl -fsSL https://tailscale.com/install.sh | sh
fi
if command -v systemctl >/dev/null 2>&1; then
  systemctl enable --now tailscaled >/dev/null 2>&1 || systemctl enable --now tailscaled || warn "could not enable tailscaled via systemd"
  systemctl enable --now tailscale.tailscaled 2>/dev/null || true
else
  warn "systemctl not found; start tailscaled manually"
fi

# ── 3. rust toolchain ────────────────────────────────────────────────────────
if ! command -v cargo >/dev/null 2>&1; then
  log "installing rust via rustup"
  export RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo
  export PATH="$CARGO_HOME/bin:$PATH"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable
else
  log "rust already installed: $(cargo --version 2>/dev/null || true)"
fi

# ── 4. build + install binary ────────────────────────────────────────────────
BIN="${REPO_DIR}/target/release/tsshd"
if [[ ! -x "$BIN" ]]; then
  log "building tsshd (release)"
  (cd "$REPO_DIR" && cargo build --workspace --release)
fi
if [[ -x "$BIN" ]]; then
  install -m 0755 "$BIN" "${INSTALL_DIR}/tsshd"
  log "installed ${INSTALL_DIR}/tsshd"
else
  warn "tsshd binary not found at ${BIN}; build failed — fix the cargo errors and re-run"
  exit 1
fi

# ── 5. state directory and environment file ─────────────────────────────────
install -d -m 0750 "$STATE_DIR" "${STATE_DIR}/configs"

if [[ ! -f "$ENV_FILE" ]]; then
  umask 077
  cat > "$ENV_FILE" <<'ENVTEMPLATE'
# Edit before starting tsshd. Keep this file mode 600.
TS_AUTHKEY=
TS_HOSTNAME=exitnode
SURFSHARK_PRIVATE_KEY=
KILL_SWITCH=true
FAILOVER=true
DATA_DIR=/var/lib/tsshd
STATUS_PORT=8787
# Optional interface overrides:
# EGRESS_IFACE=wg0
# TAILNET_IFACE=tailscale0
# UPSTREAM_IFACE=eth0
ENVTEMPLATE
  chmod 600 "$ENV_FILE"
  log "wrote environment template to ${ENV_FILE} (mode 600)"
else
  log "keeping existing ${ENV_FILE}"
  chmod 600 "$ENV_FILE" || true
fi

# ── 6. secrets: prompt for TS_AUTHKEY, generate SURFSHARK_PRIVATE_KEY ───────
if [[ "$SKIP_PROMPTS" -eq 0 ]] && ! grep -qE '^TS_AUTHKEY=.+' "$ENV_FILE"; then
  echo
  log "Two secrets are needed in ${ENV_FILE}:"
  log "  * TS_AUTHKEY: generate at login.tailscale.com -> Settings -> Keys (tag it tag:exit-node)"
  read -r -p "Paste TS_AUTHKEY (or press Enter to skip): " TS_KEY
  if [[ -n "$TS_KEY" ]]; then
    sed -i "s|^TS_AUTHKEY=.*|TS_AUTHKEY=${TS_KEY}|" "$ENV_FILE"
    log "TS_AUTHKEY written"
  else
    warn "TS_AUTHKEY left empty; fill it in ${ENV_FILE} before starting the service"
  fi

  if ! grep -qE '^SURFSHARK_PRIVATE_KEY=.+' "$ENV_FILE"; then
    PRIV="$("${INSTALL_DIR}/tsshd" generate-key | sed -n 's/^SURFSHARK_PRIVATE_KEY=//p')"
    if [[ -n "$PRIV" ]]; then
      sed -i "s|^SURFSHARK_PRIVATE_KEY=.*|SURFSHARK_PRIVATE_KEY=${PRIV}|" "$ENV_FILE"
      log "generated SURFSHARK_PRIVATE_KEY and wrote it to ${ENV_FILE}"
    else
      warn "could not generate a WireGuard key; set SURFSHARK_PRIVATE_KEY manually in ${ENV_FILE}"
    fi
  fi
fi

# ── 6b. Surfshark WireGuard location configs ────────────────────────────────
if [[ "$SKIP_PROMPTS" -eq 0 ]]; then
  echo
  log "Surfshark egress needs at least one WireGuard location config."
  log "Get them from your Surfshark account (Manual/Advanced config download,"
  log "or the API) — each is a plain wg-quick .conf file. The [Interface]"
  log "PrivateKey in it must be the SAME keypair as SURFSHARK_PRIVATE_KEY above,"
  log "or Surfshark will reject the handshake."
  read -r -p "Path to a Surfshark .conf file (or Enter to skip): " CONF_PATH
  if [[ -n "$CONF_PATH" && -f "$CONF_PATH" ]]; then
    install -m 0600 "$CONF_PATH" "${STATE_DIR}/configs/default.conf"
    log "installed ${STATE_DIR}/configs/default.conf"
    log "add more locations by dropping <id>.conf files into ${STATE_DIR}/configs/"
  elif [[ -n "$CONF_PATH" ]]; then
    warn "file not found: $CONF_PATH — add configs to ${STATE_DIR}/configs/ manually later"
  else
    warn "skipped; place Surfshark .conf files in ${STATE_DIR}/configs/ before enabling egress"
  fi
fi

# ── 7. systemd unit ─────────────────────────────────────────────────────────
if command -v systemctl >/dev/null 2>&1; then
  cat > "$UNIT_PATH" <<UNIT
[Unit]
Description=tsshd tailscale + WireGuard exit node control daemon
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
EnvironmentFile=-${ENV_FILE}
ExecStart=${INSTALL_DIR}/tsshd run
Restart=always
RestartSec=3
LimitNOFILE=65536
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=multi-user.target
UNIT
  chmod 644 "$UNIT_PATH"
  systemctl daemon-reload
  log "wrote ${UNIT_PATH}"
else
  warn "systemctl not found; skipped systemd unit installation"
fi

# ── 8. enable/start ────────────────────────────────────────────────────────
if [[ "$DO_START" -eq 1 && -x "${INSTALL_DIR}/tsshd" ]] && command -v systemctl >/dev/null 2>&1; then
  if grep -qE '^TS_AUTHKEY=.+' "$ENV_FILE"; then
    systemctl enable --now "$UNIT_NAME"
    log "enabled and started ${UNIT_NAME}"
  else
    log "TS_AUTHKEY is empty in ${ENV_FILE}; fill it in, then run: systemctl enable --now ${UNIT_NAME}"
  fi
else
  log "skipping service start"
fi

log "setup complete"