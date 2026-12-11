import { describe, expect, it } from "vitest";

import { errorMessage } from "./error-message";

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

  it("names any other error", () => {
    expect(errorMessage({ error: "NotFound", message: "no such record" })).toBe(
      "NotFound",
    );
    expect(errorMessage({ message: "no name" })).toBeUndefined();
  });
});
