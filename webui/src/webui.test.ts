// Unit tests for the web UI's pure TypeScript logic. Run with `bun test`
// from webui/ (bun is a development-time tool only; the daemon never runs it).

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { POLL_INTERVAL_MS, STATUS_ENDPOINT, UnauthorizedError, requestStatus, statusHeaders } from "./api";
import { duration, healthPhrase, modeTone } from "./format";
import { clearToken, loadToken, saveToken } from "./token";
import type { StatusSnapshot } from "./types";
import { buildViewModel } from "./viewmodel";

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => [...map.keys()][index] ?? null,
    removeItem: (key: string) => void map.delete(key),
    setItem: (key: string, value: string) => void map.set(key, value),
  };
}

function snapshot(overrides: Partial<StatusSnapshot> = {}): StatusSnapshot {
  return {
    ok: true,
    version: "0.1.0-test",
    uptime_seconds: 3725,
    egress: "on",
    egress_enabled: true,
    tunnel: {
      phase: "up",
      backend: "wg-quick",
      interface: "wg0",
      active_location: "tokyo",
      consecutive_failures: 0,
      restarts: 2,
      last_error: null,
    },
    tailscale: {
      phase: "running",
      hostname: "exitnode",
      tailnet_ip: "100.64.0.10",
      advertise_exit_node: true,
      last_error: null,
    },
    kill_switch: true,
    failover: {
      enabled: true,
      threshold_seconds: 120,
      health_interval_seconds: 10,
      unhealthy_for_ms: null,
      restart_count: 0,
      last_restart_ms: null,
    },
    firewall: {
      mode: "active",
      tailnet_interface: "tailscale0",
      egress_interface: "wg0",
      upstream_interface: "eth0",
    },
    locations: [
      { id: "tokyo", name: "Tokyo", country: "JP", active: true },
      { id: "nyc", name: "New York", country: null, active: false },
    ],
    active_location: "tokyo",
    bypass_warning: false,
    warnings: [],
    status_bind: "100.64.0.10:8787",
    state_file: "/var/lib/tsshd/state.json",
    updated_at: 1,
    ...overrides,
  };
}

describe("format helpers", () => {
  test("duration renders days, hours, minutes and seconds", () => {
    expect(duration(0)).toBe("0s");
    expect(duration(59)).toBe("59s");
    expect(duration(60)).toBe("1m 0s");
    expect(duration(3725)).toBe("1h 2m");
    expect(duration(90061)).toBe("1d 1h");
    expect(duration(-1)).toBe("—");
    expect(duration(Number.NaN)).toBe("—");
    expect(duration(Number.POSITIVE_INFINITY)).toBe("—");
    expect(duration("10")).toBe("—");
    expect(duration(undefined)).toBe("—");
  });

  test("health phrase maps every known phase and falls back to off", () => {
    expect(healthPhrase("up")).toEqual({ text: "up", tone: "ok" });
    expect(healthPhrase("degraded")).toEqual({ text: "degraded", tone: "warn" });
    expect(healthPhrase("down")).toEqual({ text: "down", tone: "bad" });
    expect(healthPhrase("starting")).toEqual({ text: "starting", tone: "warn" });
    expect(healthPhrase("restarting")).toEqual({ text: "restarting", tone: "warn" });
    expect(healthPhrase("stopped")).toEqual({ text: "stopped", tone: "off" });
    expect(healthPhrase("UP")).toEqual({ text: "up", tone: "ok" });
    expect(healthPhrase("weird")).toEqual({ text: "weird", tone: "off" });
    expect(healthPhrase(null)).toEqual({ text: "unknown", tone: "off" });
  });

  test("firewall mode tones", () => {
    expect(modeTone("active")).toBe("ok");
    expect(modeTone("bypass")).toBe("warn");
    expect(modeTone("blocked")).toBe("bad");
    expect(modeTone("off")).toBe("off");
    expect(modeTone("other")).toBe("off");
  });
});

