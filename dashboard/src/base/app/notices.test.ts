import { describe, expect, test } from "bun:test";
import type { TelemetrySettings, UpdateStatus } from "../../core/data/types";
import { withDom } from "../../core/testing/dom";
import { dismissed, ingestBanner, telemetryBanner, updateBanner } from "./banners";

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
