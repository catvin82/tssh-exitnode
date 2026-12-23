// Shapes of the JSON returned by the tsshd web UI listener
// (crates/tsshd/src/{daemon,api}.rs). Keep in sync with the Rust views:
// `StatusSnapshot`, `LocationView`, `PiholeSummary` and the SSE payload.

export interface TunnelView {
  phase: string;
  /** Selected `TUNNEL_BACKEND` implementation (`wg-quick` or `dausos`). */
  backend: string;
  interface: string;
  active_location: string | null;
  consecutive_failures: number;
  restarts: number;
  last_error: string | null;
}

export interface TailscaleView {
  phase: string;
  hostname: string;
  tailnet_ip: string | null;
  advertise_exit_node: boolean;
  last_error: string | null;
}

export interface FailoverView {
  enabled: boolean;
  threshold_seconds: number;
  health_interval_seconds: number;
  unhealthy_for_ms: number | null;
  restart_count: number;
  last_restart_ms: number | null;
}

export interface FirewallView {
  mode: string;
  tailnet_interface: string;
  egress_interface: string;
  upstream_interface: string;
}

export interface LocationView {
  id: string;
  name: string;
  country: string | null;
  active: boolean;
}

export interface StatusSnapshot {
  ok: boolean;
  version: string;
  uptime_seconds: number;
  egress: string;
  egress_enabled: boolean;
  tunnel: TunnelView;
  tailscale: TailscaleView;
  kill_switch: boolean;
  failover: FailoverView;
  firewall: FirewallView;
  locations: LocationView[];
  active_location: string | null;
  /** Current dausos server (`host:port`), only when `TUNNEL_BACKEND=dausos`. */
  dausos_server: string | null;
  bypass_warning: boolean;
  warnings: string[];
  status_bind: string | null;
  state_file: string;
  updated_at: number;
}

/** `GET /api/locations` envelope. */
export interface LocationsResponse {
  ok: boolean;
  active: string | null;
  locations: LocationView[];
}

/** Query tallies from the Pi-hole summary (omitted when logging is off). */
export interface PiholeQueries {
  total: number;
  blocked: number;
  percent_blocked: number;
}

/** `GET /api/pihole`: read-only summary; `available: false` when absent. */
export interface PiholeSummary {
  available: boolean;
  version?: string;
  ftl_running?: boolean;
  domains_being_blocked?: number;
  gravity_last_update?: number;
  adlists?: number;
  upstreams?: string[];
  queries?: PiholeQueries;
}

/** One `{status, pihole}` pair pushed over `GET /api/events` (SSE). */
export interface EventPayload {
  status: StatusSnapshot;
  pihole: PiholeSummary;
}