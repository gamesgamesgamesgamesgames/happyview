import { describe, expect, it } from "vitest";

import { defaultDisposals, everyChosen } from "./lexicon-disposal";

const ids = ["com.x.a", "com.x.b"];

describe("defaultDisposals", () => {
  it("keeps each lexicon by default", () => {
    expect(defaultDisposals(ids, true)).toEqual({
      "com.x.a": "keep",
      "com.x.b": "keep",
    });
  });

  it("chooses nothing for an operator who may not keep one", () => {
    expect(defaultDisposals(ids, false)).toEqual({});
    expect(everyChosen(ids, defaultDisposals(ids, false))).toBe(false);
  });
});

describe("everyChosen", () => {
  it("waits for a choice for each lexicon", () => {
    expect(everyChosen(ids, { "com.x.a": "remove" })).toBe(false);
    expect(everyChosen(ids, { "com.x.a": "remove", "com.x.b": "remove" })).toBe(
      true,
    );
  });
});
