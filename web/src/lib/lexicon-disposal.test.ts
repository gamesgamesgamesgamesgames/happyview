import { describe, expect, it } from "vitest";

import { defaultDisposals } from "./lexicon-disposal";

describe("defaultDisposals", () => {
  it("keeps each lexicon by default", () => {
    expect(defaultDisposals(["com.x.a", "com.x.b"], true)).toEqual({
      "com.x.a": "keep",
      "com.x.b": "keep",
    });
  });

  it("removes each lexicon for an operator who may not keep one", () => {
    expect(defaultDisposals(["com.x.a", "com.x.b"], false)).toEqual({
      "com.x.a": "remove",
      "com.x.b": "remove",
    });
  });
});
