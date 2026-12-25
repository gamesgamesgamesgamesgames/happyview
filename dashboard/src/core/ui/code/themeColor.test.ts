import { expect, test } from "bun:test";
import { sixDigitHex } from "./themeColor";

test("a minified token becomes six-digit hex, and anything Monaco can't take falls back", () => {
  expect(sixDigitHex("#fff", "#000000")).toBe("#ffffff");
  expect(sixDigitHex("#0B0", "#000000")).toBe("#00BB00");
  expect(sixDigitHex("#141619", "#000000")).toBe("#141619");
  expect(sixDigitHex("oklch(0.2 0 0)", "#0d0d0d")).toBe("#0d0d0d");
  expect(sixDigitHex("", "#0d0d0d")).toBe("#0d0d0d");
});
