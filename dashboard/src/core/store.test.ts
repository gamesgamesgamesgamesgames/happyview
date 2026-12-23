import { describe, expect, test } from "bun:test";
import { createStore } from "./store";

describe("createStore", () => {
  test("tells subscribers about changes, not about the same value again", () => {
    const store = createStore({ count: 0 });
    let calls = 0;
    const off = store.subscribe(() => calls++);
    store.set((current) => ({ count: current.count + 1 }));
    store.set(store.get());
    expect(store.get()).toEqual({ count: 1 });
    expect(calls).toBe(1);
    off();
    store.set({ count: 2 });
    expect(calls).toBe(1);
  });
});
