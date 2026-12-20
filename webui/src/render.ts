// DOM rendering for the embedded status page. The markup (all element ids the
// page uses) lives in `templates/status.html`; this module only fills it in,
// using textContent everywhere so status strings can never inject markup.

import type { DashboardViewModel } from "./viewmodel";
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

/** Error / retry banner under the header. Empty string hides it. */
export function renderBanner(doc: Document, message: string): void {
  const el = byId(doc, "banner");
  if (!el) {
    return;
  }
  if (!message) {
    el.style.display = "none";
    el.textContent = "";
    return;
  }
  el.textContent = message;
  el.style.display = "block";
}

/** Render a computed view model into the dashboard's static markup. */
export function applyViewModel(doc: Document, vm: DashboardViewModel): void {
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

  const list = byId(doc, "locations");
  if (list) {
    list.textContent = "";
    if (vm.locations.length === 0) {
      const empty = doc.createElement("li");
      empty.className = "muted";
      empty.textContent = "no location configs";
      list.appendChild(empty);
    } else {
      for (const row of vm.locations) {
        const li = doc.createElement("li");
        if (row.active) {
          li.className = "active";
        }
        const tag = doc.createElement("span");
        tag.className = "tag";
        tag.textContent = row.tag;
        const name = doc.createElement("span");
        name.textContent = row.name;
        li.appendChild(tag);
        li.appendChild(name);
        list.appendChild(li);
      }
    }
  }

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
export function renderStatus(doc: Document, status: StatusSnapshot): void {
  applyViewModel(doc, buildViewModel(status));
}
