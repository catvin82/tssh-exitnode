// HTTP client for the read-only web UI listener (`GET /api/status`).

import type { StatusSnapshot } from "./types";

/** sessionStorage key holding the WEBUI_TOKEN entered on the login page. */
export const TOKEN_STORAGE_KEY = "tsshd_webui_token";
/** Read-only snapshot endpoint served by the web UI listener. */
export const STATUS_ENDPOINT = "/api/status";
/**
 * Polling cadence of the dashboard, in milliseconds. `main.ts` passes the
 * literal `5000` to `setInterval` itself (the built artifact is asserted on
 * verbatim by the Rust asset test); keep the two in sync.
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

/** Request headers for `/api/status`: JSON accept plus optional bearer token. */
export function statusHeaders(token: string): Record<string, string> {
  const headers: Record<string, string> = { accept: "application/json" };
  if (token) {
    headers["authorization"] = "Bearer " + token;
  }
  return headers;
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
