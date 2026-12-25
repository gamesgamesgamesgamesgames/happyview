import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { AdminApiError, SPACE_IDENTITY_UNAVAILABLE } from "../../data/api";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import type { SpaceIdentity } from "../../data/types";
import { describeChange, documentOf, keepDraft, keyPositions, needsReauth, parseChanges, takeDraft } from "./spaceIdentity";


function memoryStorage(): Storage {
  const items = new Map<string, string>();
  return {
    get length() {
      return items.size;
    },
    clear: () => items.clear(),
    getItem: (k) => items.get(k) ?? null,
    key: (i) => [...items.keys()][i] ?? null,
    removeItem: (k) => void items.delete(k),
    setItem: (k, v) => void items.set(k, v),
  };
}

const identity: SpaceIdentity = {
  did: "did:plc:abc",
  rotationKeys: [
    { key: "did:key:zHV", holder: "happyview" },
    { key: "did:key:zCreator", holder: "creator" },
  ],
  verificationMethods: { atproto: "did:key:zSign" },
  services: { atproto_pds: { type: "AtprotoPersonalDataServer", endpoint: "https://hv.example" } },
  alsoKnownAs: [],
  headCid: "bafy",
  headCreatedAt: "2026-12-01T00:00:00Z",
  happyviewCanSign: true,
  operations: [],
};

const none = {
  rotationKeysAdded: [],
  rotationKeysRemoved: [],
  rotationKeysReordered: false,
  verificationMethodsChanged: [],
  servicesChanged: [],
  alsoKnownAsChanged: false,
  relinquishes: false,
  warnings: [],
};

describe("space identity helpers", () => {
  test("a change reads as one line per part", () => {
    expect(describeChange(none)).toEqual([]);
    expect(describeChange({ ...none, rotationKeysAdded: ["did:key:zNew"], servicesChanged: ["atproto_pds"], relinquishes: true })).toEqual([
      "Adds rotation key did:key:zNew",
      "Changes services: atproto_pds",
      "Drops this instance's rotation key",
    ]);
  });

  test("the editor starts from the document and takes only its four parts", () => {
    const text = JSON.stringify(documentOf(identity));
    expect(parseChanges(text)).toEqual({ changes: documentOf(identity) });
    expect(parseChanges("{")).toEqual({ error: "This isn't valid JSON." });
    expect(parseChanges("[]")).toEqual({ error: "Write an object." });
    expect("error" in parseChanges('{"prev":"x"}')).toBe(true);
  });

  test("a key can go first, between, or last", () => {
    expect(keyPositions(2).map((p) => p.label)).toEqual(["1 (highest authority)", "2", "3 (lowest)"]);
  });

  test("a draft comes back once, for its own space and tab", () => {
    const storage = memoryStorage();
    keepDraft("s1", { kind: "export", confirmDid: "did:plc:abc" }, storage);
    expect(takeDraft("s2", ["export"], storage)).toBeNull();
    expect(takeDraft("s1", ["undelegate"], storage)).toBeNull();
    expect(takeDraft("s1", ["export"], storage)).toEqual({ kind: "export", confirmDid: "did:plc:abc" });
    expect(takeDraft("s1", ["export"], storage)).toBeNull();
  });
});

