#!/usr/bin/env bash
# tssh-exitnode one-and-done setup script.
#
# Does everything on a fresh minimal Debian/Armbian install:
#   1. installs build + runtime packages (build-essential, pkg-config,
#      libssl-dev, git, curl, wireguard-tools, iptables)
#   2. installs tailscale if missing
#   3. installs a Rust toolchain via rustup if cargo is missing
#   4. rebuilds webui assets if bun is available (skipped otherwise: the
#      committed assets are embedded in the binary, so no bun is required)
#   5. builds tsshd (release) and installs it to /usr/local/bin
#   6. writes the systemd unit and enables the service
#   7. prompts for TS_AUTHKEY, generates SURFSHARK_PRIVATE_KEY, and installs
#      a Surfshark WireGuard location config, then fills /etc/tsshd.env (600)
#   8. with --dausos: installs Go and builds dausos-cli from the pinned tag
#      on this machine (no Go toolchain needed for the default wg-quick path)
#   9. with --pihole: installs Pi-hole and makes it the tailnet's DNS server
#      (ad blocking for every tailnet device; one admin-console step stays manual)
#   10. with --webui: enables the built-in status web UI with a generated
#      bearer token (LAN-reachable by default; restrict via WEBUI_BIND) and,
#      when tailscale is up, serves it over the tailnet on https://...:8443
# Safe to re-run: every step is idempotent and skips what is already done.
#
# Usage: sudo ./setup.sh [--no-start] [--skip-prompts] [--repo-dir DIR] [--dausos] [--pihole] [--webui]
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="/usr/local/bin"
ENV_FILE="/etc/tsshd.env"
STATE_DIR="/var/lib/tsshd"
UNIT_NAME="tsshd.service"
UNIT_PATH="/etc/systemd/system/${UNIT_NAME}"
DO_START=1
SKIP_PROMPTS=0
WITH_DAUSOS=0
WITH_PIHOLE=0
WITH_WEBUI=0

# Pinned dausos-cli release (bump deliberately, never track main).
DAUSOS_TAG="v1.1.0"
DAUSOS_COMMIT="bfe7a4f015731e8c2e1a58c823078c824e20ac96"
DAUSOS_DIR="/etc/dausos"
# dausos-cli v1.1.0 go.mod requires go >= 1.27.4; keep this at or above that.
GO_VERSION="1.27.5"

log()  { printf '[setup] %s\n' "$*"; }
warn() { printf '[setup] WARN: %s\n' "$*" >&2; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-start) DO_START=0 ;;
    --skip-prompts) SKIP_PROMPTS=1 ;;
    --dausos) WITH_DAUSOS=1 ;;
    --pihole) WITH_PIHOLE=1 ;;
    --webui) WITH_WEBUI=1 ;;
    --repo-dir) REPO_DIR="$2"; shift ;;
    -h|--help)
      sed -n '2,/^# Usage:/p' "$0"; exit 0 ;;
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
    log "installing packages via dnf (RHEL/Fedora/Rocky)"
    dnf install -y gcc make pkgconf-pkg-config openssl-devel git curl wireguard-tools iptables || {
      warn "dnf failed — on RHEL-family hosts wireguard-tools needs EPEL; try: sudo dnf install epel-release && retry"
      exit 1
    }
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
# tsshd spawns and supervises its own tailscaled child; a system tailscaled
# service would fight over /var/run/tailscale/tailscaled.sock, so stop it.
if command -v systemctl >/dev/null 2>&1; then
  if systemctl is-enabled --quiet tailscaled 2>/dev/null || systemctl is-active --quiet tailscaled 2>/dev/null; then
    systemctl disable --now tailscaled >/dev/null 2>&1 || true
    log "disabled the system tailscaled service (tsshd manages its own tailscaled)"
  fi
else
  warn "systemctl not found; make sure no other tailscaled instance is running"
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

# ── 4. webui assets (optional; committed assets are embedded, bun not needed) ─
if command -v bun >/dev/null 2>&1 && [[ -f "${REPO_DIR}/webui/package.json" ]]; then
  log "rebuilding webui assets with bun"
  (cd "${REPO_DIR}/webui" && bun install --frozen-lockfile && bun run build) \
    || warn "webui build failed; keeping the committed assets"
