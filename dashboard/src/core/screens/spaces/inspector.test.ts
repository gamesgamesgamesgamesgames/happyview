import { describe, expect, test } from "bun:test";
import { AdminApiError } from "../../data/api";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { appAccessLabel, asDownload, authorChoices, blobCids, conversionBody, durationLabel, grantDurations, inspectorClosed, namedApps, previewType, ruleLabel, timeLeft } from "./inspector";

const app = (id: string) => ({ kind: "app" as const, app: id });

describe("the space inspector's rules", () => {
  test("grant lengths stop at the instance's maximum, which is always offered", () => {
    expect(grantDurations(60)).toEqual([5, 15, 30, 60]);
    expect(grantDurations(90)).toEqual([5, 15, 30, 60, 90]);
    expect(grantDurations(10080)).toEqual([5, 15, 30, 60, 120, 240, 480, 10080]);
  });

  test("lengths and time left read as people say them", () => {
    expect([5, 60, 90, 120, 1440, 10080].map(durationLabel)).toEqual(["5 minutes", "1 hour", "1.5 hours", "2 hours", "1 day", "7 days"]);
    expect(timeLeft(65_000)).toBe("1:05 left");
    expect(timeLeft(3_725_000)).toBe("1:02:05 left");
    expect(timeLeft(-5)).toBe("0:00 left");
  });

  test("finds each blob a record references once, however deep", () => {
    const blob = (cid: string) => ({ $type: "blob", ref: { $link: cid }, mimeType: "image/png", size: 1 });
    expect(blobCids({ image: blob("a"), gallery: [blob("b"), { inner: blob("a") }], ref: { $link: "not-a-blob" } })).toEqual(["a", "b"]);
    expect(blobCids("text")).toEqual([]);
  });

  test("policies and app access in words", () => {
    expect([{ kind: "public" as const }, { kind: "members" as const }, app("did:web:a#x"), { kind: "other" as const, type: "x#y" }].map(ruleLabel)).toEqual(["Anyone", "Members", "Its managing app", "x#y"]);
    expect(appAccessLabel({ kind: "allow-list", allowed: ["a", "b"] })).toBe("2 apps on its allow list");
    expect(appAccessLabel({ kind: "open" })).toBe("Any app");
    expect(namedApps([app("a"), { kind: "members" }, app("a")])).toEqual(["a"]);
    expect(namedApps([app("a"), app("b")])).toEqual(["a", "b"]);
  });

  test("an account grant adds its account to the authors when it isn't a member", () => {
    expect(authorChoices(["did:a"], { scope: "account", target: "did:b" })).toEqual(["did:a", "did:b"]);
    expect(authorChoices(["did:a"], { scope: "account", target: "did:a" })).toEqual(["did:a"]);
    expect(authorChoices(["did:a"], { scope: "space", target: "s1" })).toEqual(["did:a"]);
  });

  test("converting to a managedspace says the allow list goes too", () => {
    expect(conversionBody({ allowedApps: ["a"] }, "managedspace")).toContain("Its app allow list (1 app) is dropped too");
    expect(conversionBody({ allowedApps: ["a"] }, "memberspace")).not.toContain("allow list");
    expect(conversionBody({ allowedApps: null }, "managedspace")).not.toContain("allow list");
  });
});

