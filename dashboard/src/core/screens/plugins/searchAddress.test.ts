import { describe, expect, test } from "bun:test";
import { SearchAddress } from "./searchAddress";

function clock() {
  const pending = new Set<() => void>();
  return {
    schedule: (run: () => void) => {
      pending.add(run);
      return () => pending.delete(run);
    },
    get waiting() {
      return pending.size;
    },
    pause() {
      for (const run of [...pending]) {
        pending.delete(run);
        run();
      }
    },
  };
}

const INSTALLED = "/plugins?q=lua";
const REGISTRY = "/plugins/add?q=lua";

describe("a search and its address", () => {
  test("typing writes the address once, when it pauses", () => {
    const time = clock();
    const address = new SearchAddress("/plugins", time.schedule);
    const writes: string[] = [];
    for (const q of ["l", "lu", "lua"]) address.want(`/plugins?q=${q}`, (to) => writes.push(to));
    expect(time.waiting).toBe(1);
    time.pause();
    expect(writes).toEqual([INSTALLED]);
  });

  test("the page's own write doesn't set the search back", () => {
    const time = clock();
    const address = new SearchAddress("/plugins", time.schedule);
    address.want(INSTALLED, () => {});
    time.pause();
    expect(address.arrived(INSTALLED)).toBe(false);
  });

  test("Back before the write lands drops it, and doesn't rewrite the page it returns to", () => {
    const time = clock();
    const address = new SearchAddress(INSTALLED, time.schedule);
    const writes: string[] = [];
    address.go(REGISTRY);
    address.want("/plugins/add?q=luax", (to) => writes.push(to));
    expect(address.arrived(INSTALLED)).toBe(true);
    expect(time.waiting).toBe(0);
    address.want(INSTALLED, (to) => writes.push(to));
    time.pause();
    expect(writes).toEqual([]);
  });

  test("a switch or a filter is the page's own: it lands without resetting the search", () => {
    const time = clock();
    const address = new SearchAddress(INSTALLED, time.schedule);
    address.want("/plugins?q=luax", () => {});
    address.go("/plugins/add?q=luax");
    expect(time.waiting).toBe(0);
    expect(address.arrived("/plugins/add?q=luax")).toBe(false);
  });

  test("stopping drops a pending write", () => {
    const time = clock();
    const address = new SearchAddress("/plugins", time.schedule);
    address.want(INSTALLED, () => {
      throw new Error("written after stop");
    });
    address.stop();
    expect(time.waiting).toBe(0);
  });
});
