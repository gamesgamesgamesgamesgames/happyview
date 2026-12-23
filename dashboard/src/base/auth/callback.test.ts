import { describe, expect, test } from "bun:test";
import { isSignInCallback } from "./callback";

describe("isSignInCallback", () => {
  test("a callback with a code is a fresh sign-in", () => {
    expect(isSignInCallback("?state=abc&code=xyz&iss=https%3A%2F%2Fpds.example")).toBe(true);
  });

  test("a restored session, a refused sign-in or a stray code is not", () => {
    expect(isSignInCallback("")).toBe(false);
    expect(isSignInCallback("?state=abc&error=access_denied")).toBe(false);
    expect(isSignInCallback("?code=xyz")).toBe(false);
  });
});
