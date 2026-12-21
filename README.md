# tssh-exitnode

A Rust control daemon (`tsshd`) and setup tooling for a **Tailscale exit node whose
internet egress is routed through Surfshark WireGuard**. The host joins your
tailnet with `tailscaled`, advertises itself as an exit node, and bridges
client traffic into a WireGuard tunnel (`wg-quick`). The daemon also offers a
small JSON status API bound **only to the tailnet IP**.

Architecture is inspired by [tailscale-surfshark](https://github.com/ben4523/tailscale-surfshark),
but written from scratch in Rust with a pure-logic core crate and a thin daemon.

## Architecture

```
                    tailnet
   ┌─────────────┐   client    ┌──────────────────── Orange Pi 5 / Linux ────────────────────┐
   │  laptop /   │────────────▶│ tailscaled  ──▶  tailscale0 (100.64.0.0/10)                  │
   │  phone ...  │  exit node  │       │                                                      │
   └─────────────┘             │       ▼                                                      │
                               │   iptables NAT + FORWARD  (chains TSSHD-FWD / TSSHD-NAT)     │
                               │       │                                                      │
                               │       ▼                                                      │
                               │   wg0 / dausos (Surfshark WireGuard) ──▶ eth0 ──▶ ISP ──▶ 🌍 │
                               │                                                              │
                               │   tsshd (supervisor + watchdog + JSON API on tailnet IP)     │
                               └──────────────────────────────────────────────────────────────┘
```

Traffic flow: `client → tailscale0 → iptables FORWARD/NAT → wg0 → internet`.

### What runs

* **`tailscaled`** — spawned by `tsshd`, brought up once with
  `tailscale up --advertise-exit-node --hostname=…`. The daemon discovers the
  tailnet IPv4 with `tailscale ip -4` and uses it as the only bind address for
  the status API.
* **Egress tunnel** — `wg-quick up/down` through a `TunnelBackend`
  abstraction (`WgQuickBackend` is the v1 implementation so a `dausos-cli`
  backend can be dropped in later). `wg-quick` names the kernel device after
  the config *file name*, so before every `up` the selected
  `<data_dir>/configs/<location>.conf` is staged (mode 0600) as
  `<data_dir>/run/<EGRESS_IFACE>.conf`; the device is therefore always exactly
  `EGRESS_IFACE` (default `wg0`), whatever the location file is called.
* **Firewall** — `tsshd` owns two dedicated iptables chains, `TSSHD-FWD`
  (filter) and `TSSHD-NAT` (nat), hooked once from `FORWARD`/`POSTROUTING`.
  Every reconcile flushes and repopulates them, so rules are always idempotent
  and never duplicated.
* **Watchdog** — a pure timing decision (unit-tested in `tsshd-core`) observes
  egress health every `HEALTH_INTERVAL` seconds. After `FAILOVER_AFTER`
  seconds (default **120 s**) of continuous unhealthiness, `tsshd` restarts the
  egress tunnel and, when several configs are cached, rotates to the next
  backup location. A cooldown prevents restart storms.

### Kill switch and bypass

| Situation | `KILL_SWITCH=true` (default) | `KILL_SWITCH=false` |
|---|---|---|
| Egress On, tunnel healthy | `active`: tailnet → wg0 NAT | `active`: tailnet → wg0 NAT |
| Egress On, tunnel down | `blocked`: clients have **no internet** | `bypass`: clients NAT out of `eth0`; warning banner in status |
| Egress toggled Off | `blocked`: clients have **no internet** | `bypass`: clients NAT out of `eth0`; warning banner in status |

The status API always reports the active mode under `firewall.mode` and puts a
human-readable warning under `warnings[]`.

## Workspace layout

```
crates/
  tsshd-core/   pure logic, zero I/O, unit-tested
    config       .env / env-var parsing and validation
    state        state.json schema, toggles, location selection
    firewall     iptables rule generation as strings (Active/Blocked/Bypass/Off)
    watchdog     failover timing decisions and rotation
  tsshd/        the daemon binary
    daemon       shared state, transitions, firewall reconciliation
    tailscale    tailscaled child supervisor + `tailscale` CLI helpers
    egress       wg-quick tunnel backend and health probing
    api          hyper HTTP/1 JSON API + optional LAN web UI listener
  tsshd/assets/  generated web UI HTML embedded via include_str! (do not edit)
webui/          Bun + TypeScript source for the web UI (development-time only)
  src/           typed modules: api, format, viewmodel, render, token, main, login
  templates/     HTML shells with placeholders for the CSS and bundled JS
  scripts/       build.ts (bun build -> inline JS/CSS -> crates/tsshd/assets/)
setup.sh        idempotent host setup (tailscale, wireguard-tools, unit)
.env.example    all supported environment variables
```

## Configuration

Environment variables can be provided in the process environment or an `.env`
file read from the working directory (or `DOTENV_PATH`). Variables already in
the environment override `.env` values. Unknown keys are ignored.

| Variable | Required | Default | Notes |
|---|---|---|---|
| `TS_AUTHKEY` | recommended | — | Tailscale pre-auth key. Omit if `tailscaled` is already logged in or you plan to log in manually via `tailscale up`. |
| `TS_HOSTNAME` | no | `exitnode` | Hostname shown in the tailnet. |
| `SURFSHARK_PRIVATE_KEY` | recommended | — | WireGuard private key for the egress configs (surfshark). Never logged. |
| `KILL_SWITCH` | no | `true` | When true, clients lose internet if the egress tunnel is down or toggled off. |
| `FAILOVER` | no | `true` | When true, the watchdog restarts the egress tunnel after `FAILOVER_AFTER` seconds unhealthy. |
| `FAILOVER_AFTER` | no | `120` | Seconds of continuous egress unhealthiness before failover. |
| `HEALTH_INTERVAL` | no | `10` | Seconds between egress health probes. |
| `DATA_DIR` | no | `/var/lib/tsshd` | Persistent state: `state.json`, cached configs in `configs/`. |
| `STATUS_PORT` | no | `8787` | Port for the JSON API (must be ≥ 1024). Bound to the tailnet IPv4 only. |
| `WEBUI_ENABLED` | no | `false` | Serve the read-only [web UI](#web-ui) on `WEBUI_BIND` (LAN reachable, separate listener). |
| `WEBUI_BIND` | no | `0.0.0.0:8787` | Address for the web UI listener (`HOST:PORT`). Use `127.0.0.1:8787` to keep it host-local. |
| `WEBUI_TOKEN` | no | — | Optional bearer token. When set, every web UI request needs `Authorization: Bearer <token>`. Empty = no auth. |
| `EGRESS_IFACE` | no | `wg0` | Name of the tunnel interface (the actual kernel device; configs are staged as `<EGRESS_IFACE>.conf` before `wg-quick up`). |
| `TAILNET_IFACE` | no | `tailscale0` | Name of the tailnet interface. |
| `UPSTREAM_IFACE` | no | `eth0` | Internet-facing NIC used when bypassing the tunnel. |
| `TAILSCALE_BIN` | no | `tailscale` | CLI used for `tailscale ip -4` / `tailscale up`. |
| `WG_QUICK_BIN` | no | `wg-quick` | WireGuard quick binary. |
| `TUNNEL_BACKEND` | no | `wg-quick` | Egress tunnel backend: `wg-quick` or `dausos`. Any other value fails config parsing. |
| `DAUSOS_BIN` | no | `/usr/local/bin/dausos-cli` | `dausos-cli` binary (only used when `TUNNEL_BACKEND=dausos`). |
| `DAUSOS_OPTIONS` | no | `/etc/dausos/options.json` | Dausos options file, mode 600 (see [Dausos backend](#dausos-backend)). |
| `DAUSOS_AUTH` | no | `/etc/dausos/auth.json` | Dausos auth file, mode 600. |
| `DAUSOS_PQS_ROOT` | no | `/etc/dausos/pqs-root.pem` | Dausos post-quantum root certificate. |
| `RUST_LOG` | no | `info` | Standard tracing filter. Logs are JSON lines on stdout. |

Placeholder values only — never commit real keys.

## Dausos backend

By default the egress tunnel is managed with `wg-quick up/down <file>` (one-shot
commands per transition). Setting `TUNNEL_BACKEND=dausos` switches to a
long-running `dausos-cli` child process supervised by `tsshd`:

```bash
TUNNEL_BACKEND=dausos
DAUSOS_BIN=/usr/local/bin/dausos-cli        # default
DAUSOS_OPTIONS=/etc/dausos/options.json     # default
DAUSOS_AUTH=/etc/dausos/auth.json           # default
DAUSOS_PQS_ROOT=/etc/dausos/pqs-root.pem    # default
```

Expected files:

| Path | Mode | Purpose |
|---|---|---|
| `/etc/dausos/options.json` | `600` | Dausos client options. |
| `/etc/dausos/auth.json` | `600` | Dausos credentials. |
| `/etc/dausos/pqs-root.pem` | `600` | Post-quantum root certificate. |

`tsshd validate-config` prints the selected backend and, for `dausos`, warns
when `DAUSOS_OPTIONS` / `DAUSOS_AUTH` are missing or not mode `600`.

**`options.json` requirements.**

* `"firewall": false` — `tsshd` owns the iptables kill-switch/NAT chains
  (`TSSHD-FWD` / `TSSHD-NAT`); a second firewall would fight them.
* `"tun_name"` equal to `EGRESS_IFACE` (default `wg0`) — the daemon probes
  and the firewall matches exactly `EGRESS_IFACE`, so the TUN device dausos
  creates must carry that name.

**Building `dausos-cli`.** It is not vendored here. Build it on the target host
(an ARM board such as the Orange Pi 5) with Go, then install the binary at
`DAUSOS_BIN`:

```bash
go build -o /usr/local/bin/dausos-cli ./cmd/dausos-cli   # in the dausos source tree
sudo install -m 755 dausos-cli /usr/local/bin/dausos-cli
sudo install -d -m 700 /etc/dausos
# place options.json / auth.json / pqs-root.pem, then:
sudo chmod 600 /etc/dausos/options.json /etc/dausos/auth.json /etc/dausos/pqs-root.pem
```

**Lifecycle.** `up` spawns
`<DAUSOS_BIN> -options <DAUSOS_OPTIONS> -auth <DAUSOS_AUTH>` with stdin piped
(reserved for future reconnect/stats commands), stdout/stderr going to the
journal, and `kill_on_drop(true)`, then waits for `<EGRESS_IFACE>` to appear.
`probe` reports healthy only while that child is still alive (`try_wait`) **and**
the interface exists; there is no `wg show` peer check for this backend. `down`
kills and reaps the child, then removes the staged config. The daemon still
stages the selected location config as `<DATA_DIR>/run/<EGRESS_IFACE>.conf`
(mode 600) before spawning.

## Build and test

```bash
cargo build --workspace
cargo test --workspace
```

The unit suites cover:

* config parsing: defaults, booleans, `.env` syntax, port/seconds validation,
  and the tailnet-only bind address check (`100.64.0.0/10`);
* state: defaults, egress toggle round-trip, location selection and repair,
  atomic `state.json` persistence, corrupt-file handling;
* firewall rule generation for all four modes, interface-name validation, hook
  and teardown commands;
* watchdog: the exact 2-minute threshold, streak reset on recovery, cooldown,
  backup rotation, and reset semantics;
* web UI: the embedded page is self-contained (no external assets, built from
  `webui/` by Bun at development time), the HTML route answers with `text/html`
  under a locked-down CSP, `/api/status` returns the snapshot, and a configured
  `WEBUI_TOKEN` is enforced on the page and on every JSON request (while the
  tailnet status API stays JSON-only). `cd webui && bun test` covers the UI
  TypeScript logic (view model, formatting, token storage, bearer headers) and
  checks the generated artifacts.

## Prerequisites on a minimal Debian/Armbian install

A fresh minimal image has no C toolchain, so `cargo build` fails with
`error: linker cc not found`. Install the build deps first:

```bash
sudo apt update
sudo apt install -y build-essential pkg-config libssl-dev git curl
```

`build-essential` provides `cc`/`gcc` (the linker rustc needs); `pkg-config`
and `libssl-dev` cover crates that link against system libraries. After that,
`cargo build --workspace --release` works on the board.

Security before first run: change the default image password (`passwd`), and
either disable sshd (`sudo systemctl disable --now ssh`) or set
`PasswordAuthentication no` in `/etc/ssh/sshd_config` with key-only access.

## Getting the two secrets

**TS_AUTHKEY** — from your tailnet, not from anywhere in this repo:

1. Go to login.tailscale.com → Settings → Keys.
2. Click *Generate auth key*, give it a name, pick an expiration, and tag it
   `tag:exit-node` so the ACL can reference it.
3. Make sure the tailnet policy grants exit-node approval for that tag
   (`autoApprovers.exitNodes`), or approve the Pi manually in the admin console
   after it joins.

**SURFSHARK_PRIVATE_KEY** — generated locally by the daemon, not taken from
your Surfshark account:

```bash
./target/release/tsshd generate-key
# prints a fresh WireGuard keypair, e.g.:
#   SURFSHARK_PRIVATE_KEY=<base64>
```

Paste the printed private value into `/etc/tsshd.env` as `SURFSHARK_PRIVATE_KEY`.
Both values are secrets: keep `/etc/tsshd.env` at mode 600 and never commit it.

## Setup on the target host (Orange Pi 5, Debian/Ubuntu/Arch family)

One command does everything: `setup.sh` installs the packages, tailscale and
Rust toolchain if missing, builds tsshd, writes the systemd unit, generates the
WireGuard keypair, prompts for your secrets, and installs a Surfshark location
config — then starts the service once `TS_AUTHKEY` is filled in. Add `--dausos`
to also install Go and build the pinned dausos-cli on the board.

```bash
git clone https://github.com/catvin82/tssh-exitnode.git tssh-exitnode
cd tssh-exitnode
sudo ./setup.sh            # or: sudo ./setup.sh --dausos
```

What the script handles for you:

* build deps (`build-essential`, `pkg-config`, `libssl-dev`), tailscale, rustup
* `cargo build --workspace --release` → `/usr/local/bin/tsshd`
* web UI assets — rebuilt with bun if present; otherwise the committed assets
  are embedded in the binary (bun is never needed at runtime)
* `/etc/tsshd.env` template (mode 600), `SURFSHARK_PRIVATE_KEY` generated
* prompts: paste your **TS_AUTHKEY** and the path to a Surfshark `.conf`
* systemd unit + enable/start once `TS_AUTHKEY` is set

Everything is idempotent — re-running just fills in what's missing. With
`--dausos`, also place `options.json` / `auth.json` / `pqs-root.pem` under
`/etc/dausos` (mode 600) as the script instructs; `auth.json` holds your
Surfshark account credentials and is written by you, never by the script.

To start manually later: `sudo systemctl enable --now tsshd`, then watch with
`journalctl -u tsshd -f`. Extra locations are just more `<id>.conf` files
dropped into `/var/lib/tsshd/configs/`; each must use the same keypair as
`SURFSHARK_PRIVATE_KEY` or Surfshark rejects the handshake.

### Tailnet side

1. In the Tailscale admin generate a reusable pre-auth key (tag it, e.g.
   `tag:exit-node`, and add it to `autoApprovers.exitNode`).
2. Approve the exit node in the admin console if your ACLs require it.
3. On client devices choose **Use exit node → `exitnode`** (or your `TS_HOSTNAME`).

## Status API (tailnet only)

The listener refuses any address outside `100.64.0.0/10` and never binds
`0.0.0.0`. Identity-based auth is out of scope for v1.

| Method | Path | Description |
|---|---|---|
| GET | `/` or `/status` | Full status: egress mode, tunnel/tailscale phases, firewall mode, failover counters, locations, warnings. |
| GET | `/healthz` | Minimal liveness document. |
| GET | `/locations` | List cached location configs and the active one. |
| POST | `/toggle` | Toggle egress `on` ↔ `off` (persisted). |
| POST | `/egress/on` / `/egress/off` | Explicitly set egress mode. |
| POST | `/locations/<id>` | Switch active location; restarts the tunnel when egress is on. |
| POST | `/restart` | Restart the egress tunnel now. |
| POST | `/refresh` | Rescan `<data_dir>/configs/` for location files. |

Example (from a tailnet client):

```bash
curl http://<tailnet-ip>:8787/status
curl -X POST http://<tailnet-ip>:8787/toggle
curl -X POST http://<tailnet-ip>:8787/locations/tokyo
```

## Web UI

`WEBUI_ENABLED=true` adds a small, dark, mobile-friendly status page served
from a **second listener** on `WEBUI_BIND` (default `0.0.0.0:8787`, i.e. reachable
from your LAN). It is independent of the tailnet-only status API, so the API's
default behavior is unchanged: it still binds only to the `100.64.0.0/10`
tailnet IP, and the UI still works even when that bind is loopback-only or
tailscale is not up yet.

```bash
WEBUI_ENABLED=true
WEBUI_BIND=0.0.0.0:8787     # 127.0.0.1:8787 to keep it host-local
WEBUI_TOKEN=                # empty = no auth
```

The page refreshes itself every 5 seconds and shows:

* **Tunnel** — backend (`wg-quick` / `dausos`), health state
  (`up` / `degraded` / `down` / `starting` / `restarting` / `stopped`),
  interface, active location, restart and failure counters.
* **Tailscale** — child phase, hostname, tailnet IP, whether the exit node is
  advertised.
* **Egress interface** — firewall mode (`active` / `blocked` / `bypass` / `off`),
  device and upstream interface, kill-switch and failover settings.
* **Last error** — `tunnel.last_error`, falling back to `tailscale.last_error`.
* **Uptime**, cached locations (active one highlighted), and the
  `warnings[]` banner (kill switch / bypass / no configs / not logged in).

Endpoints on `WEBUI_BIND`:

| Method | Path | Description |
|---|---|---|
| GET | `/` | The single-page UI (HTML built from `webui/`, embedded at compile time, no external assets or CDN). |
| GET | `/api/status` | Read-only JSON snapshot the page polls. |

The UI is **read-only**: there is no toggle/restart/location-switch endpoint on
the web UI listener. Use the [status API](#status-api-tailnet-only) for actions.

### Building the web UI

The page logic lives in `webui/` as typed TypeScript modules (`src/api.ts`,
`src/format.ts`, `src/viewmodel.ts`, `src/render.ts`, `src/token.ts`, plus the
`src/main.ts` dashboard and `src/login.ts` token-form entry points). `bun build`
bundles each entry point into a single inline script that `webui/scripts/build.ts`
inlines, together with the CSS, into `crates/tsshd/assets/webui.html` and
`crates/tsshd/assets/webui_login.html`. Those two generated HTML files are what
the daemon embeds via `include_str!` — **do not edit them by hand**.

Rebuilding the UI requires [Bun](https://bun.sh/install) (install with
`curl -fsSL https://bun.sh/install | bash`); **running `tsshd` does not**: the
daemon only ships the generated HTML and never invokes Bun or Node at runtime.

```bash
cd webui
bun install            # dev dependencies only (TypeScript / @types/bun)
bun run build          # regenerate crates/tsshd/assets/webui*.html
bun test               # unit tests for the UI logic and built artifacts
bun run typecheck      # tsc --noEmit
bun scripts/build.ts --check   # fail if the committed artifacts are out of date
```

`bun run build` keeps the inline JS unminified so the asset tests in
`crates/tsshd/src/api.rs` can assert on readable identifiers
(`setInterval(fetchStatus, 5000)`); `--minify` exists for size experiments but
its output should not be committed. After rebuilding, run `cargo test` to
verify the embedded artifacts still satisfy the Rust asset tests.

**Security.** The page is plain HTTP and, with an empty `WEBUI_TOKEN`, anyone
who can reach `WEBUI_BIND` can read it — hostnames, tailnet IP, interface names,
location ids and error strings (no keys or state contents). That is fine on a
trusted single-LAN deployment and a bad idea on a shared or untrusted network.
Set `WEBUI_TOKEN` to a long random value to require
`Authorization: Bearer <token>` on **every** request, including the page itself;
the browser cannot add that header to a typed URL, so the page then first shows
a token form and keeps the token in `sessionStorage` only. Treat the token like
a password, keep `/etc/tsshd.env` mode 600, and never commit a real value.
`tsshd validate-config` warns (does not fail) when `WEBUI_ENABLED=true` and
`WEBUI_TOKEN` is empty.

### Persisted data

* `<DATA_DIR>/state.json` — egress toggle, last location, location list, bypass
  warning flag (atomic write via temp file + rename).
* `<DATA_DIR>/configs/<id>.conf` — cached WireGuard configs, kept in
  original (owner-only) form; `# Name:` / `# Country:` comments are displayed
  by the API.
* `<DATA_DIR>/run/<EGRESS_IFACE>.conf` — transient staged copy of the active
  location, created on `up` and removed on `down`/shutdown. Holding the
  private key, it is mode 0600 inside a 0700 directory. Do not edit it: it is
  overwritten on every tunnel start.

## Verification checklist

Adapted from the reference project's manual checklist:

- [ ] `cargo test --workspace` passes and `cargo build --workspace` is clean.
- [ ] `tsshd validate-config` prints the resolved configuration without secrets.
- [ ] First boot with real credentials: `journalctl -u tsshd -f` shows JSON
      `state_change` events for `tailscaled`, `tailscale`, `egress`, and
      `firewall`.
- [ ] `tailscale status` on a client shows the exit node online and
      `tailscale ping <exit-node>` reports `via DIRECT` (a relayed path can be
      UDP/firewall-limited).
- [ ] Client set to "Use exit node = `exitnode`" → `curl ifconfig.io` returns a
      Surfshark egress IP.
- [ ] Switch location via `POST /locations/<id>` → public IP changes (restart
      happens immediately).
- [ ] Toggle off (`POST /toggle` or `/egress/off`) with `KILL_SWITCH=true` →
      exit-node client loses internet; `/status` shows `firewall.mode=blocked`.
- [ ] Toggle off with `KILL_SWITCH=false` → client keeps internet through the
      upstream NIC and `/status` shows `bypass_warning=true` plus a red banner
      warning in `warnings[]`.
- [ ] Force the tunnel down (e.g. `ip link set wg0 down` or block UDP outbound)
      → after `FAILOVER_AFTER` seconds `/status` shows the watchdog restarting
      the tunnel and rotating to the next cached location.
- [ ] Reboot the host → Tailscale identity and the egress toggle/location are
      restored from `state.json` and cached configs remain intact.

## Operations

```bash
# logs (structured JSON on stdout)
journalctl -u tsshd -f

# validate configuration
sudo -E tsshd validate-config

# switch to off / on without HTTP
curl -X POST http://<tailnet-ip>:8787/egress/off

# reset state (after stopping the service)
sudo systemctl stop tsshd
sudo rm -rf /var/lib/tsshd/state.json
```

### Troubleshooting

* **API unreachable** — check `tailscale ip -4` works and the bind line in
  `journalctl -u tsshd` names the `100.x.y.z` address, not `0.0.0.0`. The
  daemon refuses to bind anything outside `100.64.0.0/10`.
* **Tunnel never comes up** — `wg-quick up <DATA_DIR>/run/<EGRESS_IFACE>.conf`
  errors are logged with `stderr`; run `tsshd validate-config` to check the
  cached configs. Every `configs/*.conf` must be a plain `[Interface]`/`[Peer]`
  wg-quick file. **Do not put `Name = wg0` (or any `Name =` key) in
  `[Interface]`**: `wg-quick` does not understand it and forwards it to
  `wg setconf`, which fails with `Line unrecognized`, so the tunnel never
  comes up. The interface name is not read from the file; the daemon stages
  the selected config as `<EGRESS_IFACE>.conf`, so the device is always named
  `EGRESS_IFACE` (default `wg0`). Only if you run `wg-quick` on a cached file
  by hand is the device named after that file (`tokyo.conf` → interface
  `tokyo`) — and that interface is not the one `tsshd` probes or routes.
* **Status shows `phase=down` / firewall `blocked` while a tunnel exists** —
  check that `EGRESS_IFACE` names the device `tsshd` staged
  (`ip link show dev <EGRESS_IFACE>`); an interface created out-of-band under
  another name (for example `tokyo`) is ignored by the probe and firewall.
* **No internet for clients after toggle off** — expected when
  `KILL_SWITCH=true`; set `KILL_SWITCH=false` to allow direct upstream bypass
  (a warning banner appears).
* **Frequent restarts** — the watchdog enforces a cooldown; inspect
  `tailscale.failover.restarts` and `tunnel.last_error` in `/status`.

## License

MIT