describe("reading space contents", () => {
  const MAIN = "0b6c1f0e-0000-4000-8000-000000000000";

  test("records need a grant; a space grant reads them all, until it ends", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    expect(await api.getSpaceAccess(MAIN)).toBeNull();
    const refused = await api.listSpaceRecords(MAIN).catch((cause: unknown) => cause);
    expect(refused).toBeInstanceOf(AdminApiError);
    expect((refused as AdminApiError).code).toBe("SpaceAccessGrantRequired");
    const grant = await api.requestAccess({ scope: "space", target: MAIN, reason: "Report #1", minutes: 15 });
    expect(Date.parse(grant.expiresAt) - Date.parse(grant.createdAt)).toBe(15 * 60_000);
    expect((await api.getSpaceAccess(MAIN))?.id).toBe(grant.id);
    const page = await api.listSpaceRecords(MAIN, { limit: 5 });
    expect(page.records).toHaveLength(5);
    expect(page.cursor).toBeDefined();
    await api.endAccess(grant.id);
    expect(await api.getSpaceAccess(MAIN)).toBeNull();
  });

  test("an account grant covers that account's records in the space, and across spaces", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const { members } = await api.getSpace(MAIN);
    const did = members[1]!.did;
    await api.requestAccess({ scope: "account", target: did, reason: "Report #2", minutes: 60 });
    expect((await api.getSpaceAccess(MAIN))?.target).toBe(did);
    expect(await api.listSpaceRecords(MAIN).catch((cause: AdminApiError) => cause.code)).toBe("SpaceAccessGrantRequired");
    const own = await api.listSpaceRecords(MAIN, { repo: did });
    expect(own.records.length).toBeGreaterThan(0);
    expect(own.records.every((r) => r.did === did)).toBe(true);
    const across = await api.listAccountSpaceRecords(did, { limit: 100 });
    expect(new Set(across.records.map((r) => r.spaceId)).size).toBeGreaterThan(1);
    expect((await api.listAccountSpaces(did)).length).toBeGreaterThan(1);
  });

  test("a retired space converts once; two managing apps need one named", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const before = await api.listRetiredSpaces();
    expect(before.count).toBe(2);
    const racing = before.spaces!.find((s) => s.key === "racing")!;
    expect(await api.convertSpace(racing.id, "managedspace").catch((cause: AdminApiError) => cause.status)).toBe(400);
    expect(await api.convertSpace(racing.id, "managedspace", "did:web:laps.example#space_app")).toEqual({ droppedAllowedApps: null });
    const puzzle = before.spaces!.find((s) => s.key === "puzzle")!;
    expect((await api.convertSpace(puzzle.id, "managedspace")).droppedAllowedApps).toEqual(["https://puzzles.example/client-metadata.json"]);
    expect((await api.listRetiredSpaces()).count).toBe(0);
    expect(await api.convertSpace(puzzle.id, "memberspace").catch((cause: AdminApiError) => cause.status)).toBe(409);
  });

  test("the adapter maps the wire and fetches a blob through the instance", async () => {
    const calls: string[] = [];
    const at = "2026-12-01T00:00:00Z";
    const routes: Record<string, unknown> = {
      "GET /admin/spaces/inspector": { enabled: true, default_grant_minutes: 60, max_grant_minutes: 240 },
      "GET /admin/spaces/s1/access": { grant: { id: "g1", user_id: "u1", user_did: "did:me", scope: "space", target: "s1", reason: "r", created_at: "2026-12-23 10:00:00", expires_at: "2026-12-23T11:00:00Z", revoked_at: null, revoked_by: null } },
      "GET /admin/spaces/s1/records?limit=20&repo=did%3Ab": { records: [{ uri: "at://x/y", did: "did:b", collection: "c", rkey: "k", cid: "cid", indexed_at: "2026-12-23T10:00:00Z", record: { a: 1 } }], cursor: "20" },
      "GET /admin/spaces/retired-policies": {
        count: 1,
        spaces: [{ id: "s2", uri: "at://x/s2", spaceType: "t", skey: "k", creatorDid: "did:c", readPolicy: { $type: "com.atproto.simplespace.defs#managingAppPolicy", managingApp: "did:web:a#x" }, writePolicy: { $type: "com.atproto.simplespace.defs#memberListPolicy" }, appAccess: { $type: "com.atproto.simplespace.defs#allowList", allowed: ["c1"] } }],
      },
      "GET /admin/spaces": {
        spaces: [{ id: "s1", uri: "at://x/s1", did: "did:s", authority_did: "did:au", type: "t", skey: "k", display_name: null, description: null, creator_did: "did:c", read_policy: { $type: "com.atproto.simplespace.defs#publicPolicy" }, write_policy: { $type: "com.atproto.simplespace.defs#memberListPolicy" }, app_access: { $type: "com.atproto.simplespace.defs#open" }, created_at: at, updated_at: at }],
      },
    };
    const send = async ({ method, path, query, json }: AdminRequest) => {
      const url = query && query.toString() ? `${path}?${query}` : path;
      calls.push(`${method} ${url}${json ? ` ${JSON.stringify(json)}` : ""}`);
      if (path === "/admin/spaces/s1/blob") return new Response(new Blob(["png"], { type: "image/png" }), { status: 200, headers: { "content-type": "image/png" } });
      if (method === "POST") return new Response(JSON.stringify({ droppedAllowedApps: ["c1"] }), { status: 200 });
      const body = routes[`${method} ${url}`] ?? routes[`${method} ${path}`];
      return body ? new Response(JSON.stringify(body), { status: 200 }) : new Response(JSON.stringify({ error: "SpaceAccessGrantRequired", message: "Request access" }), { status: 403 });
    };
    const api = createHappyViewAdapter({ send });
    expect(await api.getInspector()).toEqual({ enabled: true, defaultMinutes: 60, maxMinutes: 240 });
    expect(await api.getSpaceAccess("s1")).toEqual({ id: "g1", userDid: "did:me", scope: "space", target: "s1", reason: "r", createdAt: "2026-12-23T10:00:00Z", expiresAt: "2026-12-23T11:00:00Z" });
    expect(await api.listSpaceRecords("s1", { repo: "did:b" })).toEqual({ records: [{ uri: "at://x/y", did: "did:b", collection: "c", rkey: "k", cid: "cid", indexedAt: "2026-12-23T10:00:00Z", value: { a: 1 } }], cursor: "20" });
    expect((await api.listRetiredSpaces()).spaces).toEqual([{ id: "s2", uri: "at://x/s2", type: "t", key: "k", creatorDid: "did:c", readPolicy: { kind: "app", app: "did:web:a#x" }, writePolicy: { kind: "members" }, allowedApps: ["c1"] }]);
    const [space] = (await api.listSpaces()).spaces;
    expect(space).toMatchObject({ did: "did:s", authorityDid: "did:au", readPolicy: { kind: "public" }, writePolicy: { kind: "members" }, appAccess: { kind: "open" } });
    expect(await api.convertSpace("s2", "managedspace", "did:web:a#x")).toEqual({ droppedAllowedApps: ["c1"] });
    expect(calls).toContain('POST /admin/spaces/s2/convert {"to":"managedspace","managingApp":"did:web:a#x"}');
    await api.requestAccess({ scope: "account", target: "did:b", reason: "why", minutes: 30 });
    expect(calls).toContain('POST /admin/spaces/access-grants {"scope":"account","target":"did:b","reason":"why","duration_minutes":30}');
    const blob = await api.spaceBlob("s1", "bafy");
    expect(blob.type).toBe("image/png");
    expect(calls).toContain("GET /admin/spaces/s1/blob?cid=bafy");
    expect(await api.listAccountSpaceRecords("did:b").catch((cause: AdminApiError) => cause.code)).toBe("SpaceAccessGrantRequired");
  });
});

