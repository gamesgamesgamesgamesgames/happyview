import { describe, expect, test } from "bun:test";
import type { InstalledPlugin } from "../../core/data/plugins";
import type { DatabaseStatus, TelemetrySettings, UpdateStatus } from "../../core/data/types";
import { withDom } from "../../core/testing/dom";
import {
  configBanner,
  deadLetterBadge,
  dismissed,
  ingestBanner,
  pluginBadge,
  pluginBanner,
  pluginUpdates,
  restartBanner,
  restartReasons,
  telemetryBanner,
  updateBanner,
  vacuumBanner,
} from "./banners";

withDom();

const DAY = 24 * 60 * 60 * 1000;

const status = (overrides: Partial<UpdateStatus> = {}): UpdateStatus => ({
  state: "available",
  current: "3.0.0",
  channel: "stable",
  available: { version: "3.1.0", channel: "stable", releaseUrl: "https://example.com/notes", upgradeGuideUrl: "https://example.com/upgrade", severity: "routine" },
  otherLine: null,
  checkedAt: null,
  lastError: null,
  managed: false,
  ...overrides,
});

const settings = (overrides: Partial<TelemetrySettings> = {}): TelemetrySettings => ({
  mode: "off",
  contact: null,
  lexiconNames: false,
  lexiconStructure: false,
  lexiconDocuments: false,
  collectorUrl: "https://telemetry.example",
  prompted: false,
  managed: false,
  ...overrides,
});

describe("dismissed", () => {
  const routine = { version: "3.1.0", severity: "routine" as const };
  const security = { version: "3.1.0", severity: "security" as const };

  test("a routine release stays dismissed until the next version", () => {
    expect(dismissed(routine, null)).toBe(false);
    expect(dismissed(routine, { version: "3.1.0", at: 0 }, 30 * DAY)).toBe(true);
    expect(dismissed({ ...routine, version: "3.2.0" }, { version: "3.1.0", at: 0 })).toBe(false);
  });

  test("a security release comes back after a day", () => {
    expect(dismissed(security, { version: "3.1.0", at: 0 }, DAY - 1)).toBe(true);
    expect(dismissed(security, { version: "3.1.0", at: 0 }, DAY)).toBe(false);
  });
});

describe("updateBanner", () => {
  test("nothing to offer, no banner", () => {
    expect(updateBanner(status({ state: "current", available: null }), () => undefined)).toBeNull();
  });

  test("a security release uses the danger tone", () => {
    const banner = updateBanner(status({ available: { ...status().available!, severity: "security" } }), () => undefined)!;
    expect(banner.dataset.tone).toBe("danger");
    expect(banner.textContent).toContain("security release");
  });

  test("a managed instance gets no upgrade guide", () => {
    const banner = updateBanner(status({ managed: true }), () => undefined)!;
    expect(banner.textContent).toContain("hosting provider");
    expect(banner.textContent).not.toContain("How to upgrade");
    expect(banner.textContent).toContain("Release notes");
  });

  test("Dismiss calls back", () => {
    let calls = 0;
    const banner = updateBanner(status(), () => calls++)!;
    [...banner.querySelectorAll("button")].find((b) => b.textContent?.includes("Dismiss"))!.click();
    expect(calls).toBe(1);
  });
});

describe("ingestBanner", () => {
  test("only while ingest is paused", () => {
    expect(ingestBanner({ paused: false, invalid: false })).toBeNull();
    expect(ingestBanner({ paused: true, invalid: false })!.dataset.tone).toBe("warning");
    expect(ingestBanner({ paused: true, invalid: true })!.textContent).toContain("INGEST_PAUSED");
  });
});

describe("telemetryBanner", () => {
  test("asked once, and never of a managed instance", () => {
    expect(telemetryBanner(settings({ prompted: true }), () => undefined)).toBeNull();
    expect(telemetryBanner(settings({ managed: true }), () => undefined)).toBeNull();
  });

  test("Review and Not now answer", () => {
    const answers: boolean[] = [];
    const banner = telemetryBanner(settings(), (review) => answers.push(review))!;
    for (const answer of banner.querySelectorAll("button")) answer.click();
    expect(answers).toEqual([true, false]);
  });
});

