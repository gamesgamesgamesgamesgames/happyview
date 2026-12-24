import { expect, test } from "bun:test";
import type { HappyViewSession } from "@happyview/oauth-client-browser";
import { adapterFor, connect, disconnect, followFeatures, instance } from "./instance";

test("every release-gated feature is on, whatever version the server reports (parity audit, Dec 23)", () => {
  const api = adapterFor(() => Promise.resolve(Response.json({ version: "0.1.0" })));
  expect(api.capabilities).toMatchObject({ ruleEdits: true, rateLimitToggle: true, patchRequests: true, spaceConsent: true, rateLimitOff: true, identityModes: true, domainWrites: true });
});

test("a server a platform manages keeps its domains to the platform (parity audit, Dec 23)", async () => {
  const asked: string[] = [];
  const session = {
    did: "did:plc:alice",
    fetchHandler: (path: string) => (asked.push(path), Promise.resolve(Response.json({ platform_managed: true, features: { space_inspector: true } }))),
  } as unknown as HappyViewSession;
  connect(session);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(instance.get()?.api.capabilities.domainWrites).toBe(false);
  expect(instance.get()).toMatchObject({ viewerDid: "did:plc:alice", spaceInspector: true });
  await instance.get()!.api.getFeatures();
  expect(asked.filter((path) => path === "/config")).toEqual(["/config"]);
  disconnect();
});

test("the Spaces sidebar follows the inspector flag when it's turned off", async () => {
  let inspector = true;
  const session = {
    did: "did:plc:alice",
    fetchHandler: () => Promise.resolve(Response.json({ features: { space_inspector: inspector } })),
  } as unknown as HappyViewSession;
  connect(session);
  await new Promise((resolve) => setTimeout(resolve, 0));
  const api = instance.get()!.api;
  expect(instance.get()?.spaceInspector).toBe(true);
  inspector = false;
  followFeatures();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(instance.get()).toMatchObject({ spaceInspector: false, viewerDid: "did:plc:alice" });
  expect(instance.get()?.api).toBe(api);
  disconnect();
});
