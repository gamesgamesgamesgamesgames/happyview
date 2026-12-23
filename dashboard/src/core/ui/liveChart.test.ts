import { describe, expect, test } from "bun:test";
import { addSample, LIVE_WINDOW_MS, niceTop } from "./liveChart";

describe("live charts (Observability › Jetstream, Dec 3)", () => {
  test("readings older than the window drop off; a repeated reading isn't added twice", () => {
    let all = addSample([], { at: 0, value: 1 });
    all = addSample(all, { at: 0, value: 1 });
    expect(all.length).toBe(1);
    all = addSample(all, { at: 5_000, value: null });
    all = addSample(all, { at: LIVE_WINDOW_MS + 1, value: 3 });
    expect(all.map((s) => s.at)).toEqual([5_000, 5_001, LIVE_WINDOW_MS + 1]);
  });
  test("the scale tops out at a round number", () => {
    expect([0, 0.4, 3, 7, 840, 1260].map(niceTop)).toEqual([1, 0.5, 5, 10, 1000, 2000]);
  });
});

describe("the database's disk bar (Dec 3)", () => {
  test("shares of database, WAL and free; none without free space; WAL only for SQLite", async () => {
    const { diskShares } = await import("../screens/observability/health");
    const disk = { dbBytes: 6, walBytes: 2, dbFree: 12, tempFree: null, sameFilesystem: true, dbPath: "/d", tempPath: "/t" };
    expect(diskShares(disk, true)).toEqual({ db: 0.3, wal: 0.1, free: 0.6 });
    expect(diskShares(disk, false)).toEqual({ db: 6 / 18, wal: 0, free: 12 / 18 });
    expect(diskShares({ ...disk, dbFree: null }, true)).toBeUndefined();
  });
});

test("a gap from a hidden tab breaks the line", () => {
  const all = addSample(addSample([], { at: 0, value: 1 }), { at: 60_000, value: 2 });
  expect(all.map((s) => s.value)).toEqual([1, null, 2]);
});

test("the first reading after a gap is drawn on its own", async () => {
  const { lone } = await import("./liveChart");
  const all = [{ at: 0, value: 1 }, { at: 5_000, value: 2 }, { at: 5_001, value: null }, { at: 60_000, value: 3 }];
  expect(lone(all).map((s) => s.at)).toEqual([60_000]);
});
