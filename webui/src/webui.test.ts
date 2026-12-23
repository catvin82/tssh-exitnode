// Unit tests for the web UI's pure TypeScript logic. Run with `bun test`
// from webui/ (bun is a development-time tool only; the daemon never runs it).

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  DAUSOS_SERVER_ENDPOINT,
  EVENTS_ENDPOINT,
  PIHOLE_ENDPOINT,
  POLL_INTERVAL_MS,
  STATUS_ENDPOINT,
  UnauthorizedError,
  eventsUrl,
  postAction,
  postDausosServer,
  requestPihole,
  requestStatus,
  statusHeaders,
} from "./api";
import { duration, formatCount, formatUnix, healthPhrase, modeTone } from "./format";
import { clearToken, loadToken, saveToken } from "./token";
import type { PiholeSummary, StatusSnapshot } from "./types";
import { buildPiholeView, buildViewModel } from "./viewmodel";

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
    dausos_server: null,
    bypass_warning: false,
    warnings: [],
    status_bind: "100.64.0.10:8787",
    state_file: "/var/lib/tsshd/state.json",
    updated_at: 1,
    ...overrides,
  };
}

function piholeSummary(overrides: Partial<PiholeSummary> = {}): PiholeSummary {
  return {
    available: true,
    version: "v6.7",
    ftl_running: true,
    domains_being_blocked: 234567,
    gravity_last_update: 1797900000,
    adlists: 3,
    upstreams: ["1.1.1.1", "1.0.0.1"],
    queries: { total: 31854, blocked: 3618, percent_blocked: 11.4 },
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

  test("formatCount groups thousands and rejects junk", () => {
    expect(formatCount(0)).toBe("0");
    expect(formatCount(999)).toBe("999");
    expect(formatCount(31854)).toBe("31,854");
    expect(formatCount(1234567)).toBe("1,234,567");
    expect(formatCount(-5)).toBe("—");
    expect(formatCount("10")).toBe("—");
    expect(formatCount(undefined)).toBe("—");
  });

  test("formatUnix renders a local date-time or a dash", () => {
    const ts = 1797900000;
    expect(formatUnix(ts)).toBe(new Date(ts * 1000).toLocaleString());
    expect(formatUnix(0)).toBe("—");
    expect(formatUnix(-1)).toBe("—");
    expect(formatUnix(null)).toBe("—");
    expect(formatUnix("10")).toBe("—");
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
      { id: "tokyo", active: true, tag: "active", name: "Tokyo" },
      { id: "nyc", active: false, tag: "backup", name: "New York" },
    ]);
    expect(vm.dausosServer).toBe("");
    expect(vm.isDausos).toBe(false);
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
    expect(vm.locations).toEqual([{ id: "solo", active: false, tag: "NL", name: "solo" }]);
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

  test("dausos server shows when the backend or snapshot says dausos", () => {
    const vm = buildViewModel(snapshot({ dausos_server: "hk-hkg.prod.surfshark.com:17000" }));
    expect(vm.dausosServer).toBe("hk-hkg.prod.surfshark.com:17000");
    expect(vm.isDausos).toBe(true);

    const base = snapshot();
    const byBackend = buildViewModel(
      snapshot({ tunnel: { ...base.tunnel, backend: "dausos" } }),
    );
    expect(byBackend.dausosServer).toBe("");
    expect(byBackend.isDausos).toBe(true);
  });

  test("tolerates missing sections and empty locations", () => {
    const partial = { egress: "on" } as unknown as StatusSnapshot;
    const vm = buildViewModel(partial);
    expect(vm.tunnelLocation).toBe("none");
    expect(vm.tailscaleIp).toBe("not joined");
    expect(vm.firewallMode).toBe("unknown");
    expect(vm.failover).toBe("disabled");
    expect(vm.locations).toEqual([]);
    expect(vm.dausosServer).toBe("");
    expect(vm.isDausos).toBe(false);
    expect(vm.warnings).toEqual([]);
  });
});