describe("view model (parity with the original page logic)", () => {
  test("healthy snapshot maps every field", () => {
    const vm = buildViewModel(snapshot());
    expect(vm.egressText).toBe("egress on");
    expect(vm.egressDotClass).toBe("dot ok");
    expect(vm.uptimeText).toBe("uptime 1h 2m");
    expect(vm.tunnelBackend).toBe("wg-quick");
    expect(vm.tunnelHealthText).toBe("up");
    expect(vm.tunnelHealthClass).toBe("big ok");
    expect(vm.tunnelInterface).toBe("wg0");
    expect(vm.tunnelLocation).toBe("tokyo");
    expect(vm.tunnelRestarts).toBe(2);
    expect(vm.tunnelFailures).toBe(0);
    expect(vm.tailscalePhase).toBe("running");
    expect(vm.tailscalePhaseClass).toBe("big ok");
    expect(vm.tailscaleHostname).toBe("exitnode");
    expect(vm.tailscaleIp).toBe("100.64.0.10");
    expect(vm.tailscaleExitNode).toBe("advertised");
    expect(vm.firewallInterface).toBe("wg0");
    expect(vm.firewallMode).toBe("active");
    expect(vm.firewallModeClass).toBe("big ok");
    expect(vm.firewallUpstream).toBe("eth0");
    expect(vm.killSwitch).toBe("armed");
    expect(vm.failover).toBe("after 120s, probe 10s");
    expect(vm.lastError).toBe("");
    expect(vm.lastErrorClass).toBe("muted");
    expect(vm.locations).toEqual([
      { active: true, tag: "active", name: "Tokyo" },
      { active: false, tag: "backup", name: "New York" },
    ]);
    expect(vm.warnings).toEqual([]);
    expect(vm.version).toBe("0.1.0-test");
    expect(vm.stateFile).toBe("/var/lib/tsshd/state.json");
    expect(vm.statusBind).toBe("100.64.0.10:8787");
  });

  test("degraded/bypass/unjoined fallbacks and error precedence", () => {
    const base = snapshot();
    const vm = buildViewModel(
      snapshot({
        egress: "off",
        egress_enabled: false,
        tunnel: {
          ...base.tunnel,
          phase: "degraded",
          active_location: null,
          last_error: "handshake timeout",
        },
        tailscale: {
          ...base.tailscale,
          phase: "starting",
          tailnet_ip: null,
          advertise_exit_node: false,
          last_error: "ts err",
        },
        firewall: { ...base.firewall, mode: "bypass", egress_interface: "" },
        failover: { ...base.failover, enabled: false },
        kill_switch: false,
        locations: [{ id: "solo", name: "", country: "NL", active: false }],
        active_location: null,
        warnings: ["BYPASS ACTIVE: x"],
        status_bind: null,
      }),
    );
    expect(vm.egressText).toBe("egress off");
    expect(vm.egressDotClass).toBe("dot off");
    expect(vm.tunnelHealthText).toBe("degraded");
    expect(vm.tunnelHealthClass).toBe("big warn");
    expect(vm.tunnelLocation).toBe("none");
    expect(vm.tunnelBackend).toBe("wg-quick");
    // tunnel.last_error wins over tailscale.last_error.
    expect(vm.lastError).toBe("handshake timeout");
    expect(vm.lastErrorClass).toBe("error");
    expect(vm.tailscalePhaseClass).toBe("big warn");
    expect(vm.tailscaleIp).toBe("not joined");
    expect(vm.tailscaleExitNode).toBe("no");
    // Empty firewall.egress_interface falls back to tunnel.interface.
    expect(vm.firewallInterface).toBe("wg0");
    expect(vm.firewallModeClass).toBe("big warn");
    expect(vm.killSwitch).toBe("off");
    expect(vm.failover).toBe("disabled");
    expect(vm.locations).toEqual([{ active: false, tag: "NL", name: "solo" }]);
    expect(vm.warnings).toEqual(["BYPASS ACTIVE: x"]);
    expect(vm.statusBind).toBe("tailnet IP pending");
  });

  test("tailscale last_error is shown when tunnel has none", () => {
    const base = snapshot();
    const vm = buildViewModel(
      snapshot({ tailscale: { ...base.tailscale, last_error: "auth failed" } }),
    );
    expect(vm.lastError).toBe("auth failed");
    expect(vm.lastErrorClass).toBe("error");
  });

  test("tolerates missing sections and empty locations", () => {
    const partial = { egress: "on" } as unknown as StatusSnapshot;
    const vm = buildViewModel(partial);
    expect(vm.tunnelLocation).toBe("none");
    expect(vm.tailscaleIp).toBe("not joined");
    expect(vm.firewallMode).toBe("unknown");
    expect(vm.failover).toBe("disabled");
    expect(vm.locations).toEqual([]);
    expect(vm.warnings).toEqual([]);
  });
});