elif [[ ! -f "${REPO_DIR}/crates/tsshd/assets/webui.html" ]]; then
  warn "no webui assets found and bun unavailable; web UI will be absent from the binary"
else
  log "using committed webui assets (install bun to rebuild them)"
fi

# ── 5. build + install binary ────────────────────────────────────────────────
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

# ── 5b. kernel modules + forwarding for exit-node traffic ───────────────────
# Debian ships netfilter modules unloaded until first use; without them the
# MASQUERADE rule fails with "No chain/target/match by that name".
for mod in iptable_nat nf_nat xt_mark; do
  modprobe "$mod" 2>/dev/null || true
done
if [[ -d /etc/modules-load.d ]]; then
  printf 'iptable_nat\nnf_nat\nxt_mark\n' > /etc/modules-load.d/tsshd.conf
fi
# Exit nodes need IPv6 forwarding too, or tailscale warns and routes break.
if [[ -d /etc/sysctl.d ]]; then
  cat > /etc/sysctl.d/99-tailscale.conf <<'SYSCTL'
net.ipv4.ip_forward=1
net.ipv6.conf.all.forwarding=1
SYSCTL
  sysctl --system >/dev/null 2>&1 || true
  log "applied forwarding sysctls (/etc/sysctl.d/99-tailscale.conf)"
fi
# GRO tuning for exit-node UDP forwarding: rx-udp-gro-forwarding lets the NIC
# forward UDP GRO packets to tailscale instead of dropping them, and
# rx-gro-list off avoids coalescing that breaks forwarding. Idempotent and
# non-fatal: skip gracefully if ethtool or the flags are unsupported.
GRO_IFACE="$(ip route show default 2>/dev/null | awk '/default/ {print $5; exit}')"
if [[ -n "$GRO_IFACE" ]] && command -v ethtool >/dev/null 2>&1; then
  if ethtool -K "$GRO_IFACE" rx-udp-gro-forwarding on rx-gro-list off >/dev/null 2>&1; then
    log "set rx-udp-gro-forwarding=on, rx-gro-list=off on ${GRO_IFACE} (UDP forwarding fix)"
  elif ethtool -K "$GRO_IFACE" rx-udp-gro-forwarding on >/dev/null 2>&1; then
    log "set rx-udp-gro-forwarding=on on ${GRO_IFACE} (rx-gro-list unsupported; fine)"
  else
    warn "could not set GRO flags on ${GRO_IFACE}; driver may not support them — skipping"
  fi
fi

# Persist the GRO fix across reboots: a oneshot re-applies it at boot, baking
# in the interface detected above so the unit needs no shell quoting at runtime.
if command -v systemctl >/dev/null 2>&1 && [[ -n "$GRO_IFACE" ]]; then
  cat > /etc/systemd/system/gro-fix.service <<GROUNIT
[Unit]
Description=Apply GRO UDP forwarding fix for exit-node traffic
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/sbin/ethtool -K ${GRO_IFACE} rx-udp-gro-forwarding on rx-gro-list off
RemainAfterExit=yes

[Install]
WantedBy=multi-user.target
GROUNIT
  chmod 644 /etc/systemd/system/gro-fix.service
  systemctl daemon-reload
  systemctl enable gro-fix.service >/dev/null 2>&1
  log "installed gro-fix.service (GRO fix persists across reboots on ${GRO_IFACE})"
fi

# ── 6. state directory and environment file ─────────────────────────────────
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
# Optional LAN web UI (read-only status page); leave disabled by default.
WEBUI_ENABLED=false
WEBUI_BIND=0.0.0.0:8787
WEBUI_TOKEN=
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

# ── 7. secrets: prompt for TS_AUTHKEY, generate SURFSHARK_PRIVATE_KEY ───────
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

# ── 7b. Surfshark WireGuard location configs ────────────────────────────────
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

