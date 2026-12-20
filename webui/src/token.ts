// Browser-side storage for the WEBUI_TOKEN entered on the protected page.
// The token lives in sessionStorage only (cleared when the tab closes) and is
// never written to cookies or localStorage.

import { TOKEN_STORAGE_KEY } from "./api";

/** Read the saved bearer token, or `""` when none is stored. */
export function loadToken(storage: Storage = sessionStorage): string {
  return storage.getItem(TOKEN_STORAGE_KEY) || "";
}

/** Persist a bearer token for the lifetime of this tab. */
export function saveToken(token: string, storage: Storage = sessionStorage): void {
  storage.setItem(TOKEN_STORAGE_KEY, token);
}

/** Drop a token that the daemon rejected (or that belongs to a closed tab). */
export function clearToken(storage: Storage = sessionStorage): void {
  storage.removeItem(TOKEN_STORAGE_KEY);
}
