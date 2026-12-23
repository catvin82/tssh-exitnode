# tssh-exitnode

A Rust control daemon (`tsshd`) and setup tooling for a **Tailscale exit node whose internet egress is routed through Surfshark** — either plain WireGuard (`wg-quick`, default) or Surfshark's post-quantum Dausos protocol (`dausos-cli`). The host joins your tailnet, advertises itself as an exit node, bridges client traffic into the tunnel, and serves a small JSON status API (tailnet-only) plus an optional read-only web UI.

Architecture is inspired by [tailscale-surfshark](https://github.com/ben4523/tailscale-surfshark), but written from scratch in Rust with a pure-logic core crate and a thin daemon.

## Quick start (Orange Pi 5 / any Linux)

One command does everything — packages, tailscale, Rust toolchain, build, systemd unit, key generation and secret prompts:

```bash
git clone https://github.com/catvin82/tssh-exitnode.git tssh-exitnode
cd tssh-exitnode
sudo ./setup.sh            # or: sudo ./setup.sh --dausos
```

The script is idempotent; re-running fills in whatever is missing. The only things it can't do for you: paste your **TS_AUTHKEY** when prompted, and (for `--dausos`) write `/etc/dausos/auth.json` with your Surfshark account credentials yourself — the script never touches credentials beyond the prompts.

Flags: `--no-start`, `--skip-prompts`, `--repo-dir DIR`, `--dausos`, `--pihole`.

After setup: watch logs with `journalctl -u tsshd -f`, then on a client pick **Use exit node → `exitnode`** and check `curl ifconfig.io` returns a Surfshark IP.

## How it works

* **tailscaled** is supervised by `tsshd`, brought up with `--advertise-exit-node`; its tailnet IPv4 is the only bind address for the status API (binds outside `100.64.0.0/10` are refused).
* **Egress tunnel** — a `TunnelBackend`: `wg-quick` (v1 default; the selected `<data_dir>/configs/<id>.conf` is staged as `<EGRESS_IFACE>.conf` so the device name is always exact) or `dausos` (long-running supervised `dausos-cli` child).
* **Firewall** — `tsshd` owns iptables chains `TSSHD-FWD`/`TSSHD-NAT`, flushed and repopulated on every reconcile. Kill switch (`KILL_SWITCH=true`, default) blocks clients when the tunnel is down; `false` lets them bypass via the upstream NIC with a warning banner.
* **Watchdog** — probes egress health every `HEALTH_INTERVAL` seconds; after `FAILOVER_AFTER` (default 120 s) unhealthy it restarts the tunnel and rotates to the next cached location, with a cooldown against restart storms.

## Configuration

All settings are environment variables in `/etc/tsshd.env` (mode 600) or the process environment; `.env` syntax is supported. **Full variable reference, file formats and examples: [Configuration wiki](docs/configuration.md).**

Required in practice: `TS_AUTHKEY` (tailnet pre-auth key, tag it `tag:exit-node`) and `SURFSHARK_PRIVATE_KEY` (`tsshd generate-key` prints a fresh pair — the Surfshark location `.conf` files must use the same keypair). Everything else has sane defaults (`DATA_DIR=/var/lib/tsshd`, `STATUS_PORT=8787`, `EGRESS_IFACE=wg0`, …).

## Dausos backend (opt-in)

`setup.sh --dausos` installs Go and builds the pinned `dausos-cli` (tag `v1.1.0`, commit-verified) on the board, then sets `TUNNEL_BACKEND=dausos`. You place three files under `/etc/dausos` yourself, all mode 600:

| File | Contents |
|---|---|
| `options.json` | client options — `"firewall": false` (tsshd owns iptables) and `"tun_name"` = `EGRESS_IFACE` |
| `auth.json` | your Surfshark account username + password |
| `pqs-root.pem` | Surfshark's post-quantum root certificate |

`tsshd validate-config` prints the resolved config (no secrets) and warns when dausos files are missing or too open. Details in the [Configuration wiki](docs/configuration.md).

## Web UI

`WEBUI_ENABLED=true` serves a dark, mobile-friendly status page from a second listener on `WEBUI_BIND` (default LAN-reachable), independent of the tailnet-only API. Optional bearer auth via `WEBUI_TOKEN`. The page shows the status snapshot, a read-only Pi-hole summary (version, blocked domains, adlists, upstreams, query tallies — no Pi-hole controls), and location switching; when the tunnel backend is `dausos` it also offers a server switcher (`POST /api/dausos/server` rewrites `server_hostname`/`server_port` in the dausos options file and restarts the supervised tunnel). Updates stream over SSE (`GET /api/events`, `?token=` auth since EventSource cannot set headers) with the 5s `/api/status` poll as the fallback; the header pill shows `live` vs `polling`. The page is built from `webui/` (Bun + TypeScript) at development time and embedded in the binary — **bun is never needed at runtime**; `setup.sh` rebuilds assets only if bun happens to be installed. `setup.sh --webui` flips `WEBUI_ENABLED=true`, generates a bearer token into `WEBUI_TOKEN` (an existing token is kept), restarts tsshd if it is running, and prints the URL — safe to re-run.

## Status API (tailnet only)

| Method | Path | Description |
|---|---|---|
| GET | `/status`, `/healthz`, `/locations` | status snapshot, liveness, cached locations |
| POST | `/toggle`, `/egress/on`, `/egress/off` | egress on/off (persisted) |
| POST | `/locations/<id>` | switch location (restarts tunnel if on) |
| POST | `/restart`, `/refresh` | restart tunnel now, rescan configs |

## Development

```bash
cargo build --workspace && cargo test --workspace   # 60 unit tests
cd webui && bun install && bun test && bun run build  # UI logic + regenerate embedded assets
```

Workspace: `crates/tsshd-core` (pure logic: config, state, firewall rules, watchdog), `crates/tsshd` (daemon: tailscale/egress supervisors, API, web UI), `webui/` (dev-time frontend source). Troubleshooting notes and the full manual verification checklist live in the [docs/](docs/).

## License

MIT