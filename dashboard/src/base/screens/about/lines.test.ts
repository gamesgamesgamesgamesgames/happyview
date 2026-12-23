import { expect, test } from "bun:test";
import type { UpdateStatus } from "../../../core/data/types";
import { withDom } from "../../../core/testing/dom";
import { instanceRows, updateLines } from "./lines";

withDom();

const text = (child: unknown) => {
  const box = document.createElement("div");
  const add = (c: unknown): void => {
    if (Array.isArray(c)) c.forEach(add);
    else if (c instanceof Node) box.append(c);
    else if (typeof c === "string") box.append(c);
  };
  add(child);
  return box.textContent ?? "";
};

const status = (overrides: Partial<UpdateStatus> = {}): UpdateStatus => ({
  state: "current",
  current: "3.0.0",
  channel: "stable",
  available: null,
  otherLine: null,
  checkedAt: null,
  lastError: null,
  managed: false,
  ...overrides,
});

test("an unknown value shows a dash", () => {
  const rows = instanceRows({ version: "3.0.0", publicUrl: null, database: "sqlite", jetstreamUrl: null, relayUrl: null, plcUrl: null, configErrors: [] });
  expect(rows).toHaveLength(6);
  expect(rows[1]!.textContent).toContain("—");
  expect(rows[0]!.textContent).toContain("3.0.0");
});

test("the update check, in a sentence", () => {
  expect(text(updateLines(status()))).toContain("Up to date on the stable channel.");
  expect(text(updateLines(status({ state: "disabled" })))).toContain("UPDATE_CHECK=off");
  expect(text(updateLines(status({ state: "unknown", lastError: "timed out" })))).toContain("The last check failed: timed out");
});

test("a managed instance gets release notes but no upgrade guide", () => {
  const offer = { version: "3.1.0", channel: "stable", releaseUrl: "https://example.com/notes", upgradeGuideUrl: "https://example.com/upgrade", severity: "routine" as const };
  const said = text(updateLines(status({ state: "available", available: offer, managed: true })));
  expect(said).toContain("3.1.0 is available on the stable channel.");
  expect(said).toContain("Release notes");
  expect(said).not.toContain("How to upgrade");
});