describe("pihole view model", () => {
  test("absent or unavailable renders no rows", () => {
    expect(buildPiholeView(null)).toEqual({ available: false, rows: [] });
    expect(buildPiholeView({ available: false })).toEqual({ available: false, rows: [] });
    expect(buildPiholeView(undefined)).toEqual({ available: false, rows: [] });
  });

  test("full summary maps every row", () => {
    const view = buildPiholeView(piholeSummary());
    expect(view.available).toBe(true);
    const labels = view.rows.map((row) => row.label);
    expect(labels).toEqual([
      "Version",
      "FTL",
      "Blocked domains",
      "Gravity updated",
      "Adlists",
      "Upstreams",
      "Queries",
    ]);
    expect(view.rows[0].value).toBe("v6.7");
    expect(view.rows[1].value).toBe("running");
    expect(view.rows[2].value).toBe("234,567");
    expect(view.rows[3].value).toBe(formatUnix(1797900000));
    expect(view.rows[4].value).toBe("3");
    expect(view.rows[5].value).toBe("1.1.1.1, 1.0.0.1");
    expect(view.rows[6].value).toBe("31,854 total · 3,618 blocked · 11.4%");
  });

  test("FTL stopped and missing queries are handled", () => {
    const view = buildPiholeView(
      piholeSummary({ ftl_running: false, queries: undefined, adlists: undefined }),
    );
    expect(view.available).toBe(true);
    const labels = view.rows.map((row) => row.label);
    expect(labels).not.toContain("Queries");
    expect(labels).not.toContain("Adlists");
    expect(view.rows.find((row) => row.label === "FTL")?.value).toBe("not running");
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

  test("pihole endpoint parses the summary and rejects 401", async () => {
    expect(PIHOLE_ENDPOINT).toBe("/api/pihole");
    const fakeFetch = (async () =>
      new Response(JSON.stringify(piholeSummary()), { status: 200 })) as unknown as typeof fetch;
    const summary = await requestPihole("tok", fakeFetch);
    expect(summary.available).toBe(true);
    expect(summary.version).toBe("v6.7");

    const denied = (async () => new Response("no", { status: 401 })) as unknown as typeof fetch;
    await expect(requestPihole("bad", denied)).rejects.toBeInstanceOf(UnauthorizedError);
  });

  test("postAction sends POST with the bearer token and parses {ok,error}", async () => {
    const calls: Array<{ input: string; init: RequestInit | undefined }> = [];
    const okFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ input: String(input), init });
      return new Response(JSON.stringify(snapshot({ egress: "off" })), { status: 200 });
    }) as typeof fetch;
    const status = await postAction("/api/egress/toggle", "tok", okFetch);
    expect(status.egress).toBe("off");
    expect(calls[0].init?.method).toBe("POST");
    expect(calls[0].init?.headers).toEqual({
      accept: "application/json",
      authorization: "Bearer tok",
    });

    const errFetch = (async () =>
      new Response(JSON.stringify({ ok: false, error: "no such location" }), { status: 404 })) as
      unknown as typeof fetch;
    await expect(postAction("/api/locations/nope", "tok", errFetch)).rejects.toThrow(
      "no such location",
    );

    const denied = (async () => new Response("no", { status: 403 })) as unknown as typeof fetch;
    await expect(postAction("/api/restart", "bad", denied)).rejects.toBeInstanceOf(
      UnauthorizedError,
    );
  });

  test("dausos server endpoint posts hostname and port as JSON", async () => {
    expect(DAUSOS_SERVER_ENDPOINT).toBe("/api/dausos/server");
    const calls: Array<{ input: string; init: RequestInit | undefined }> = [];
    const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ input: String(input), init });
      return new Response(JSON.stringify(snapshot()), { status: 200 });
    }) as typeof fetch;
    await postDausosServer("example.com", 17000, "tok", fakeFetch);
    expect(calls[0].input).toBe(DAUSOS_SERVER_ENDPOINT);
    expect(calls[0].init?.method).toBe("POST");
    expect(calls[0].init?.body).toBe(JSON.stringify({ hostname: "example.com", port: 17000 }));
    expect((calls[0].init?.headers as Record<string, string>)["content-type"]).toBe(
      "application/json",
    );
  });

  test("events URL carries the token as a query parameter", () => {
    expect(EVENTS_ENDPOINT).toBe("/api/events");
    expect(eventsUrl("")).toBe("/api/events");
    expect(eventsUrl("tok")).toBe("/api/events?token=tok");
    expect(eventsUrl("a b&c")).toBe("/api/events?token=a%20b%26c");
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
    expect(status).toContain("/api/pihole");
    expect(status).toContain("/api/events");
    expect(status).toContain("EventSource");
    // No external assets (CSP forbids them); the Pi-hole admin link is relative.
    expect(status).not.toContain('src="http');
    expect(status).not.toContain('href="http');
    expect(status).toContain('href="/admin/"');
    // Generated placeholders are gone.
    expect(status).not.toContain("__WEBUI_");
    // Rendered markup: every card, panel and element id is present.
    for (const id of [
      "live-pill",
      "live-dot",
      "live-text",
      "egress-toggle",
      "restart",
      "egress-dot",
      "egress-text",
      "uptime",
      "banner",
      "tunnel-health",
      "tunnel-backend",
      "tunnel-iface",
      "ts-phase",
      "ts-hostname",
      "ts-ip",
      "ts-exitnode",
      "fw-mode",
      "fw-iface",
      "fw-upstream",
      "kill-switch",
      "failover",
      "last-error",
      "tunnel-location",
      "tunnel-restarts",
      "tunnel-failures",
      "locations",
      "dausos-panel",
      "dausos-server",
      "dausos-form",
      "dausos-host",
      "dausos-port",
      "dausos-apply",
      "pihole",
      "pihole-admin",
      "warnings",
      "version",
      "refreshed",
      "state-file",
      "status-bind",
    ]) {
      expect(status).toContain('id="' + id + '"');
    }
    for (const heading of ["Tunnel", "Locations", "Dausos server", "Pi-hole"]) {
      expect(status).toContain("<h2>" + heading + "</h2>");
    }
    expect(status).toContain("data-loc");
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