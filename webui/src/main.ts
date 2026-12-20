// Entry point for the status dashboard: load the optional bearer token from
// sessionStorage, poll `/api/status` immediately and every 5 seconds, and
// render each snapshot (or an error banner) into the embedded markup.
//
// Built with `bun build` into the inline <script> of
// crates/tsshd/assets/webui.html; the daemon serves that file as-is.

import { UnauthorizedError, requestStatus } from "./api";
import { renderBanner, renderStatus } from "./render";
import { clearToken, loadToken } from "./token";

let token: string = loadToken();

function showError(error: unknown): void {
  const message = error instanceof Error ? error.message : String(error);
  renderBanner(document, "Cannot read status: " + message + " (retrying every 5s)");
}

// Named `fetchStatus` (not colliding with the imported API helper, which is
// aliased to `requestStatus`) so the unminified bundle keeps the readable
// `setInterval(fetchStatus, 5000)` call the Rust asset test looks for.
function fetchStatus(): void {
  requestStatus(token).then(
    (status) => {
      renderBanner(document, "");
      renderStatus(document, status);
    },
    (error: unknown) => {
      if (error instanceof UnauthorizedError) {
        // Stale/absent token: drop it so a reload goes through the login page.
        token = "";
        clearToken();
      }
      showError(error);
    },
  );
}

fetchStatus();
// 5 s cadence, same value as `POLL_INTERVAL_MS` in ./api (kept as a literal
// here so the built artifact reads literally as `setInterval(fetchStatus, 5000)`).
setInterval(fetchStatus, 5000);
