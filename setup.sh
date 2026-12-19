#!/usr/bin/env bash
# tssh-exitnode idempotent setup script.
#
# Installs tailscale (if missing) and wireguard-tools, installs the tsshd
# binary if it was already built (or builds it when cargo is available),
# writes a systemd unit and enables the service. Safe to re-run.
#
# Usage: sudo ./setup.sh [--no-start] [--build] [--repo-dir DIR]
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="/usr/local/bin"
ENV_FILE="/etc/tsshd.env"
STATE_DIR="/var/lib/tsshd"
UNIT_NAME="tsshd.service"
UNIT_PATH="/etc/systemd/system/${UNIT_NAME}"
DO_START=1
DO_BUILD=0

log()  { printf '[setup] %s\n' "$*"; }
warn() { printf '[setup] WARN: %s\n' "$*" >&2; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-start) DO_START=0 ;;
    --build) DO_BUILD=1 ;;
    --repo-dir) REPO_DIR="$2"; shift ;;
    -h|--help)
      sed -n '2,10p' "$0"; exit 0 ;;
    *) warn "unknown argument: $1"; exit 2 ;;
  esac
  shift
done

if [[ "$(id -u)" -ne 0 ]]; then
  warn "must run as root (use sudo)"
  exit 1
fi

# ── 1. tailscale ─────────────────────────────────────────────────────────────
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

# ── 2. wireguard-tools + iptables ────────────────────────────────────────────
if command -v wg >/dev/null 2>&1 && command -v wg-quick >/dev/null 2>&1 && command -v iptables >/dev/null 2>&1; then
  log "wireguard-tools and iptables already installed"
else
  if command -v apt-get >/dev/null 2>&1; then
    DEBIAN_FRONTEND=noninteractive apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq wireguard-tools iptables curl
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y wireguard-tools iptables curl
  elif command -v pacman >/dev/null 2>&1; then
    pacman -S --needed --noconfirm wireguard-tools iptables curl
  else
    warn "no supported package manager found; install wireguard-tools and iptables manually"
    exit 1
  fi
fi

# ── 3. binary ────────────────────────────────────────────────────────────────
BIN="${REPO_DIR}/target/release/tsshd"
if [[ ! -x "$BIN" && "$DO_BUILD" -eq 1 ]]; then
  log "building tsshd (release)"
  (cd "$REPO_DIR" && cargo build --workspace --release)
fi
if [[ -x "$BIN" ]]; then
  install -m 0755 "$BIN" "${INSTALL_DIR}/tsshd"
  log "installed ${INSTALL_DIR}/tsshd"
else
  warn "tsshd binary not found at ${BIN}; install it to ${INSTALL_DIR}/tsshd before starting"
fi

# ── 4. state directory and environment file ─────────────────────────────────
install -d -m 0750 "$STATE_DIR" "${STATE_DIR}/configs"
if [[ ! -f "$ENV_FILE" ]]; then
  umask 077
  cat > "$ENV_FILE" <<'ENVTEMPLATE'
# Edit before starting tsshd. Keep this file mode 600.
# Required: TS_AUTHKEY (reusable, tagged) and SURFSHARK_PRIVATE_KEY.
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

# ── 5. systemd unit ─────────────────────────────────────────────────────────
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

# ── 6. enable/start ────────────────────────────────────────────────────────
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