describe("shell notices (parity audit, Dec 23)", () => {
  const vacuum = (overrides: Partial<NonNullable<DatabaseStatus["vacuum"]>> = {}): Pick<DatabaseStatus, "backend" | "vacuum"> => ({
    backend: "sqlite",
    vacuum: { requestedAt: null, attemptStartedAt: null, completedAt: null, lastResult: null, ...overrides },
  });
  const unseen = { result: null, prompt: false };

  test("a restart is asked for by a scheduled vacuum or an undersized backfill pool", () => {
    expect(restartReasons(vacuum(), { restartRecommended: false })).toEqual([]);
    expect(restartReasons(vacuum({ requestedAt: "2026-12-23T00:00:00Z" }), { restartRecommended: true })).toEqual([
      "A vacuum is scheduled for the next start.",
      "The backfill pool is too small for the concurrency settings.",
    ]);
    expect(restartBanner([], "/observability/database")).toBeNull();
    const banner = restartBanner(["A vacuum is scheduled for the next start."], "/observability/database")!;
    expect(banner.getAttribute("aria-label")).toBe("Restart required");
    expect(banner.querySelector("a")!.getAttribute("href")).toBe("/observability/database");
  });

  test("the server's configuration errors show until they're fixed", () => {
    expect(configBanner([])).toBeNull();
    const banner = configBanner(["SESSION_SECRET is not set."])!;
    expect(banner.dataset.tone).toBe("danger");
    expect(banner.textContent).toContain("SESSION_SECRET is not set.");
  });

  test("a vacuum's result shows once, then the one-time prompt for a database never vacuumed", () => {
    const marked: Partial<{ result: string | null; prompt: boolean }>[] = [];
    const ok = vacuum({ completedAt: "2026-12-22T00:00:00Z", lastResult: { at: "r1", bytesBefore: 2048, bytesAfter: 1024, reclaimed: 1024, error: null } });
    expect(vacuumBanner(ok, unseen, "/db", (s) => marked.push(s))!.textContent).toContain("The vacuum reclaimed 1");
    expect(vacuumBanner(ok, { result: "r1", prompt: false }, "/db", () => undefined)).toBeNull();
    const failed = vacuum({ lastResult: { at: "r2", bytesBefore: 0, bytesAfter: 0, reclaimed: 0, error: "No space left." } });
    expect(vacuumBanner(failed, unseen, "/db", () => undefined)!.dataset.tone).toBe("danger");
    const prompt = vacuumBanner(vacuum(), unseen, "/db", (s) => marked.push(s))!;
    expect(prompt.textContent).toContain("a one-time vacuum reclaims the space");
    prompt.querySelector<HTMLButtonElement>("button")!.click();
    expect(marked).toEqual([{ prompt: true }]);
    expect(vacuumBanner(vacuum(), { result: null, prompt: true }, "/db", () => undefined)).toBeNull();
    expect(vacuumBanner(vacuum({ requestedAt: "2026-12-23T00:00:00Z" }), unseen, "/db", () => undefined)).toBeNull();
    expect(vacuumBanner({ ...vacuum(), backend: "postgres" }, unseen, "/db", () => undefined)).toBeNull();
  });

  test("plugin updates show until dismissed at their version, and count on the nav", () => {
    const plugin = (id: string, latestVersion: string | null) => ({ id, name: id, updateAvailable: latestVersion !== null, latestVersion }) as InstalledPlugin;
    const list = [plugin("steam", "1.2.0"), plugin("itch", "2.0.0"), plugin("gog", null)];
    const updates = pluginUpdates(list, (id) => (id === "itch" ? "2.0.0" : null));
    expect(updates).toEqual([{ id: "steam", name: "steam", version: "1.2.0" }]);
    const banner = pluginBanner(updates, (id) => `/plugins${id ? `/${id}` : ""}`, () => undefined)!;
    expect(banner.textContent).toContain("steam 1.2.0 is available.");
    expect(banner.querySelector("a")!.getAttribute("href")).toBe("/plugins/steam");
    expect(pluginBanner([], () => "", () => undefined)).toBeNull();
    expect(pluginBadge(list)).toEqual({ text: "2", label: "2 plugin updates", tone: "accent" });
    expect(pluginBadge([])).toBeUndefined();
  });

  test("unresolved dead letters count on the Scripts item", () => {
    expect(deadLetterBadge(0)).toBeUndefined();
    expect(deadLetterBadge(1)).toEqual({ text: "1", label: "1 unresolved dead letter", tone: "danger" });
    expect(deadLetterBadge(250)!.text).toBe("99+");
  });
});
