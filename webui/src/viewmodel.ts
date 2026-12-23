// Pure mapping from the `/api/status` and `/api/pihole` JSON to what the
// dashboard renders. Kept DOM-free so the exact display logic is unit-testable.

import { duration, formatCount, formatUnix, healthPhrase, modeTone } from "./format";
import type { PiholeSummary, StatusSnapshot } from "./types";

/** A value the renderer prints, with `null`/`undefined`/`""` meaning "—". */
export type DisplayValue = string | number | null | undefined;

export interface LocationRow {
  /** Config id used by `POST /api/locations/{id}`. */
  id: string;
  /** `active`, the country code, or `backup`. */
  tag: string;
  name: string;
  active: boolean;
}

export interface DashboardViewModel {
  egressText: string;
  egressDotClass: string;
  uptimeText: string;

  tunnelBackend: DisplayValue;
  tunnelHealthText: string;
  tunnelHealthClass: string;
  tunnelInterface: DisplayValue;
  tunnelLocation: string;
  tunnelRestarts: DisplayValue;
  tunnelFailures: DisplayValue;

  tailscalePhase: DisplayValue;
  tailscalePhaseClass: string;
  tailscaleHostname: DisplayValue;
  tailscaleIp: string;
  tailscaleExitNode: string;

  firewallInterface: DisplayValue;
  firewallMode: string;
  firewallModeClass: string;
  firewallUpstream: DisplayValue;
  killSwitch: string;
  failover: string;

  lastError: string;
  lastErrorClass: string;

  locations: LocationRow[];
  /** Current dausos server as `host:port` (empty when not a dausos backend). */
  dausosServer: string;
  /** True when the tunnel runs on the dausos backend (server panel shows). */
  isDausos: boolean;

  warnings: string[];

  version: DisplayValue;
  stateFile: DisplayValue;
  statusBind: string;
}

/** One label/value row of the read-only Pi-hole panel. */
export interface PiholeRow {
  label: string;
  value: string;
}

export interface PiholeView {
  available: boolean;
  rows: PiholeRow[];
}

/** Prefix `base` (e.g. `big`) with a tone class for the renderer. */
function withTone(base: string, tone: string): string {
  return base + " " + tone;
}

export function buildViewModel(status: StatusSnapshot): DashboardViewModel {
  const tunnel = status.tunnel || ({} as StatusSnapshot["tunnel"]);
  const tailscale = status.tailscale || ({} as StatusSnapshot["tailscale"]);
  const firewall = status.firewall || ({} as StatusSnapshot["firewall"]);
  const failover = status.failover || ({} as StatusSnapshot["failover"]);

  const health = healthPhrase(tunnel.phase);
  const firewallMode = firewall.mode || "unknown";
  const lastError = tunnel.last_error || tailscale.last_error || "";

  const locations: LocationRow[] = (status.locations || []).map((loc) => ({
    id: loc.id,
    active: loc.active === true,
    tag: loc.active ? "active" : loc.country || "backup",
    name: loc.name || loc.id,
  }));

  const dausosServer = status.dausos_server || "";

  return {
    egressText: "egress " + (status.egress || "?"),
    egressDotClass: "dot " + (status.egress_enabled === true ? "ok" : "off"),
    uptimeText: "uptime " + duration(status.uptime_seconds),

    tunnelBackend: tunnel.backend,
    tunnelHealthText: health.text,
    tunnelHealthClass: withTone("big", health.tone),
    tunnelInterface: tunnel.interface,
    tunnelLocation: tunnel.active_location || status.active_location || "none",
    tunnelRestarts: tunnel.restarts,
    tunnelFailures: tunnel.consecutive_failures,

    tailscalePhase: tailscale.phase,
    tailscalePhaseClass: withTone("big", tailscale.tailnet_ip ? "ok" : "warn"),
    tailscaleHostname: tailscale.hostname,
    tailscaleIp: tailscale.tailnet_ip || "not joined",
    tailscaleExitNode: tailscale.advertise_exit_node ? "advertised" : "no",

    firewallInterface: firewall.egress_interface || tunnel.interface,
    firewallMode,
    firewallModeClass: withTone("big", modeTone(firewallMode)),
    firewallUpstream: firewall.upstream_interface,
    killSwitch: status.kill_switch ? "armed" : "off",
    failover: failover.enabled
      ? "after " +
        failover.threshold_seconds +
        "s, probe " +
        failover.health_interval_seconds +
        "s"
      : "disabled",

    lastError: lastError,
    lastErrorClass: lastError ? "error" : "muted",

    locations,
    dausosServer,
    isDausos: dausosServer !== "" || tunnel.backend === "dausos",

    warnings: status.warnings || [],

    version: status.version,
    stateFile: status.state_file,
    statusBind: status.status_bind || "tailnet IP pending",
  };
}

/**
 * Map the `/api/pihole` summary to display rows. Pi-hole is read-only here:
 * absent (`available: false`) renders a single "not detected" row; query
 * tallies are omitted when the daemon leaves them out (logging off / no data).
 */
export function buildPiholeView(pihole: PiholeSummary | null | undefined): PiholeView {
  if (!pihole || pihole.available !== true) {
    return { available: false, rows: [] };
  }
  const rows: PiholeRow[] = [];
  if (pihole.version) {
    rows.push({ label: "Version", value: pihole.version });
  }
  if (pihole.ftl_running !== undefined) {
    rows.push({ label: "FTL", value: pihole.ftl_running ? "running" : "not running" });
  }
  if (pihole.domains_being_blocked !== undefined) {
    rows.push({
      label: "Blocked domains",
      value: formatCount(pihole.domains_being_blocked),
    });
  }
  if (pihole.gravity_last_update !== undefined) {
    rows.push({ label: "Gravity updated", value: formatUnix(pihole.gravity_last_update) });
  }
  if (pihole.adlists !== undefined) {
    rows.push({ label: "Adlists", value: formatCount(pihole.adlists) });
  }
  if (pihole.upstreams && pihole.upstreams.length > 0) {
    rows.push({ label: "Upstreams", value: pihole.upstreams.join(", ") });
  }
  if (pihole.queries) {
    rows.push({
      label: "Queries",
      value:
        formatCount(pihole.queries.total) +
        " total · " +
        formatCount(pihole.queries.blocked) +
        " blocked · " +
        pihole.queries.percent_blocked +
        "%",
    });
  }
  return { available: true, rows };
}