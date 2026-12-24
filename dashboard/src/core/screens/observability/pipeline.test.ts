import { describe, expect, test } from "bun:test";
import { pipelineProblems } from "./problems";

const ingest = (collection: string, failed: number, timeouts = 0) => ({ collection, action: "create", records: 1000, perSecond: 1, p50Ms: 1, p95Ms: 2, scriptShare: null, failed, timeouts, deadLettered: 0 });
const script = (trigger: string, failures: number) => ({ trigger, kind: "record", layer: "x", runs: 50, failures, p50Ms: 1, p95Ms: 2, maxMs: 3, peakMemoryBytes: null, outcomes: {}, guestMeanMs: null, hostMeanMs: null });

describe("Observability › Pipeline (Trezy, Dec 3)", () => {
  test("failed, timed out and dead-lettered are flags on the same records: never added up (review, Dec 3)", () => {
    const row = { ...ingest("a.b.c", 2, 2), deadLettered: 2 };
    expect(pipelineProblems({ ingest: [row], scripts: [], deadLetters: null, running: null })[0]!.detail).toBe("2 of 1,000 ingested failed in the last 24 hours (2 timed out, 2 dead-lettered)");
    expect(pipelineProblems({ ingest: [{ ...ingest("a.b.c", 0, 3) }], scripts: [], deadLetters: null, running: null })).toEqual([]);
  });
  test("healthy is nothing to list", () => {
    expect(pipelineProblems({ ingest: [ingest("a.b.c", 0)], scripts: [script("record.index:a.b.c", 0)], deadLetters: { count: 0, more: false }, running: { count: 2, more: false } })).toEqual([]);
  });
  test("dead letters first, then failing collections worst first, then failing scripts", () => {
    const out = pipelineProblems({
      ingest: [ingest("a.b.small", 1), ingest("a.b.big", 3, 2)],
      scripts: [script("record.index:a.b.big", 4)],
      deadLetters: { count: 100, more: true },
      running: null,
    });
    expect(out.map((p) => p.key)).toEqual(["dead-letters", "ingest:a.b.big", "ingest:a.b.small", "script:record.index:a.b.big"]);
    expect(out[0]!.title).toBe("100+ records waiting in dead letters");
    expect(out[1]!.detail).toBe("3 of 1,000 ingested failed in the last 24 hours (2 timed out)");
  });
  test("a part the release can't read is left out, not counted as a problem", () => {
    expect(pipelineProblems({ ingest: null, scripts: null, deadLetters: null, running: null })).toEqual([]);
  });
});

test("an old filtered event-log link is recognised by its filters (review, Dec 3)", async () => {
  const { carriesEventFilters } = await import("./health");
  expect(carriesEventFilters(new URLSearchParams("severity=error&fixture=normal"))).toBe(true);
  expect(carriesEventFilters(new URLSearchParams("fixture=normal"))).toBe(false);
});

test("with script metrics off, it never says \"Nothing failing\" (review, Dec 3)", async () => {
  const { pipelineLead } = await import("./problems");
  const off = { ingest: null, scripts: null, deadLetters: { count: 0, more: false }, running: null, metricsOff: true };
  expect(pipelineLead(off, pipelineProblems(off))).toEqual({ metricsNote: true, ok: false });
  const on = { ...off, metricsOff: false, ingest: [], scripts: [] };
  expect(pipelineLead(on, pipelineProblems(on))).toEqual({ metricsNote: false, ok: true });
});

test("an unread part means no Nothing-failing line either (re-check, Dec 3)", async () => {
  const { pipelineLead } = await import("./problems");
  const unread = { ingest: null, scripts: [], deadLetters: { count: 0, more: false }, running: null, unread: true };
  expect(pipelineLead(unread, [])).toEqual({ metricsNote: false, ok: false });
});
