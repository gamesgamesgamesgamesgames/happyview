import { describe, expect, it } from "bun:test";
import { builtinCall, signatureParams } from "./signature";

describe("builtin signature help", () => {
  it("finds the call around the cursor and which argument it is in", () => {
    expect(builtinCall('local s = string.format("%d", ')).toEqual({ name: "string.format", argument: 1 });
    expect(builtinCall("print(")).toEqual({ name: "print", argument: 0 });
    expect(builtinCall("s:format(a, f(b, c), ")).toEqual({ name: "s:format", argument: 2 });
    expect(builtinCall("local x = 1")).toBeUndefined();
  });

  it("reads parameters from a signature, optional ones unbracketed", () => {
    expect(signatureParams("string.sub(s, i, [j])")).toEqual(["s", "i", "j"]);
    expect(signatureParams("os.time()")).toEqual([]);
  });
});
