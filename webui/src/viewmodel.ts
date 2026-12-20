// Pure mapping from the `/api/status` JSON snapshot to what the dashboard
// renders. Kept DOM-free so the exact display logic is unit-testable.

import { duration, healthPhrase, modeTone } from "./format";
import type { StatusSnapshot } from "./types";

/** A value the renderer prints, with `null`/`undefined`/`""` meaning "—". */
export type DisplayValue = string | number | null | undefined;

export interface LocationRow {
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
  warnings: string[];

  version: DisplayValue;
  stateFile: DisplayValue;
  statusBind: string;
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
    active: loc.active === true,
    tag: loc.active ? "active" : loc.country || "backup",
    name: loc.name || loc.id,
  }));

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
    warnings: status.warnings || [],

    version: status.version,
    stateFile: status.state_file,
    statusBind: status.status_bind || "tailnet IP pending",
  };
}
