# Troubleshooting & verification

## Manual verification checklist

Adapted from the reference project's manual checklist:

- [ ] `cargo test --workspace` passes and `cargo build --workspace` is clean.
- [ ] `tsshd validate-config` prints the resolved configuration without secrets.
- [ ] First boot with real credentials: `journalctl -u tsshd -f` shows JSON `state_change` events for `tailscaled`, `tailscale`, `egress`, and `firewall`.
- [ ] `tailscale status` on a client shows the exit node online and `tailscale ping <exit-node>` reports `via DIRECT` (a relayed path can be UDP/firewall-limited).
- [ ] Client set to "Use exit node = `exitnode`" → `curl ifconfig.io` returns a Surfshark egress IP.
- [ ] Switch location via `POST /locations/<id>` → public IP changes (restart happens immediately).
- [ ] Toggle off (`POST /toggle` or `/egress/off`) with `KILL_SWITCH=true` → exit-node client loses internet; `/status` shows `firewall.mode=blocked`.
- [ ] Toggle off with `KILL_SWITCH=false` → client keeps internet through the upstream NIC and `/status` shows `bypass_warning=true` plus a red banner warning in `warnings[]`.
- [ ] Force the tunnel down (e.g. `ip link set wg0 down` or block UDP outbound) → after `FAILOVER_AFTER` seconds `/status` shows the watchdog restarting the tunnel and rotating to the next cached location.
- [ ] Reboot the host → Tailscale identity and the egress toggle/location are restored from `state.json` and cached configs remain intact.

## Troubleshooting

* **API unreachable** — check `tailscale ip -4` works and the bind line in `journalctl -u tsshd` names the `100.x.y.z` address, not `0.0.0.0`. The daemon refuses to bind anything outside `100.64.0.0/10`.
* **Tunnel never comes up** — `wg-quick up <DATA_DIR>/run/<EGRESS_IFACE>.conf` errors are logged with `stderr`; run `tsshd validate-config` to check the cached configs. Every `configs/*.conf` must be a plain `[Interface]`/`[Peer]` wg-quick file. **Do not put `Name = wg0` (or any `Name =` key) in `[Interface]`** — see the [Configuration wiki](configuration.md).
* **Status shows `phase=down` / firewall `blocked` while a tunnel exists** — check that `EGRESS_IFACE` names the device `tsshd` staged (`ip link show dev <EGRESS_IFACE>`); an interface created out-of-band under another name (for example `tokyo`) is ignored by the probe and firewall.
* **No internet for clients after toggle off** — expected when `KILL_SWITCH=true`; set `KILL_SWITCH=false` to allow direct upstream bypass (a warning banner appears).
* **Frequent restarts** — the watchdog enforces a cooldown; inspect `tailscale.failover.restarts` and `tunnel.last_error` in `/status`.
* **Dausos child dies immediately** — check `journalctl -u tsshd` for dausos-cli stderr; common causes are wrong credentials in `auth.json`, files not mode 600, or an unreachable/mismatched `server_hostname`.

## Operations

```bash
# logs (structured JSON on stdout)
journalctl -u tsshd -f

# validate configuration (secrets are not printed)
sudo -E tsshd validate-config

# switch egress off / on without HTTP
curl -X POST http://<tailnet-ip>:8787/egress/off

# reset state (after stopping the service)
sudo systemctl stop tsshd
sudo rm -rf /var/lib/tsshd/state.json
```

## Distribution support

`setup.sh` installs build/runtime packages on Debian/Ubuntu (`apt`), RHEL/Fedora/Rocky (`dnf`; `wireguard-tools` needs EPEL — the script tells you if it's missing) and Arch (`pacman`). Rust comes from rustup, tailscale from its official install script, Go (for `--dausos`) from go.dev — all distro-independent.