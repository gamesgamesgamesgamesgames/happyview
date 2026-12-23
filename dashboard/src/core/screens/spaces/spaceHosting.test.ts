import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { AdminApiError } from "../../data/api";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import type { SpaceHandoff } from "../../data/types";
import { hostingActions } from "./hosting";


const handoff = (over: Partial<SpaceHandoff> = {}): SpaceHandoff => ({
  id: "ho-1",
  kind: "space_did",
  targetPds: "https://pds.example.com",
  handle: "x.pds.example.com",
  step: "frozen",
  state: "active",
  error: null,
  startedBy: "did:plc:me",
  switchedAt: null,
  watchUntil: null,
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
  move: null,
  ...over,
});

const move = (m: Partial<NonNullable<SpaceHandoff["move"]>>) => handoff({ kind: "user_authority", move: { importStartedAt: null, importedAt: null, heldAt: null, ...m } });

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

describe("what can be done with a space's hosting", () => {
  test("by where it's hosted and the move under way", () => {
    expect(hostingActions("hosted", null)).toEqual(["handoff"]);
    expect(hostingActions("hosted", handoff({ state: "cancelled" }))).toEqual(["handoff"]);
    expect(hostingActions("delegated", handoff({ state: "completed" }))).toEqual(["undelegate"]);
    expect(hostingActions("handing_off", handoff({ state: "failed" }))).toEqual(["undelegate"]);
    expect(hostingActions("handing_off", handoff())).toEqual(["handoff-cancel"]);
    expect(hostingActions("handing_off", handoff({ state: "cancelling" }))).toEqual([]);
    expect(hostingActions("handing_off", move({}))).toEqual(["move-cancel", "move-abandon"]);
    expect(hostingActions("handing_off", move({ importStartedAt: "2026-12-01T00:00:00Z" }))).toEqual(["move-abandon"]);
    expect(hostingActions("handing_off", move({ importStartedAt: "2026-12-01T00:00:00Z", heldAt: "2026-12-01T00:01:00Z" }))).toEqual([
      "move-finish",
      "move-release",
      "move-abandon",
    ]);
  });

});

describe("hosting in the fixtures", () => {
  beforeEach(() => {
    (globalThis as { sessionStorage?: Storage }).sessionStorage = memoryStorage();
  });
  afterEach(() => {
    delete (globalThis as { sessionStorage?: Storage }).sessionStorage;
  });

  test("a hand-off starts, after a sign-in, and cancels", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const space = (await api.listSpaces()).spaces[0]!;
    const { did } = await api.getSpaceIdentity(space.id);
    const input = { targetPds: "https://pds.example.com", confirmDid: did, confirmNewMembersNeedSpacesPds: true, confirmDropPublishedMembers: false };
    await expect(api.spaceIdentity.startHandoff(space.id, input)).rejects.toMatchObject({ code: "ReauthRequired" });
    await expect(api.spaceIdentity.startHandoff(space.id, { ...input, confirmNewMembersNeedSpacesPds: false })).rejects.toMatchObject({ status: 400 });
    await api.spaceIdentity.reauthSignIn(`handoff:${space.id}`, "/back");
    const { id } = await api.spaceIdentity.startHandoff(space.id, input);
    expect((await api.getSpaceHandoff(space.id)).hosting).toBe("handing_off");
    await api.spaceIdentity.reauthSignIn(`handoff-cancel:${id}`, "/back");
    await api.spaceIdentity.cancelHandoff(space.id, id, did);
    expect((await api.getSpaceHandoff(space.id)).hosting).toBe("hosted");
  });

  test("a held move releases only once the copy is checked for", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const space = (await api.listSpaces()).spaces[3]!;
    const status = await api.getSpaceHandoff(space.id);
    expect(status.handoff?.move?.heldAt).toBeTruthy();
    const { did } = await api.getSpaceIdentity(space.id);
    const refused = await api.spaceIdentity.releaseMove(space.id, did).catch((e: unknown) => e);
    expect(refused).toMatchObject({ code: "CopyRemains" });
    await api.spaceIdentity.reauthSignIn(`move-release:${space.id}`, "/back");
    await api.spaceIdentity.releaseMove(space.id, did, "listRecords on the PDS returned none");
    expect((await api.getSpaceHandoff(space.id)).hosting).toBe("hosted");
  });

  test("a move whose import hasn't been sent can be cancelled, not finished", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const space = (await api.listSpaces()).spaces[4]!;
    const { did } = await api.getSpaceIdentity(space.id);
    await api.spaceIdentity.reauthSignIn(`move-finish:${space.id}`, "/back");
    await expect(api.spaceIdentity.finishMove(space.id, did)).rejects.toMatchObject({ status: 409 });
    await api.spaceIdentity.reauthSignIn(`move-cancel:${space.id}`, "/back");
    await api.spaceIdentity.cancelMove(space.id, did);
    expect((await api.getSpaceHandoff(space.id)).hosting).toBe("hosted");
  });
});

