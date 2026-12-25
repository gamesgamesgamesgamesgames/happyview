import { describe, expect, test } from "bun:test";
import { resolveConfig } from "./config";

describe("resolveConfig", () => {
  const origin = "https://hv.example";

  test("the file wins, the build's environment fills gaps, and the instance defaults to this origin", () => {
    expect(resolveConfig({ clientKey: "hvc_file" }, { clientKey: "hvc_env", instanceUrl: "" }, origin)).toEqual({
      instanceUrl: origin,
      clientKey: "hvc_file",
      clientId: `${origin}/client-metadata.json`,
    });
    expect(resolveConfig({}, { clientKey: "hvc_env", instanceUrl: "https://other.example" }, origin)).toMatchObject({ instanceUrl: "https://other.example", clientKey: "hvc_env" });
  });

  test("a missing key or a malformed URL is a message, not a client", () => {
    expect(resolveConfig({}, {}, origin)).toContain("clientKey");
    expect(resolveConfig({ clientKey: "k", instanceUrl: "not a url" }, {}, origin)).toContain("isn't a URL");
  });
});