# ── 7c. dausos backend (opt-in): Go + pinned dausos-cli build ───────────────
if [[ "$WITH_DAUSOS" -eq 1 ]]; then
  if command -v go >/dev/null 2>&1; then
    log "go already installed: $(go version)"
  else
    ARCH="$(uname -m)"
    case "$ARCH" in
      x86_64) GOARCH=amd64 ;;
      aarch64|arm64) GOARCH=arm64 ;;
      *) warn "unsupported architecture for Go: $ARCH"; GOARCH="" ;;
    esac
    if [[ -n "$GOARCH" ]]; then
      log "installing go ${GO_VERSION} (linux-${GOARCH})"
      curl -fsSL "https://go.dev/dl/go${GO_VERSION}.linux-${GOARCH}.tar.gz" \
        | tar -C /usr/local -xz
      ln -sf /usr/local/go/bin/go /usr/local/bin/go
      ln -sf /usr/local/go/bin/gofmt /usr/local/bin/gofmt
    fi
  fi
  if command -v go >/dev/null 2>&1; then
    DAUSOS_SRC="/usr/local/src/dausos-cli"
    if [[ ! -d "$DAUSOS_SRC/.git" ]]; then
      git clone --depth 1 --branch "$DAUSOS_TAG" https://github.com/surfshark/dausos-cli.git "$DAUSOS_SRC"
    fi
    (cd "$DAUSOS_SRC" && git fetch --depth 1 origin "$DAUSOS_COMMIT" >/dev/null 2>&1 || true)
    ACTUAL="$(cd "$DAUSOS_SRC" && git rev-parse HEAD)"
    if [[ "$ACTUAL" != "$DAUSOS_COMMIT" ]]; then
      warn "dausos source is at $ACTUAL, expected $DAUSOS_COMMIT — aborting dausos build"
    else
      log "building dausos-cli ${DAUSOS_TAG} (this can take a few minutes)"
      # dausos-cli's main package lives at the repo root (`go build -o dausos-cli .`)
      (cd "$DAUSOS_SRC" && go build -trimpath -o /usr/local/bin/dausos-cli .)
      log "installed /usr/local/bin/dausos-cli"
    fi
  else
    warn "go unavailable; skipping dausos-cli build"
  fi
  install -d -m 0700 "$DAUSOS_DIR"
  if [[ ! -f "$ENV_FILE" ]] || ! grep -qE '^TUNNEL_BACKEND=' "$ENV_FILE"; then
    printf 'TUNNEL_BACKEND=dausos\nDAUSOS_OPTIONS=%s/options.json\nDAUSOS_AUTH=%s/auth.json\nDAUSOS_PQS_ROOT=%s/pqs-root.pem\n' \
      "$DAUSOS_DIR" "$DAUSOS_DIR" "$DAUSOS_DIR" >> "$ENV_FILE"
    chmod 600 "$ENV_FILE"
    log "set TUNNEL_BACKEND=dausos in ${ENV_FILE}"
  fi
  if [[ "$SKIP_PROMPTS" -eq 0 ]]; then
    echo
    log "Generating the three dausos files under ${DAUSOS_DIR} (all mode 600)."

    # --- auth.json: Surfshark account credentials ---------------------------
    log "These are NOT your email login. In the Surfshark dashboard open"
    log "Account -> Manual setup and switch the protocol view to OpenVPN or"
    log "IKEv2 — those views show a service username + password pair."
    log "(The WireGuard view only shows server/key data; dausos needs the"
    log "OpenVPN/IKEv2 credentials.)"
    read -r -p "Surfshark service username (Manual setup, OpenVPN/IKEv2 view): " SS_USER
    read -r -s -p "Surfshark service password: " SS_PASS; echo
    if [[ -n "$SS_USER" && -n "$SS_PASS" ]]; then
      umask 077
      cat > "${DAUSOS_DIR}/auth.json" <<AUTHJSON
{
  "username": "${SS_USER}",
  "password": "${SS_PASS}"
}
AUTHJSON
      chmod 600 "${DAUSOS_DIR}/auth.json"
      log "wrote ${DAUSOS_DIR}/auth.json (mode 600)"
    else
      warn "skipped auth.json; write {\"username\": ..., \"password\": ...} to ${DAUSOS_DIR}/auth.json yourself (mode 600)"
    fi

    # --- options.json: server + tunnel settings ------------------------------
    read -r -p "Dausos server hostname [us-lax.prod.surfshark.com]: " DS_HOST
    DS_HOST="${DS_HOST:-us-lax.prod.surfshark.com}"
    read -r -p "Dausos server port [17000]: " DS_PORT
    DS_PORT="${DS_PORT:-17000}"
    UPSTREAM_IFACE_VAL="$(sed -n 's/^UPSTREAM_IFACE=//p' "$ENV_FILE" | head -1)"
    GW_IFACE="${UPSTREAM_IFACE_VAL:-}"
    if [[ -z "$GW_IFACE" ]]; then
      GW_IFACE="$(ip route show default 2>/dev/null | awk '/default/ {print $5; exit}')"
    fi
    GW_IFACE="${GW_IFACE:-eth0}"
    read -r -p "Gateway interface [${GW_IFACE}]: " DS_GW
    DS_GW="${DS_GW:-$GW_IFACE}"
    umask 077
    cat > "${DAUSOS_DIR}/options.json" <<OPTIONSJSON
{
  "server_hostname": "${DS_HOST}",
  "server_port": ${DS_PORT},
  "alpn": ["dausos-pq/1"],
  "pqs_root_file": "${DAUSOS_DIR}/pqs-root.pem",
  "shared_aead_label": "some_sort_of_shared_secret_v1",
  "gateway_interface": "${DS_GW}",
  "tun_name": "wg0",
  "dns": ["1.1.1.1", "1.0.0.1"],
  "firewall": false
}
OPTIONSJSON
    chmod 600 "${DAUSOS_DIR}/options.json"
    log "wrote ${DAUSOS_DIR}/options.json (mode 600)"

    # --- pqs-root.pem: Surfshark ML-DSA root certificate ---------------------
    DS_ROOT="${DAUSOS_DIR}/pqs-root.pem"
    EXPECT_FP="34:CF:5B:8B:77:10:34:26:8A:C3:A6:59:2E:4B:0B:49:6F:17:41:55:CF:D2:D5:F3:0A:BC:7C:7F:0B:8F:93:E9"
    if [[ -f "$DS_ROOT" ]]; then
      log "keeping existing ${DS_ROOT}"
    elif command -v openssl >/dev/null 2>&1; then
      log "downloading Surfshark ML-DSA root certificate"
      curl -fsSL https://raw.githubusercontent.com/surfshark/dausos/main/surfshark-ml-dsa-root.pem -o "$DS_ROOT" \
        && chmod 600 "$DS_ROOT"
      FP="$(openssl pkey -pubout -in "$DS_ROOT" 2>/dev/null | openssl dgst -sha256 -c 2>/dev/null | sed 's/.*=//' || true)"
      if [[ "$FP" == "$EXPECT_FP" ]]; then
        log "root cert fingerprint verified: ${FP}"
      elif [[ -n "$FP" ]]; then
        warn "fingerprint mismatch (got ${FP}, expected ${EXPECT_FP}) — review ${DS_ROOT} before connecting"
      else
        warn "could not verify fingerprint; inspect ${DS_ROOT} manually"
      fi
    else
      warn "openssl unavailable; place the Surfshark root PEM at ${DS_ROOT} yourself"
    fi
  fi