describe("a space's page with the inspector off", () => {
  test("is told apart from a refusal of this viewer", () => {
    expect(inspectorClosed(new AdminApiError("forbidden", "Space inspector is disabled on this instance", { status: 403, code: "SpaceInspectorDisabled" }))).toBe(true);
    expect(inspectorClosed(new AdminApiError("forbidden", "Missing permission", { status: 403 }))).toBe(false);
    expect(inspectorClosed(new Error("Space inspector is disabled on this instance"))).toBe(false);
  });
});

describe("a space's blobs", () => {
  test("only raster images preview, whatever the case or parameters", () => {
    expect(previewType("image/png")).toBe("image/png");
    expect(previewType("IMAGE/JPEG; charset=binary")).toBe("image/jpeg");
    for (const type of ["image/gif", "image/webp", "image/avif"]) expect(previewType(type)).toBe(type);
    for (const type of ["image/svg+xml", "text/html", "application/xhtml+xml", "application/pdf", ""]) expect(previewType(type)).toBeNull();
  });

  test("a saved blob keeps its bytes and is typed as a download", async () => {
    const saved = asDownload(new Blob(["<svg/>"], { type: "image/svg+xml" }));
    expect(saved.type).toBe("application/octet-stream");
    expect(await saved.text()).toBe("<svg/>");
  });
});
