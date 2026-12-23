import { expect, test } from "bun:test";
import { adapterFor } from "./instance";

test("every release-gated feature is on, whatever version the server reports (parity audit, Dec 23)", () => {
  const api = adapterFor(() => Promise.resolve(Response.json({ version: "0.1.0" })));
  expect(api.capabilities).toMatchObject({ ruleEdits: true, rateLimitToggle: true, patchRequests: true, spaceConsent: true, rateLimitOff: true, identityModes: true });
});