describe("space identity in the fixtures", () => {
  beforeEach(() => {
    (globalThis as { sessionStorage?: Storage }).sessionStorage = memoryStorage();
  });
  afterEach(() => {
    delete (globalThis as { sessionStorage?: Storage }).sessionStorage;
  });

  test("an action wants a sign-in for itself, and spends it", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const [space] = (await api.listSpaces()).spaces;
    const before = await api.getSpaceIdentity(space!.id);
    const add = () => api.spaceIdentity.addRotationKey(space!.id, { key: "did:key:zNew", position: 1, confirmDid: before.did });
    await expect(add()).rejects.toMatchObject({ code: "ReauthRequired" });
    await expect(api.spaceIdentity.addRotationKey(space!.id, { key: "did:key:zNew", confirmDid: "did:plc:wrong" })).rejects.toMatchObject({ status: 400 });
    expect(await api.spaceIdentity.reauthSignIn(`rotation-keys:${space!.id}`, "/back")).toBe("/back");
    expect((await add()).rotationKeysAdded).toEqual(["did:key:zNew"]);
    const after = await api.getSpaceIdentity(space!.id);
    expect(after.rotationKeys.map((k) => k.key)[1]).toBe("did:key:zNew");
    expect(after.operations).toHaveLength(1);
    await expect(api.spaceIdentity.addRotationKey(space!.id, { key: "did:key:zOther", confirmDid: before.did })).rejects.toMatchObject({ code: "ReauthRequired" });
  });

  test("a preview flags dropping the instance's key, and submitting needs it confirmed", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const [space] = (await api.listSpaces()).spaces;
    const current = await api.getSpaceIdentity(space!.id);
    const changes = { rotationKeys: current.rotationKeys.slice(1).map((k) => k.key) };
    const preview = await api.spaceIdentity.previewOperation(space!.id, changes);
    expect(preview.relinquishes).toBe(true);
    await api.spaceIdentity.reauthSignIn(`operations:${space!.id}`, "/back");
    const confirm = { confirmDid: current.did, relinquish: false, acknowledgeWarnings: false };
    await expect(api.spaceIdentity.submitOperation(space!.id, changes, confirm)).rejects.toMatchObject({ status: 400 });
    await api.spaceIdentity.submitOperation(space!.id, changes, { ...confirm, relinquish: true });
    expect((await api.getSpaceIdentity(space!.id)).happyviewCanSign).toBe(false);
  });
});

describe("space identity in the HappyView adapter", () => {
  const calls: { method: string; path: string; json?: unknown; cache?: RequestCache }[] = [];
  const send = async ({ method, path, json, cache }: AdminRequest) => {
    calls.push({ method, path, json, cache });
    if (path.endsWith("/rotation-keys")) return new Response(JSON.stringify({ error: "ReauthRequired", message: "sign in again to confirm this action" }), { status: 401 });
    return new Response(JSON.stringify(path.endsWith("/identity") ? identity : none), { status: 200 });
  };

  test("reads work everywhere; the actions only where the instance's session is", async () => {
    const api = createHappyViewAdapter({ send });
    expect(api.capabilities.spaceIdentity).toBe(false);
    expect((await api.getSpaceIdentity("s 1")).did).toBe("did:plc:abc");
    expect(calls.at(-1)).toMatchObject({ method: "GET", path: "/admin/spaces/s%201/identity" });
    const refused = await api.spaceIdentity.previewOperation("s1", {}).catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(AdminApiError);
    expect((refused as AdminApiError).message).toBe(SPACE_IDENTITY_UNAVAILABLE);
  });

  test("the routes, their bodies and the sign-in they ask for", async () => {
    const api = createHappyViewAdapter({ send, reauthSignIn: async (action, back) => `/auth/login?reauth_for=${action}&back=${back}` });
    expect(api.capabilities.spaceIdentity).toBe(true);
    const refused = await api.spaceIdentity.addRotationKey("s1", { key: "did:key:zNew", position: 0, confirmDid: "did:plc:abc" }).catch((e: unknown) => e);
    expect(needsReauth(refused)).toBe(true);
    expect((refused as AdminApiError).kind).toBe("invalid");
    await api.spaceIdentity.previewOperation("s1", { alsoKnownAs: [] });
    expect(calls.at(-1)).toMatchObject({ method: "POST", path: "/admin/spaces/s1/identity/operations", json: { changes: { alsoKnownAs: [] }, dryRun: true } });
    await api.spaceIdentity.submitOperation("s1", { alsoKnownAs: [] }, { confirmDid: "did:plc:abc", relinquish: false, acknowledgeWarnings: true });
    expect(calls.at(-1)?.json).toEqual({ changes: { alsoKnownAs: [] }, confirmDid: "did:plc:abc", confirmRelinquish: false, acknowledgeWarnings: true });
    await api.spaceIdentity.exportRotationKey("s1", "did:plc:abc");
    expect(calls.at(-1)).toMatchObject({ path: "/admin/spaces/s1/identity/export-rotation-key", json: { confirmDid: "did:plc:abc" }, cache: "no-store" });
    expect(await api.spaceIdentity.reauthSignIn("export:s1", "/here")).toBe("/auth/login?reauth_for=export:s1&back=/here");
  });
});
