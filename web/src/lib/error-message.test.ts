import { describe, expect, it } from "vitest";

import {
  LEXICON_CONFLICT,
  NOT_INSTALLABLE_HERE,
  errorMessage,
} from "./error-message";

describe("errorMessage", () => {
  it("shows a 429's message", () => {
    const message =
      "Requests from your network address have used their budget on this server. Try again in 7 seconds.";
    expect(
      errorMessage({
        error: "RateLimited",
        message,
        budget: "address",
      } as never),
    ).toBe(message);
  });

  it("shows why a plugin is refused here", () => {
    const message =
      "record_scripts entry 'com.x.a' needs the capability 'record_scripts:named'";
    expect(errorMessage({ error: NOT_INSTALLABLE_HERE, message })).toBe(
      message,
    );
  });

  it("shows why a lexicon conflicts with a plugin", () => {
    const message =
      "record_scripts entry 'com.x.a' needs the capability 'record_scripts:named', because this instance already has a different copy of it from another source";
    expect(errorMessage({ error: LEXICON_CONFLICT, message })).toBe(message);
  });

  it("names any other error", () => {
    expect(errorMessage({ error: "NotFound", message: "no such record" })).toBe(
      "NotFound",
    );
    expect(errorMessage({ message: "no name" })).toBeUndefined();
  });

  it("shows an internal error's correlation id", () => {
    expect(
      errorMessage({
        error: "Internal server error",
        correlationId: "00c0ffee00c0ffee",
      }),
    ).toBe("Internal server error (00c0ffee00c0ffee)");
  });
});