describe("hosting in the HappyView adapter", () => {
  const calls: { method: string; path: string; json?: unknown }[] = [];
  const send = async ({ method, path, json }: AdminRequest) => {
    calls.push({ method, path, json });
    if (path.endsWith("/move/release")) {
      return new Response(JSON.stringify({ error: "CopyRemains", message: "a space is, or may be, still at this address", remove: "Delete it on the PDS." }), { status: 409 });
    }
    if (path.endsWith("/handoff") && method === "GET") return new Response(JSON.stringify({ hosting: "hosted", handoff: null }), { status: 200 });
    return new Response(method === "POST" && path.endsWith("/handoff") ? JSON.stringify({ id: "ho-9" }) : null, { status: method === "POST" && path.endsWith("/handoff") ? 202 : 204 });
  };
  const api = createHappyViewAdapter({ send, reauthSignIn: async () => "/login" });

  test("the routes and their bodies", async () => {
    expect(await api.getSpaceHandoff("s1")).toEqual({ hosting: "hosted", handoff: null });
    const input = { targetPds: "https://pds.example.com", confirmDid: "did:plc:abc", confirmNewMembersNeedSpacesPds: true, confirmDropPublishedMembers: false };
    expect(await api.spaceIdentity.startHandoff("s1", input)).toEqual({ id: "ho-9" });
    expect(calls.at(-1)).toMatchObject({ method: "POST", path: "/admin/spaces/s1/handoff", json: input });
    await api.spaceIdentity.cancelHandoff("s1", "ho 9", "did:plc:abc");
    expect(calls.at(-1)).toMatchObject({ path: "/admin/spaces/s1/handoff/ho%209/cancel", json: { confirmDid: "did:plc:abc" } });
    for (const [act, path] of [
      [api.spaceIdentity.undelegate, "/admin/spaces/s1/undelegate"],
      [api.spaceIdentity.cancelMove, "/admin/spaces/s1/move/cancel"],
      [api.spaceIdentity.finishMove, "/admin/spaces/s1/move/finish"],
      [api.spaceIdentity.abandonMove, "/admin/spaces/s1/move/abandon"],
    ] as const) {
      await act("s1", "did:plc:abc");
      expect(calls.at(-1)).toMatchObject({ method: "POST", path, json: { confirmDid: "did:plc:abc" } });
    }
  });

  test("a copy that remains is refused with what to do about it", async () => {
    const refused = await api.spaceIdentity.releaseMove("s1", "did:plc:abc", "checked").catch((e: unknown) => e);
    expect(calls.at(-1)?.json).toEqual({ confirmDid: "did:plc:abc", confirmCopyRemoved: "checked" });
    expect(refused).toBeInstanceOf(AdminApiError);
    expect(refused).toMatchObject({ code: "CopyRemains", status: 409, detail: "Delete it on the PDS." });
  });
});
