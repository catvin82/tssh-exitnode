// DOM rendering for the embedded status page. The markup (all element ids the
// page uses) lives in `templates/status.html`; this module only fills it in,
// using textContent everywhere so status strings can never inject markup.
//
// Location switch buttons carry a `data-loc` attribute; `main.ts` wires them
// with one delegated click listener instead of per-row handlers.

import type { DashboardViewModel, PiholeView } from "./viewmodel";
import { buildViewModel } from "./viewmodel";
import type { StatusSnapshot } from "./types";

/** Shown for a missing, null or empty value. */
const EMPTY = "—";

function byId<T extends HTMLElement = HTMLElement>(doc: Document, id: string): T | null {
  return doc.getElementById(id) as T | null;
}

function setText(doc: Document, id: string, value: string | number | null | undefined, className?: string): void {
  const el = byId(doc, id);
  if (!el) {
    return;
  }
  el.textContent =
    value === null || value === undefined || value === "" ? EMPTY : String(value);
  if (className !== undefined) {
    el.className = className;
  }
}

function setClass(doc: Document, id: string, className: string): void {
  const el = byId(doc, id);
  if (el) {
    el.className = className;
  }
}

function setHidden(doc: Document, id: string, hidden: boolean): void {
  const el = byId(doc, id);
  if (el) {
    el.hidden = hidden;
  }
}

/** Error / retry banner under the header. Empty string hides it. */
export function renderBanner(doc: Document, message: string): void {
  const el = byId(doc, "banner");
  if (!el) {
    return;
  }
  if (!message) {
    el.textContent = "";
    el.hidden = true;
    return;
  }
  el.textContent = message;
  el.hidden = false;
}

/** Live-update indicator in the header: `connecting…`, `live`, or `polling`. */
export type LiveState = "connecting" | "live" | "polling";

export function setLive(doc: Document, state: LiveState): void {
  const dotClass =
    state === "live" ? "dot ok" : state === "polling" ? "dot warn" : "dot off";
  const text = state === "live" ? "live" : state === "polling" ? "polling" : "connecting…";
  setClass(doc, "live-dot", dotClass);
  setText(doc, "live-text", text);
  const pill = byId(doc, "live-pill");
  if (pill) {
    pill.title =
      state === "live"
        ? "Updates stream over server-sent events"
        : state === "polling"
          ? "Live stream unavailable; polling /api/status every 5s"
          : "Connecting to the live update stream";
  }
}

function renderLocations(
  doc: Document,
  vm: DashboardViewModel,
  pending: ReadonlySet<string>,
): void {
  const list = byId(doc, "locations");
  if (!list) {
    return;
  }
  list.textContent = "";
  if (vm.locations.length === 0) {
    const empty = doc.createElement("li");
    empty.className = "muted";
    empty.textContent = "no location configs";
    list.appendChild(empty);
    return;
  }
  for (const row of vm.locations) {
    const li = doc.createElement("li");
    li.className = row.active ? "loc active" : "loc";

    const tag = doc.createElement("span");
    tag.className = "tag";
    tag.textContent = row.tag;
    li.appendChild(tag);

    const name = doc.createElement("span");
    name.className = "name";
    name.textContent = row.name;
    li.appendChild(name);

    if (!row.active) {
      const switching = pending.has(row.id);
      const button = doc.createElement("button");
      button.type = "button";
      button.className = "switch";
      button.setAttribute("data-loc", row.id);
      button.disabled = switching;
      button.textContent = switching ? "switching…" : "switch";
      li.appendChild(button);
    }
    list.appendChild(li);
  }
}

