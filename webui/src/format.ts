// Pure formatting helpers shared by the dashboard and its tests.

/** Visual tone mapped to CSS classes `.ok`, `.warn`, `.bad`, `.off`. */
export type Tone = "ok" | "warn" | "bad" | "off";

export interface Phrase {
  text: string;
  tone: Tone;
}

/** Tunnel health phases reported by `TunnelPhase::as_str()`. */
const HEALTH_TONES: Record<string, Tone> = {
  up: "ok",
  degraded: "warn",
  down: "bad",
  starting: "warn",
  restarting: "warn",
  stopped: "off",
};

/** Human-readable uptime: `Nd Nh`, `Nh Nm`, `Nm Ns`, or `Ns`. */
export function duration(seconds: unknown): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) {
    return "—";
  }
  const s = Math.floor(seconds);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  if (d > 0) {
    return d + "d " + h + "h";
  }
  if (h > 0) {
    return h + "h " + m + "m";
  }
  if (m > 0) {
    return m + "m " + r + "s";
  }
  return r + "s";
}

/** Map a tunnel phase to its display text and tone (unknown -> `off`). */
export function healthPhrase(phase: string | null | undefined): Phrase {
  const raw = phase || "";
  const tone = HEALTH_TONES[raw.toLowerCase()];
  if (tone) {
    return { text: raw.toLowerCase(), tone };
  }
  return { text: raw || "unknown", tone: "off" };
}

/** Thousands-separated integer for display (31854 -> "31,854"); bad input -> "—". */
export function formatCount(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    return "—";
  }
  return Math.floor(value).toLocaleString("en-US");
}

/** Local date-time for a Unix seconds timestamp; bad/absent input -> "—". */
export function formatUnix(seconds: unknown): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds <= 0) {
    return "—";
  }
  return new Date(seconds * 1000).toLocaleString();
}

/** Map a firewall mode to its tone: active ok, bypass warn, blocked bad. */
export function modeTone(mode: string): Tone {
  if (mode === "active") {
    return "ok";
  }
  if (mode === "bypass") {
    return "warn";
  }
  if (mode === "blocked") {
    return "bad";
  }
  return "off";
}