fi

# ── 8. systemd unit ─────────────────────────────────────────────────────────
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

# ── 9. enable/start ────────────────────────────────────────────────────────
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

# ── 10. Pi-hole as tailnet DNS (opt-in) ──────────────────────────────────────
# Turns this machine into a Pi-hole-style DNS blocker for the whole tailnet.
# The final wiring (Tailscale admin console -> DNS -> nameservers) cannot be
# scripted, so the script ends with exact instructions and the machine's IP.
if [[ "$WITH_PIHOLE" -eq 1 ]]; then
  # Free port 53 for pi-hole BEFORE it starts. systemd-resolved's DNS stub
  # listener binds 127.0.0.53:53 on many images; if it is running when pi-hole
  # starts, dnsmasq cannot bind port 53 ("Address in use") and the resolver
  # never comes up — which looks exactly like "DNS cuts off the internet".
  # Disable the stub listener via a drop-in (resolved keeps running for
  # everything else) so port 53 belongs to pi-hole.
  RESOLVED_WAS_ACTIVE=0
  if command -v systemctl >/dev/null 2>&1 \
     && systemctl list-unit-files 2>/dev/null | grep -q '^systemd-resolved\.service'; then
    if systemctl is-active --quiet systemd-resolved; then
      RESOLVED_WAS_ACTIVE=1
      install -d /etc/systemd/resolved.conf.d
      printf '[Resolve]\nDNSStubListener=no\n' \
        > /etc/systemd/resolved.conf.d/90-pi-hole-disable-stub-listener.conf
      systemctl restart systemd-resolved >/dev/null 2>&1 \
        || warn "could not restart systemd-resolved; port 53 may still be held"
      log "disabled the systemd-resolved DNS stub listener (frees port 53 for pi-hole)"
    fi
  fi
  if command -v pihole >/dev/null 2>&1; then
    log "pi-hole already installed"
  else
    log "installing pi-hole (unattended, web UI on port 80)"
    PH_IFACE="$(sed -n 's/^UPSTREAM_IFACE=//p' "$ENV_FILE" 2>/dev/null | head -1)"
    if [[ -z "$PH_IFACE" ]]; then
      PH_IFACE="$(ip route show default 2>/dev/null | awk '/default/ {print $5; exit}')"
    fi
    PH_IFACE="${PH_IFACE:-eth0}"
    PIHOLE_INTERFACE="$PH_IFACE" \
    PIHOLE_DNS_1="1.1.1.1" \
    PIHOLE_DNS_2="9.9.9.9" \
    QUERY_LOGGING=false \
    INSTALL_WEB_SERVER=true \
    INSTALL_WEB_INTERFACE=true \
    PIHOLE_SKIP_OS_CHECK=true \
    curl -fsSL https://install.pi-hole.net | bash /dev/stdin --unattended \
      || warn "pi-hole install failed — install it manually, then re-run this script"
  fi
  if command -v pihole >/dev/null 2>&1; then
    # Tailnet clients arrive on tailscale0; the default LOCAL listening mode
    # would refuse them. Listen on every interface and permit all origins —
    # safe here because the host firewall keeps it tailnet-only. The pihole.toml
    # keys are indented, so match optional leading whitespace (a ^-anchored sed
    # would silently miss them and leave the default LOCAL in place).
    FTL_CONF="/etc/pihole/pihole.toml"
    if [[ -f "$FTL_CONF" ]]; then
      sed -i -E 's/^([[:space:]]*)interface[[:space:]]*=.*/\1interface = ""/' "$FTL_CONF"
      sed -i -E 's/^([[:space:]]*)listeningMode[[:space:]]*=.*/\1listeningMode = "ALL"/' "$FTL_CONF"
      pihole restartdns >/dev/null 2>&1 || systemctl restart pihole-FTL >/dev/null 2>&1 || true
      log "pi-hole set to listen on all interfaces (accepts tailnet clients)"
    else
      warn "could not configure pi-hole listening; in the web UI: Settings -> DNS -> Permit all connections"
    fi
    # With the stub listener off, the host must not keep resolving through
    # 127.0.0.53. Point /etc/resolv.conf at pi-hole on loopback so this machine
    # keeps working DNS and resolves through pi-hole.
    if [[ "$RESOLVED_WAS_ACTIVE" -eq 1 ]]; then
      if [[ -L /etc/resolv.conf ]] || grep -q '127\.0\.0\.53' /etc/resolv.conf 2>/dev/null; then
        if [[ -L /etc/resolv.conf ]]; then
          rm -f /etc/resolv.conf
        fi
        printf 'nameserver 127.0.0.1\n' > /etc/resolv.conf
        log "pointed /etc/resolv.conf at pi-hole (127.0.0.1)"
      fi
    fi
    if [[ "$SKIP_PROMPTS" -eq 0 ]]; then
      read -r -s -p "Set a pi-hole web password (Enter to skip): " PH_PW; echo
      if [[ -n "$PH_PW" ]]; then
        pihole setpassword "$PH_PW" >/dev/null 2>&1 \
          && log "pi-hole web password set" \
          || warn "could not set the password; run: sudo pihole setpassword"
      else
        warn "no web password set; run: sudo pihole setpassword"
      fi
    else
      warn "set a pi-hole web password later: sudo pihole setpassword"
    fi
    PH_TS_IP="$(tailscale ip -4 2>/dev/null | head -1 || true)"
    if [[ -z "$PH_TS_IP" ]]; then
      PH_TS_IP="<the tailscale IP of this machine>"
    fi
    echo
    log "One manual step remains (Tailscale admin console, not scriptable):"
    log "  DNS -> Nameservers -> Add nameserver -> Custom -> ${PH_TS_IP}"
    log "  Save, then enable 'Override DNS servers' (keep MagicDNS on)."
    log "  Admin UI: http://<this machine's LAN IP>/admin/"
    log "  Caveats: DNS stops while this machine is off; apps with DNS-over-HTTPS on bypass it."
  fi
