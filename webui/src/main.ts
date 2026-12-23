// Entry point for the status dashboard. Loads the optional bearer token from
// sessionStorage, then:
//   - polls `/api/status` + `/api/pihole` immediately and every 5 seconds
//     (the fallback loop and the safety net),
//   - subscribes to the `/api/events` SSE stream for ~3s push updates and an
//     honest "live" indicator (polling keeps running underneath),
//   - wires the action buttons (egress toggle, restart, location switch,
//     dausos server) which refresh instantly on success.
//
// Built with `bun build` into the inline <script> of
// crates/tsshd/assets/webui.html; the daemon serves that file as-is.

import {
  UnauthorizedError,
  eventsUrl,
  postAction,
  postDausosServer,
  requestPihole,
  requestStatus,
} from "./api";
import { renderBanner, renderPihole, renderStatus, setLive } from "./render";
import { buildPiholeView } from "./viewmodel";
import { clearToken, loadToken } from "./token";
import type { EventPayload } from "./types";

let token: string = loadToken();
/** Location ids whose switch POST is in flight (disables their buttons). */
const pendingLocations = new Set<string>();

function showError(message: string): void {
  renderBanner(document, message);
}

function dropToken(): void {
  token = "";
  clearToken();
}

function renderPiholeSummary(pihole: EventPayload["pihole"]): void {
  renderPihole(document, buildPiholeView(pihole));
}

function onUnauthorized(): void {
  dropToken();
  showError("unauthorized: reload and enter the WEBUI_TOKEN again");
}

// Named `fetchStatus` (not colliding with the imported API helper, which is
// aliased to `requestStatus`) so the unminified bundle keeps the readable
// `setInterval(fetchStatus, 5000)` call the Rust asset test looks for.
function fetchStatus(): void {
  requestStatus(token).then(
    (status) => {
      renderBanner(document, "");
      renderStatus(document, status, pendingLocations);
    },
    (error: unknown) => {
      if (error instanceof UnauthorizedError) {
        // Stale/absent token: drop it so a reload goes through the login page.
        onUnauthorized();
      } else {
        const message = error instanceof Error ? error.message : String(error);
        showError("Cannot read status: " + message + " (retrying every 5s)");
      }
    },
  );
  requestPihole(token).then(renderPiholeSummary, (error: unknown) => {
    // A pihole failure must not blank the dashboard; 401 still drops the token.
    if (error instanceof UnauthorizedError) {
      onUnauthorized();
    }
  });
}

/** Run an action POST, render the returned snapshot, refresh pihole, banner errors. */
function runAction(path: string, button: HTMLElement | null): void {
  if (button) {
    button.setAttribute("disabled", "");
  }
  postAction(path, token).then(
    (status) => {
      renderBanner(document, "");
      renderStatus(document, status, pendingLocations);
      requestPihole(token).then(renderPiholeSummary, () => undefined);
    },
    (error: unknown) => {
      if (error instanceof UnauthorizedError) {
        onUnauthorized();
      } else {
        const message = error instanceof Error ? error.message : String(error);
        showError("Action failed: " + message);
      }
    },
  ).finally(() => {
    if (button) {
      button.removeAttribute("disabled");
    }
  });
}

/** Switch the tailnet location: mark the row pending, POST, refresh on reply. */
function switchLocation(id: string, button: HTMLButtonElement): void {
  if (!id || pendingLocations.has(id)) {
    return;
  }
  pendingLocations.add(id);
  button.disabled = true;
  button.textContent = "switching…";
  postAction("/api/locations/" + encodeURIComponent(id), token).then(
    (status) => {
      renderBanner(document, "");
      renderStatus(document, status, pendingLocations);
      requestPihole(token).then(renderPiholeSummary, () => undefined);
    },
    (error: unknown) => {
      if (error instanceof UnauthorizedError) {
        onUnauthorized();
      } else {
        const message = error instanceof Error ? error.message : String(error);
        showError("Location switch failed: " + message);
      }
    },
  ).finally(() => {
    pendingLocations.delete(id);
  });
}

// One delegated listener for every location switch button (`data-loc`).
document.addEventListener("click", (event) => {
  const target = event.target;
  if (!(target instanceof HTMLElement)) {
    return;
  }
  const button = target.closest("button[data-loc]");
  if (button instanceof HTMLButtonElement) {
    switchLocation(button.getAttribute("data-loc") || "", button);
  }
});

const egressToggle = document.getElementById("egress-toggle");
if (egressToggle) {
  egressToggle.addEventListener("click", () => {
    runAction("/api/egress/toggle", egressToggle);
  });
}

const restart = document.getElementById("restart");
if (restart) {
  restart.addEventListener("click", () => {
    runAction("/api/restart", restart);
  });
}

const dausosForm = document.getElementById("dausos-form");
if (dausosForm instanceof HTMLFormElement) {
  dausosForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const hostInput = document.getElementById("dausos-host");
    const portInput = document.getElementById("dausos-port");
    const apply = document.getElementById("dausos-apply");
    if (!(hostInput instanceof HTMLInputElement) || !(portInput instanceof HTMLInputElement)) {
      return;
    }
    const hostname = hostInput.value.trim();
    const port = Number(portInput.value.trim());
    if (!hostname) {
      showError("Dausos server needs a hostname.");
      return;
    }
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      showError("Dausos port must be a number between 1 and 65535.");
      return;
    }
    renderBanner(document, "");
    if (apply) {
      apply.setAttribute("disabled", "");
    }
    postDausosServer(hostname, port, token).then(
      (status) => {
        renderBanner(document, "");
        renderStatus(document, status, pendingLocations);
        requestPihole(token).then(renderPiholeSummary, () => undefined);
      },
      (error: unknown) => {
        if (error instanceof UnauthorizedError) {
          onUnauthorized();
        } else {
          const message = error instanceof Error ? error.message : String(error);
          showError("Dausos server update failed: " + message);
        }
      },
    ).finally(() => {
      if (apply) {
        apply.removeAttribute("disabled");
      }
    });
  });
}

/**
 * Subscribe to the SSE stream. `onopen` flips the indicator to "live";
 * `onerror` flips it back to "polling" (EventSource reconnects on its own and
 * `onopen` fires again; the 5s poll keeps the UI fresh regardless).
 */
function startLive(): void {
  if (typeof EventSource === "undefined") {
    setLive(document, "polling");
    return;
  }
  const source = new EventSource(eventsUrl(token));
  source.onopen = () => {
    setLive(document, "live");
  };
  source.onmessage = (event) => {
    try {
      const payload = JSON.parse(event.data) as EventPayload;
      if (payload && payload.status) {
        renderBanner(document, "");
        renderStatus(document, payload.status, pendingLocations);
      }
      if (payload && payload.pihole) {
        renderPiholeSummary(payload.pihole);
      }
    } catch {
      // Malformed frame: ignore it; the next poll/SSE frame fixes the view.
    }
  };
  source.onerror = () => {
    setLive(document, "polling");
  };
}

setLive(document, "connecting");
fetchStatus();
// 5 s cadence, same value as `POLL_INTERVAL_MS` in ./api (kept as a literal
// here so the built artifact reads literally as `setInterval(fetchStatus, 5000)`).
setInterval(fetchStatus, 5000);
startLive();