import { describe, expect, test } from "bun:test";
import { AdminApiError } from "./api";
import { createFixtureAdapter } from "./fixtures";
import { createHappyViewAdapter } from "./happyview";
import { canSyncPlc } from "../screens/identity/rules";

describe("identity setup steps (port of HappyView's /setup)", () => {
  test("a mode change is one checked step; a did:plc registers once and exports its key before completing", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    // A refused change leaves the identity as it was (review, Dec 3).
    await expect(api.identitySetup.changeMode("attach_account")).rejects.toThrow("Choose the account");
    expect(await api.getServiceIdentity()).toMatchObject({ mode: "did_web", setupComplete: true });
    await api.identitySetup.changeMode("did_plc");
    expect(await api.getServiceIdentity()).toMatchObject({ mode: "did_plc", did: null, setupComplete: false });
    const first = await api.identitySetup.registerPlc();
    // Idempotent: the same DID again.
    expect(await api.identitySetup.registerPlc()).toEqual(first);
    expect((await api.getServiceIdentity())?.did).toBe(first.did);
    expect((await api.identitySetup.rotationKey()).size).toBe(32);
    await api.identitySetup.complete();
    await expect(api.identitySetup.rotationKey()).rejects.toThrow("already complete");
  });

  test("attaching an account: a sign-in state is accepted once; progress survives a reload; the code lists the instance", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    await api.identitySetup.changeMode("attach_account", "did:plc:attached");
    const { url, state } = await api.identitySetup.attachSignIn("alice.test", "/projects/x/service-identity");
    expect(new URL(url, "https://x").searchParams.get("attach_state")).toBe(state);
    await expect(api.identitySetup.attachConfirm("fixture-made-up")).rejects.toThrow("expired");
    await api.identitySetup.attachConfirm(state);
    await expect(api.identitySetup.attachConfirm(state)).rejects.toThrow("expired");
    await api.identitySetup.requestPlcToken();
    expect((await api.identitySetup.status()).attach).toEqual({ signedIn: true, codeRequested: true });
    await expect(api.identitySetup.submitPlcToken("1")).rejects.toThrow("wasn't accepted");
    await api.identitySetup.submitPlcToken("ABCDE-12345");
    expect(await api.identitySetup.checkPlc()).toBe(true);
    await api.identitySetup.complete();
    expect(await api.getServiceIdentity()).toMatchObject({ mode: "attach_account", did: "did:plc:attached", setupComplete: true });
  });

  test("after setup: an attached account signs in again and syncs with a code; a did:plc syncs at once", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    await api.identitySetup.changeMode("attach_account", "did:plc:attached");
    await api.identitySetup.submitPlcToken("ABCDE-12345");
    await api.identitySetup.complete();
    await expect(api.identitySetup.attachSignIn("did:plc:attached", "/x")).rejects.toThrow("already complete");
    expect((await api.identitySetup.attachSignIn("did:plc:attached", "/x", { reauth: true })).url).toContain("attach_state=");
    await expect(api.syncPlc()).rejects.toThrow("Only a registered did:plc");
    await api.requestSyncCode();
    await api.submitSyncCode("ABCDE-12345");
    // Leaving an attachment needs its DID typed; a stale page gets a 409.
    await expect(api.identitySetup.changeMode("did_plc")).rejects.toThrow("Type the current DID");
    await expect(api.identitySetup.changeMode("did_plc", undefined, { expectedMode: "did_web", confirmDid: "did:plc:attached" })).rejects.toThrow("Someone else changed");
    await api.identitySetup.changeMode("did_plc", undefined, { expectedMode: "attach_account", confirmDid: "did:plc:attached" });
    await api.identitySetup.registerPlc();
    await api.identitySetup.complete();
    await api.syncPlc();
  });

  test("HappyView, until it takes the steps from a ticket: not offered, no Sync, and each step says where to do it", async () => {
    const api = createHappyViewAdapter({ send: async () => new Response("null") });
    expect(api.capabilities.identityModes).toBe(false);
    const plc = { mode: "did_plc", did: "did:plc:abc", attachedAccountDid: null, setupComplete: true, updatedAt: null };
    expect(canSyncPlc(api.capabilities.identityModes, true, plc)).toBe(false);
    expect(canSyncPlc(true, true, plc)).toBe(true);
    expect(canSyncPlc(true, false, plc)).toBe(false);
    expect(canSyncPlc(true, true, { ...plc, setupComplete: false })).toBe(false);
    const refused = await api.identitySetup.changeMode("did_web").catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(AdminApiError);
    expect((refused as AdminApiError).kind).toBe("unavailable");
  });
});

describe("a service entry's XRPC access (Trezy, Dec 3)", () => {
  test("only the mode and the bindings that changed are sent; all sends no bindings", async () => {
    const { accessChanges } = await import("../screens/identity/rules");
    expect(accessChanges({ access: "specific", bound: ["a.b.c", "d.e.f"] }, { access: "specific", bound: new Set(["a.b.c", "g.h.i"]) })).toEqual({
      access: null,
      add: ["g.h.i"],
      remove: ["d.e.f"],
    });
    expect(accessChanges({ access: "specific", bound: ["a.b.c"] }, { access: "all", bound: new Set() })).toEqual({ access: "all", add: [], remove: [] });
  });

  test("the fixtures keep bindings and mode as the instance does", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const host = (await api.listServiceEntries()).find((e) => e.fragment === "#atproto_space_host")!;
    expect(await api.serviceEntryXrpcs(host.id)).toEqual(["games.gamesgamesgamesgames.createGame", "games.gamesgamesgamesgames.getGame"]);
    await api.bindServiceEntryXrpcs(host.id, ["games.gamesgamesgamesgames.listGames"], ["games.gamesgamesgamesgames.createGame"]);
    expect(await api.serviceEntryXrpcs(host.id)).toEqual(["games.gamesgamesgamesgames.getGame", "games.gamesgamesgamesgames.listGames"]);
    await api.setServiceEntryAccess(host.id, "all");
    expect((await api.listServiceEntries()).find((e) => e.id === host.id)?.access).toBe("all");
  });
});
