import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { corePaths, resolveCoreRoute } from "../../routes";
import { bulkMessage, canReindex, canRetry, eligible, failedScript, letterKind, letterTitle, recordOf } from "./deadLetterRules";

const record = { id: "1", action: "create", lexicon: "com.example.post", collection: "com.example.post", resolvedAt: undefined };
const label = { id: "2", action: "label", lexicon: "label:com.example.mod", collection: "com.example.mod", resolvedAt: undefined };
const event = { id: "3", action: "account:delete", lexicon: null, collection: null, resolvedAt: undefined };

describe("a dead letter's kind", () => {
  test("a record's, a label's, or an identity, account, or sync event's", () => {
    expect([record, label, event].map(letterKind)).toEqual(["record", "label", "event"]);
    expect(letterTitle(record)).toBe("com.example.post");
    expect(letterTitle(event)).toBe("Account deleted");
  });

  test("a label's can't be retried; only a record's can be re-indexed", () => {
    expect([record, label, event].map(canRetry)).toEqual([true, false, true]);
    expect([record, label, event].map(canReindex)).toEqual([true, false, false]);
  });

  test("the script that failed: a label's and an event's by name, a record's by its lexicon", () => {
    expect(failedScript(record)).toEqual({ lexicon: "com.example.post" });
    expect(failedScript(label)).toEqual({ script: "label:com.example.mod" });
    expect(failedScript(event)).toEqual({ script: "account:delete" });
  });

  test("a record's URI in its parts", () => {
    expect(recordOf("at://did:plc:a/com.example.post/3k")).toEqual({ did: "did:plc:a", collection: "com.example.post", rkey: "3k" });
    expect(recordOf("at://did:plc:a/com.example.post")).toBeNull();
    expect(recordOf(null)).toBeNull();
  });
});

describe("bulk actions", () => {
  test("each goes only to the unresolved ones it applies to", () => {
    const done = { ...record, id: "4", resolvedAt: "2026-12-01T00:00:00Z" };
    expect(eligible([record, label, event, done], "retry")).toEqual(["1", "3"]);
    expect(eligible([record, label, event, done], "reindex")).toEqual(["1"]);
    expect(eligible([record, label, event, done], "dismiss")).toEqual(["1", "2", "3"]);
  });

  test("what came of one, and the first refusal when some failed", () => {
    expect(bulkMessage("retry", { succeeded: 1, failed: 0, firstError: null })).toEqual({ text: "1 failure retried.", failed: false });
    expect(bulkMessage("reindex", { succeeded: 3, failed: 1, firstError: "no record to fetch" })).toEqual({ text: "3 failures re-indexed, 1 failed: no record to fetch", failed: true });
    expect(bulkMessage("dismiss", { succeeded: null, failed: 0, firstError: null }, "com.example.post").text).toBe("Dismissed every unresolved failure in com.example.post.");
  });

  test("the fixture refuses what HappyView refuses, and counts each one", async () => {
    const api = createFixtureAdapter({ mode: "normal", latencyMs: 0 });
    const open = (await api.listDeadLetters({ limit: 100 })).deadLetters;
    const labels = open.filter((l) => l.action === "label").map((l) => l.id);
    const outcome = await api.bulkDeadLetters("retry", { ids: [...labels, open.find((l) => l.action !== "label")!.id] });
    expect(outcome).toMatchObject({ succeeded: 1, failed: labels.length });
    expect(outcome.firstError).toContain("can't be retried");
    const platform = await api.listDeadLetters({ collection: "games.gamesgamesgamesgames.platform" });
    expect(platform.deadLetters.length).toBeGreaterThan(0);
    expect(await api.bulkDeadLetters("dismiss", { all: true, collection: "games.gamesgamesgamesgames.platform" })).toEqual({ succeeded: null, failed: 0, firstError: null });
    expect((await api.listDeadLetters({ collection: "games.gamesgamesgamesgames.platform" })).deadLetters).toEqual([]);
    expect((await api.listDeadLetters({ status: "all", collection: "games.gamesgamesgamesgames.platform" })).deadLetters.length).toBe(platform.deadLetters.length + 1);
  });
});

test("a dead letter has its own address under Dead Letters", () => {
  expect(resolveCoreRoute(corePaths.deadLetter("200"))).toEqual({ screen: "dead-letter", id: "200" });
  expect(resolveCoreRoute("/scripts/dead-letters")).toEqual({ screen: "scripts", tab: "dead-letters" });
  expect(resolveCoreRoute("/scripts/dead-letters/200/x")).toEqual({ screen: "not-found" });
});
