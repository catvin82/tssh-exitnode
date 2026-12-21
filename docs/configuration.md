# Configuration

All `tsshd` settings are environment variables. They can come from the process environment or an `.env`-style file read from the working directory (or the path in `DOTENV_PATH`). Variables already present in the environment override `.env` values; unknown keys are ignored. The setup script writes `/etc/tsshd.env` (mode 600) and the systemd unit loads it via `EnvironmentFile`.

Placeholder values only — never commit real keys.

## Variable reference

| Variable | Required | Default | Notes |
|---|---|---|---|
| `TS_AUTHKEY` | recommended | — | Tailscale pre-auth key. Omit if `tailscaled` is already logged in or you log in manually via `tailscale up`. |
| `TS_HOSTNAME` | no | `exitnode` | Hostname shown in the tailnet. |
| `SURFSHARK_PRIVATE_KEY` | recommended | — | WireGuard private key for the egress configs. Never logged. `tsshd generate-key` prints a fresh pair. |
| `KILL_SWITCH` | no | `true` | When true, clients lose internet if the egress tunnel is down or toggled off. |
| `FAILOVER` | no | `true` | Watchdog restarts the egress tunnel after `FAILOVER_AFTER` seconds unhealthy. |
| `FAILOVER_AFTER` | no | `120` | Seconds of continuous unhealthiness before failover. |
| `HEALTH_INTERVAL` | no | `10` | Seconds between egress health probes. |
| `DATA_DIR` | no | `/var/lib/tsshd` | Persistent state: `state.json`, cached configs in `configs/`. |
| `STATUS_PORT` | no | `8787` | JSON API port (must be ≥ 1024). Bound to the tailnet IPv4 only. |
| `WEBUI_ENABLED` | no | `false` | Serve the read-only web UI on `WEBUI_BIND`. |
| `WEBUI_BIND` | no | `0.0.0.0:8787` | Web UI listener (`HOST:PORT`). Use `127.0.0.1:8787` to keep it host-local. |
| `WEBUI_TOKEN` | no | — | Optional bearer token; when set, every web UI request needs `Authorization: Bearer <token>`. Empty = no auth. |
| `EGRESS_IFACE` | no | `wg0` | Tunnel interface name (configs are staged as `<EGRESS_IFACE>.conf` before `wg-quick up`; dausos `tun_name` must match). |
| `TAILNET_IFACE` | no | `tailscale0` | Tailnet interface name. |
| `UPSTREAM_IFACE` | no | `eth0` | Internet-facing NIC used when bypassing the tunnel. |
| `TAILSCALE_BIN` | no | `tailscale` | CLI for `tailscale ip -4` / `tailscale up`. |
| `WG_QUICK_BIN` | no | `wg-quick` | WireGuard quick binary. |
| `TUNNEL_BACKEND` | no | `wg-quick` | `wg-quick` or `dausos`; any other value fails config parsing. |
| `DAUSOS_BIN` | no | `/usr/local/bin/dausos-cli` | Only used when `TUNNEL_BACKEND=dausos`. |
| `DAUSOS_OPTIONS` | no | `/etc/dausos/options.json` | Dausos options file, mode 600. |
| `DAUSOS_AUTH` | no | `/etc/dausos/auth.json` | Dausos credentials file, mode 600. |
| `DAUSOS_PQS_ROOT` | no | `/etc/dausos/pqs-root.pem` | Dausos post-quantum root certificate. |
| `RUST_LOG` | no | `info` | Standard tracing filter; logs are JSON lines on stdout. |

## The environment file (`/etc/tsshd.env`)

Plain `KEY=VALUE` lines, one per line; `#` comments allowed. Keep it mode 600 — it holds your keys.

```bash
TS_AUTHKEY=tskey-auth-xxxxxxxxxxxx
TS_HOSTNAME=exitnode
SURFSHARK_PRIVATE_KEY=<base64 from tsshd generate-key>
KILL_SWITCH=true
FAILOVER=true
DATA_DIR=/var/lib/tsshd
STATUS_PORT=8787
WEBUI_ENABLED=false
WEBUI_BIND=0.0.0.0:8787
WEBUI_TOKEN=
# EGRESS_IFACE=wg0
# TAILNET_IFACE=tailscale0
# UPSTREAM_IFACE=eth0
```

After editing, restart the service: `sudo systemctl restart tsshd`. Check what resolved (secrets are not printed) with `sudo -E tsshd validate-config`.

## Surfshark WireGuard location configs

One plain wg-quick `.conf` per location under `<DATA_DIR>/configs/`, named `<id>.conf` (the id is what the API and `/locations/<id>` use). Optional comment headers are displayed by the API:

```ini
# Name: Tokyo
# Country: JP

[Interface]
PrivateKey = <same keypair as SURFSHARK_PRIVATE_KEY>
Address = 10.x.y.z/32
Table = off
DNS = 1.1.1.1

[Peer]
PublicKey = <surfshark endpoint pubkey>
Endpoint = <host:port>
AllowedIPs = 0.0.0.0/0
```

Rules that matter:

* **Do not put `Name =` in `[Interface]`.** wg-quick forwards unknown keys to `wg setconf`, which fails with `Line unrecognized` and the tunnel never comes up. The daemon stages the selected config as `<EGRESS_IFACE>.conf`, so the device is always named exactly `EGRESS_IFACE` regardless of the file's name.
* **The `[Interface] PrivateKey` must be the same keypair as `SURFSHARK_PRIVATE_KEY`** in `/etc/tsshd.env`, or Surfshark rejects the handshake.
* Download configs from your Surfshark account (Manual/Advanced config download, or their API). The setup script prompts for one `.conf` path and installs it as `default.conf`; drop extra locations into the configs dir any time.

## Dausos files (`/etc/dausos`, all mode 600)

| File | Purpose |
|---|---|
| `options.json` | dausos-cli client options (strict: unknown fields are rejected) |
| `auth.json` | Surfshark service credentials: `{"username": "...", "password": "..."}`. These are NOT your email login: in the dashboard open Account -> Manual setup and use the username/password pair shown in the **OpenVPN or IKEv2** view (the WireGuard view only shows server/key data). The setup script (`--dausos`) prompts for them and writes this file |
| `pqs-root.pem` | Surfshark's post-quantum root certificate; the only trust anchor dausos uses (system roots are never consulted) |

`options.json` requirements enforced by `tsshd`:

* `"firewall": false` — tsshd owns the iptables kill-switch/NAT chains (`TSSHD-FWD`/`TSSHD-NAT`); a second firewall would fight them.
* `"tun_name"` equal to `EGRESS_IFACE` (default `wg0`) — the daemon probes and routes exactly that device, so the TUN dausos creates must carry that name.

`options.json` also requires `pqs_root_file` (point it at your `pqs-root.pem`) and `shared_aead_label`. Typical Surfshark values: `server_hostname` like `us-lax.prod.surfshark.com`, `server_port` `17000`, `alpn` `["dausos-pq/1"]`.

Health for this backend = child process alive **and** the TUN interface present; there is no `wg show` peer check.

## State files (`<DATA_DIR>`)

* `state.json` — egress toggle, last location, location list, bypass warning flag (atomic write via temp file + rename).
* `configs/<id>.conf` — cached WireGuard configs, kept owner-only; `# Name:` / `# Country:` comments are shown by the API.
* `run/<EGRESS_IFACE>.conf` — transient staged copy of the active location (mode 600 in a 700 dir); recreated on every tunnel start, removed on down/shutdown. Never edit it.

Reset everything after stopping the service: `sudo systemctl stop tsshd && sudo rm -rf /var/lib/tsshd/state.json`.