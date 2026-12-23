// HTTP client for the tsshd web UI listener: the read-only snapshot plus the
// action, locations, Pi-hole and SSE endpoints added for the dashboard.

import type { LocationsResponse, PiholeSummary, StatusSnapshot } from "./types";

/** sessionStorage key holding the WEBUI_TOKEN entered on the login page. */
export const TOKEN_STORAGE_KEY = "tsshd_webui_token";
/** Read-only snapshot endpoint served by the web UI listener. */
export const STATUS_ENDPOINT = "/api/status";
/** Read-only Pi-hole summary endpoint (`{"available": false}` when absent). */
export const PIHOLE_ENDPOINT = "/api/pihole";
/** Configured tailnet locations (`{"active", "locations"}`). */
export const LOCATIONS_ENDPOINT = "/api/locations";
/** Server-Sent Events stream of `{status, pihole}` snapshots. */
export const EVENTS_ENDPOINT = "/api/events";
/** POST endpoint that rewrites the dausos `server_hostname`/`server_port`. */
export const DAUSOS_SERVER_ENDPOINT = "/api/dausos/server";
/**
 * Polling cadence of the dashboard, in milliseconds. `main.ts` passes the
 * literal `5000` to `setInterval` itself (the built artifact is asserted on
 * verbatim by the Rust asset test); keep the two in sync. SSE pushes on top
 * of this as the fast path; polling stays as the fallback.
 */
export const POLL_INTERVAL_MS = 5000;

/** The daemon rejected (or is missing) the bearer token. */
export class UnauthorizedError extends Error {
  constructor() {
    // Same wording the page showed before the TypeScript port.
    super("unauthorized: reload and enter the WEBUI_TOKEN again");
    this.name = "UnauthorizedError";
  }
}

/** Request headers for the JSON API: JSON accept plus optional bearer token. */
export function statusHeaders(token: string): Record<string, string> {
  const headers: Record<string, string> = { accept: "application/json" };
  if (token) {
    headers["authorization"] = "Bearer " + token;
  }
  return headers;
}

/**
 * Pull the daemon's `{"ok": false, "error": "..."}` message out of a failed
 * response, falling back to the bare HTTP status.
 */
async function readErrorMessage(response: Response): Promise<string> {
  try {
    const body = (await response.json()) as { error?: unknown };
    if (body && typeof body.error === "string" && body.error !== "") {
      return body.error;
    }
  } catch {
    // Not JSON (or already consumed): fall through to the status code.
  }
  return "HTTP " + response.status;
}

/**
 * Fetch one status snapshot. A 401/403 surfaces as {@link UnauthorizedError}
 * so the caller can drop the stale token; any other non-2xx is a plain Error.
 */
export async function requestStatus(
  token: string,
  fetchImpl: typeof fetch = fetch,
): Promise<StatusSnapshot> {
  const response = await fetchImpl(STATUS_ENDPOINT, {
    headers: statusHeaders(token),
    cache: "no-store",
  });
  if (response.status === 401 || response.status === 403) {
    throw new UnauthorizedError();
  }
  if (!response.ok) {
    throw new Error("status request failed: HTTP " + response.status);
  }
  return (await response.json()) as StatusSnapshot;
}

/** Fetch the read-only Pi-hole summary (never throws on `available: false`). */
export async function requestPihole(
  token: string,
  fetchImpl: typeof fetch = fetch,
): Promise<PiholeSummary> {
  const response = await fetchImpl(PIHOLE_ENDPOINT, {
    headers: statusHeaders(token),
    cache: "no-store",
  });
  if (response.status === 401 || response.status === 403) {
    throw new UnauthorizedError();
  }
  if (!response.ok) {
    throw new Error("pihole request failed: " + (await readErrorMessage(response)));
  }
  return (await response.json()) as PiholeSummary;
}

/** Fetch the configured tailnet locations. */
export async function requestLocations(
  token: string,
  fetchImpl: typeof fetch = fetch,
): Promise<LocationsResponse> {
  const response = await fetchImpl(LOCATIONS_ENDPOINT, {
    headers: statusHeaders(token),
    cache: "no-store",
  });
  if (response.status === 401 || response.status === 403) {
    throw new UnauthorizedError();
  }
  if (!response.ok) {
    throw new Error("locations request failed: " + (await readErrorMessage(response)));
  }
  return (await response.json()) as LocationsResponse;
}

/**
 * POST one of the action endpoints (`/api/egress/toggle|on|off`,
 * `/api/restart`, `/api/refresh`, `/api/locations/{id}`). The daemon answers
 * with the fresh status snapshot; failures carry the `{"ok": false, "error"}`
 * message.
 */
export async function postAction(
  path: string,
  token: string,
  fetchImpl: typeof fetch = fetch,
): Promise<StatusSnapshot> {
  const response = await fetchImpl(path, {
    method: "POST",
    headers: statusHeaders(token),
    cache: "no-store",
  });
  if (response.status === 401 || response.status === 403) {
    throw new UnauthorizedError();
  }
  if (!response.ok) {
    throw new Error(await readErrorMessage(response));
  }
  return (await response.json()) as StatusSnapshot;
}

/**
 * POST the dausos server switch: the daemon rewrites `server_hostname` and
 * `server_port` in its options file (other fields preserved) and restarts the
 * supervised tunnel when the backend is dausos and egress is on.
 */
export async function postDausosServer(
  hostname: string,
  port: number,
  token: string,
  fetchImpl: typeof fetch = fetch,
): Promise<StatusSnapshot> {
  const response = await fetchImpl(DAUSOS_SERVER_ENDPOINT, {
    method: "POST",
    headers: { ...statusHeaders(token), "content-type": "application/json" },
    body: JSON.stringify({ hostname, port }),
    cache: "no-store",
  });
  if (response.status === 401 || response.status === 403) {
    throw new UnauthorizedError();
  }
  if (!response.ok) {
    throw new Error(await readErrorMessage(response));
  }
  return (await response.json()) as StatusSnapshot;
}

/**
 * EventSource URL for `/api/events`. EventSource cannot set an Authorization
 * header, so the token rides along as `?token=` (compared server-side with
 * the same constant-time helper as the bearer token).
 */
export function eventsUrl(token: string): string {
  return token
    ? EVENTS_ENDPOINT + "?token=" + encodeURIComponent(token)
    : EVENTS_ENDPOINT;
}

/** Fetch `/` (the protected page) with a bearer token for the login flow. */
export async function fetchProtectedPage(
  token: string,
  fetchImpl: typeof fetch = fetch,
): Promise<string> {
  const response = await fetchImpl("/", {
    headers: { authorization: "Bearer " + token },
    cache: "no-store",
  });
  if (response.status === 401 || response.status === 403) {
    throw new Error("wrong token");
  }
  if (!response.ok) {
    throw new Error("HTTP " + response.status);
  }
  return response.text();
}