describe("token storage", () => {
  test("round-trips through sessionStorage", () => {
    const storage = memoryStorage();
    expect(loadToken(storage)).toBe("");
    saveToken("tok-123", storage);
    expect(loadToken(storage)).toBe("tok-123");
    clearToken(storage);
    expect(loadToken(storage)).toBe("");
  });

  test("uses the tsshd_webui_token key", () => {
    const storage = memoryStorage();
    saveToken("x", storage);
    expect(storage.getItem("tsshd_webui_token")).toBe("x");
  });
});

describe("api client", () => {
  test("headers: JSON accept always, bearer only with a token", () => {
    expect(statusHeaders("")).toEqual({ accept: "application/json" });
    expect(statusHeaders("abc")).toEqual({
      accept: "application/json",
      authorization: "Bearer abc",
    });
  });

  test("polls /api/status with the bearer header and no-store", async () => {
    const calls: Array<{ input: string; init: RequestInit | undefined }> = [];
    const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ input: String(input), init });
      return new Response(JSON.stringify(snapshot()), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }) as typeof fetch;

    const status = await requestStatus("tok", fakeFetch);
    expect(status.ok).toBe(true);
    expect(status.tunnel.backend).toBe("wg-quick");
    expect(STATUS_ENDPOINT).toBe("/api/status");
    expect(calls[0].input).toBe("/api/status");
    expect(calls[0].init?.cache).toBe("no-store");
    expect(calls[0].init?.headers).toEqual({
      accept: "application/json",
      authorization: "Bearer tok",
    });
  });

  test("401 and 403 surface as UnauthorizedError; other failures are plain errors", async () => {
    for (const status of [401, 403]) {
      const fakeFetch = (async () => new Response("no", { status })) as unknown as typeof fetch;
      await expect(requestStatus("bad", fakeFetch)).rejects.toBeInstanceOf(UnauthorizedError);
    }
    const fakeFetch = (async () => new Response("boom", { status: 500 })) as unknown as typeof fetch;
    await expect(requestStatus("tok", fakeFetch)).rejects.toThrow(
      "status request failed: HTTP 500",
    );
  });

  test("poll interval is 5 seconds", () => {
    expect(POLL_INTERVAL_MS).toBe(5000);
  });
});

describe("embedded artifacts", () => {
  const assets = join(import.meta.dir, "..", "..", "crates", "tsshd", "assets");
  const status = readFileSync(join(assets, "webui.html"), "utf8");
  const login = readFileSync(join(assets, "webui_login.html"), "utf8");

  test("dashboard is self-contained HTML with the rendered markup and poll loop", () => {
    expect(status.trimStart().startsWith("<!doctype html>")).toBe(true);
    expect(status).toContain("<title>tsshd status</title>");
    expect(status).toContain("setInterval(fetchStatus, 5000)");
    expect(status).toContain("/api/status");
    // No external assets (CSP forbids them).
    expect(status).not.toContain('src="http');
    expect(status).not.toContain('href="http');
    // Generated placeholders are gone.
    expect(status).not.toContain("__WEBUI_");
    // Rendered markup: every card and its element ids are present.
    for (const id of [
      "egress-dot",
      "egress-text",
      "uptime",
      "banner",
      "tunnel-backend",
      "tunnel-health",
      "tunnel-iface",
      "tunnel-location",
      "tunnel-restarts",
      "tunnel-failures",
      "ts-phase",
      "ts-hostname",
      "ts-ip",
      "ts-exitnode",
      "fw-iface",
      "fw-mode",
      "fw-upstream",
      "kill-switch",
      "failover",
      "last-error",
      "locations",
      "warnings",
      "version",
      "refreshed",
      "state-file",
      "status-bind",
    ]) {
      expect(status).toContain('id="' + id + '"');
    }
    for (const heading of ["Tunnel", "Tailscale", "Egress interface", "Last error", "Locations"]) {
      expect(status).toContain("<h2>" + heading + "</h2>");
    }
  });

  test("login page is a self-contained token form", () => {
    expect(login.trimStart().startsWith("<!doctype html>")).toBe(true);
    expect(login).toContain("WEBUI_TOKEN");
    expect(login).toContain('id="login"');
    expect(login).toContain('id="token"');
    expect(login).toContain('id="error"');
    expect(login).toContain("sessionStorage");
    expect(login).not.toContain('src="http');
  });
});