fi

# ── 11. web UI (opt-in) ──────────────────────────────────────────────────────
# Enables the built-in status web UI (embedded assets, no bun needed at runtime).
# Idempotent: re-running is safe; an existing WEBUI_TOKEN is kept so previously
# issued tokens keep working.
if [[ "$WITH_WEBUI" -eq 1 ]]; then
  if grep -qE '^WEBUI_ENABLED=' "$ENV_FILE"; then
    sed -i 's|^WEBUI_ENABLED=.*|WEBUI_ENABLED=true|' "$ENV_FILE"
  else
    printf 'WEBUI_ENABLED=true\n' >> "$ENV_FILE"
  fi
  if ! grep -qE '^WEBUI_TOKEN=.+' "$ENV_FILE"; then
    TOKEN="$(openssl rand -hex 16 2>/dev/null || head -c 16 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    if [[ -n "$TOKEN" ]]; then
      sed -i "s|^WEBUI_TOKEN=.*|WEBUI_TOKEN=${TOKEN}|" "$ENV_FILE"
      log "generated WEBUI_TOKEN (bearer auth enabled for the web UI)"
    else
      warn "could not generate WEBUI_TOKEN; set one in ${ENV_FILE} to protect the web UI"
    fi
  else
    log "keeping existing WEBUI_TOKEN"
  fi
  chmod 600 "$ENV_FILE" || true
  if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet "$UNIT_NAME" 2>/dev/null; then
    systemctl restart "$UNIT_NAME" >/dev/null 2>&1 \
      && log "restarted ${UNIT_NAME} to apply the web UI settings" \
      || warn "could not restart ${UNIT_NAME}; restart it to serve the web UI"
  fi
  WEBUI_BIND_VAL="$(sed -n 's/^WEBUI_BIND=//p' "$ENV_FILE" | head -1)"
  WEBUI_PORT="${WEBUI_BIND_VAL##*:}"
  # Serve the web UI over HTTPS on the tailnet via tailscale serve (this
  # script already requires root, so no extra sudo needed). Port 8443, not
  # 443: pi-hole-FTL owns 80/443 on this machine. Idempotent — serve config
  # for a port is a single override, so re-running just replaces it.
  if command -v tailscale >/dev/null 2>&1; then
    if tailscale serve --bg --https=8443 "http://localhost:${WEBUI_PORT}" >/dev/null 2>&1; then
      log "serving web UI over the tailnet: https://<this machine's tailscale IP>:8443"
    else
      warn "tailscale serve failed (is tailscaled up?); UI stays http:// on the LAN only"
    fi
  fi
  LAN_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
  echo
  log "web UI enabled — open http://${LAN_IP:-<this machine>}:${WEBUI_PORT}"
  log "  bearer token: WEBUI_TOKEN in ${ENV_FILE} (send as Authorization: Bearer <token>)"
  log "  note: WEBUI_BIND defaults to 0.0.0.0 (LAN-reachable). To keep it tailnet-only,"
  log "  set WEBUI_BIND=<this machine's tailscale IP>:${WEBUI_PORT} or firewall the port."
fi

log "setup complete"