function renderDausos(doc: Document, vm: DashboardViewModel): void {
  setHidden(doc, "dausos-panel", !vm.isDausos);
  if (!vm.isDausos) {
    return;
  }
  setText(doc, "dausos-server", vm.dausosServer || "unknown");
  // Prefill the form from the current server, but never fight the user:
  // skip inputs while they are focused (mid-typing).
  const hostInput = byId<HTMLInputElement>(doc, "dausos-host");
  const portInput = byId<HTMLInputElement>(doc, "dausos-port");
  if (hostInput && portInput && vm.dausosServer) {
    const focused = doc.activeElement;
    const untouched = focused !== hostInput && focused !== portInput;
    if (untouched && hostInput.value === "") {
      const split = vm.dausosServer.lastIndexOf(":");
      hostInput.value = split > 0 ? vm.dausosServer.slice(0, split) : vm.dausosServer;
      portInput.value = split > 0 ? vm.dausosServer.slice(split + 1) : "";
    }
  }
}

/** Render the read-only Pi-hole panel (rows, or a single "not detected"). */
export function renderPihole(doc: Document, view: PiholeView): void {
  setHidden(doc, "pihole-admin", !view.available);
  const container = byId(doc, "pihole");
  if (!container) {
    return;
  }
  container.textContent = "";
  container.className = view.available ? "facts" : "muted";
  if (!view.available) {
    container.textContent = "Pi-hole not detected on this host";
    return;
  }
  for (const row of view.rows) {
    const fact = doc.createElement("div");
    fact.className = "fact";
    const label = doc.createElement("span");
    label.textContent = row.label;
    const value = doc.createElement("b");
    value.textContent = row.value;
    fact.appendChild(label);
    fact.appendChild(value);
    container.appendChild(fact);
  }
}

/** Render a computed view model into the dashboard's static markup. */
export function applyViewModel(
  doc: Document,
  vm: DashboardViewModel,
  pendingLocations: ReadonlySet<string> = new Set(),
): void {
  setText(doc, "egress-text", vm.egressText);
  setClass(doc, "egress-dot", vm.egressDotClass);
  setText(doc, "uptime", vm.uptimeText);

  setText(doc, "tunnel-backend", vm.tunnelBackend);
  setText(doc, "tunnel-health", vm.tunnelHealthText, vm.tunnelHealthClass);
  setText(doc, "tunnel-iface", vm.tunnelInterface);
  setText(doc, "tunnel-location", vm.tunnelLocation);
  setText(doc, "tunnel-restarts", vm.tunnelRestarts);
  setText(doc, "tunnel-failures", vm.tunnelFailures);

  setText(doc, "ts-phase", vm.tailscalePhase, vm.tailscalePhaseClass);
  setText(doc, "ts-hostname", vm.tailscaleHostname);
  setText(doc, "ts-ip", vm.tailscaleIp);
  setText(doc, "ts-exitnode", vm.tailscaleExitNode);

  setText(doc, "fw-iface", vm.firewallInterface);
  setText(doc, "fw-mode", vm.firewallMode, vm.firewallModeClass);
  setText(doc, "fw-upstream", vm.firewallUpstream);
  setText(doc, "kill-switch", vm.killSwitch);
  setText(doc, "failover", vm.failover);

  setText(doc, "last-error", vm.lastError || "none", vm.lastErrorClass);

  renderLocations(doc, vm, pendingLocations);
  renderDausos(doc, vm);

  const warnings = byId(doc, "warnings");
  if (warnings) {
    warnings.textContent = "";
    for (const text of vm.warnings) {
      const div = doc.createElement("div");
      div.className = "warning";
      div.textContent = text;
      warnings.appendChild(div);
    }
  }

  setText(doc, "version", vm.version);
  setText(doc, "refreshed", new Date().toLocaleTimeString());
  setText(doc, "state-file", vm.stateFile);
  setText(doc, "status-bind", vm.statusBind);
}

/** Render one status snapshot (header, cards, locations, warnings, footer). */
export function renderStatus(
  doc: Document,
  status: StatusSnapshot,
  pendingLocations: ReadonlySet<string> = new Set(),
): void {
  applyViewModel(doc, buildViewModel(status), pendingLocations);
}