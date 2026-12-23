import { describe, expect, test } from "bun:test";
import { describe as status } from "./signIn";

describe("the sign-in status", () => {
  test("puts a submit error before the lookup", () => {
    expect(status({ status: "resolved", did: "did:plc:alice", pds: "https://pds.example" }, "Enter your handle to continue.", false)).toEqual({
      text: "Enter your handle to continue.",
      tone: "error",
    });
  });

  test("names the server a handle resolved to", () => {
    expect(status({ status: "resolved", did: "did:plc:alice", pds: "https://pds.example" }, null, false)).toEqual({ text: "Found on ", code: "https://pds.example", tone: "muted" });
  });

  test("says a session expired only while there is nothing else to say", () => {
    expect(status({ status: "idle" }, null, true).text).toBe("Your session expired. Sign in again to continue.");
    expect(status({ status: "idle" }, null, false).text).toBe("");
  });
});
