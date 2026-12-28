import { describe, expect, it } from "vitest";

import { changeText } from "./lexicon-changes";

describe("changeText", () => {
  it("names the path and the change", () => {
    expect(changeText({ path: "defs.main", kind: "key_changed" })).toBe(
      "defs.main: changes the record key",
    );
  });

  it("names the types and constraints involved", () => {
    expect(
      changeText({
        path: "defs.main.record.properties.a",
        kind: "type_changed",
        from: "string",
        to: "integer",
      }),
    ).toBe(
      "defs.main.record.properties.a: changes its type from string to integer",
    );
    expect(
      changeText({ path: "p", kind: "constraint_changed", name: "maxLength" }),
    ).toBe("p: changes maxLength");
  });
});
