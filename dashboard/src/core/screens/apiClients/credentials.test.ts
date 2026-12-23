import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { orphanNote, rotationNote } from "../identity/signingKeys";
import { editsOrigins, formFrom } from "./clientRules";
import { clientViews, liveKeys, publishFields, secretsLeftNote } from "./clientRules";

function recorder(answer: Record<string, unknown> = {}) {
  const calls: { method: string; path: string; json?: unknown }[] = [];
  const api = createHappyViewAdapter({
    send: async ({ method, path, json }: AdminRequest) => {
      calls.push({ method, path, json });
      const body = answer[`${method} ${path}`];
      return new Response(body === undefined ? null : JSON.stringify(body), { status: body === undefined ? 204 : 200 });
    },
    extrasTimeoutMs: 50,
  });
  return { api, calls };
}

const fixtures = () => createFixtureAdapter({ latencyMs: 0 });
const WEB = "01JB8W7Q5Z";
const at = "2026-12-01T10:00:00Z";

describe("client secrets on the wire", () => {
  test("lists, adds and revokes through /secrets", async () => {
    const { api, calls } = recorder({
      "GET /admin/api-clients/c%201/secrets": { secrets: [{ id: "s1", label: "prod", created_at: "2026-12-01 10:00:00", last_used_at: null, revoked_at: null }] },
      "POST /admin/api-clients/c%201/secrets": { id: "s2", label: "staging", created_at: at, last_used_at: null, revoked_at: null, client_secret: "hvs_plain" },
      "DELETE /admin/api-clients/c%201/secrets/s1": { revoked: true, active_secrets: 1 },
    });
    expect(await api.listClientSecrets("c 1")).toEqual([{ id: "s1", label: "prod", createdAt: "2026-12-01T10:00:00Z", lastUsedAt: null, revokedAt: null }]);
    const added = await api.addClientSecret("c 1", "staging");
    expect(added).toEqual({ secret: { id: "s2", label: "staging", createdAt: at, lastUsedAt: null, revokedAt: null }, value: "hvs_plain" });
    expect(await api.revokeClientSecret("c 1", "s1")).toEqual({ alreadyRevoked: false, activeSecrets: 1 });
    expect(calls.map((c) => [c.method, c.path, c.json])).toEqual([
      ["GET", "/admin/api-clients/c%201/secrets", undefined],
      ["POST", "/admin/api-clients/c%201/secrets", { label: "staging" }],
      ["DELETE", "/admin/api-clients/c%201/secrets/s1", undefined],
    ]);
  });

  test("a secret revoked twice says so", async () => {
    const { api } = recorder({ "DELETE /admin/api-clients/c/secrets/s": { revoked: false, active_secrets: 0 } });
    expect(await api.revokeClientSecret("c", "s")).toEqual({ alreadyRevoked: true, activeSecrets: 0 });
  });
});

describe("client signing keys on the wire", () => {
  test("every auth-key route, with its body and answer", async () => {
    const jwks = "https://i.example/oauth/clients/c/jwks.json";
    const { api, calls } = recorder({
      "GET /admin/api-clients/c/auth-keys": {
        keys: [{ kid: "k1", status: "current", created_at: at, activates_at: null, session_count: 4 }],
        jwks_uri: jwks,
      },
      "POST /admin/api-clients/c/auth-key": { kid: "k1", jwks_uri: jwks },
      "POST /admin/api-clients/c/auth-key/rotate": { kid: "k2", status: "pending", activates_at: "2026-12-01 11:15:00", orphaned_sessions: 2 },
      "DELETE /admin/api-clients/c/auth-key/k0": { kid: "k0", sessions_destroyed: 5 },
      "DELETE /admin/api-clients/c/auth-keys": { revoked: 2, sessions_destroyed: 7 },
      "POST /admin/api-clients/c/auth-key/recheck": { confidential: false, reason: "jwks_uri doesn't match.", checked_at: at },
    });
    expect(await api.listClientSigningKeys("c")).toEqual({ keys: [{ kid: "k1", status: "current", createdAt: at, activatesAt: null, sessionCount: 4 }], jwksUri: jwks });
    expect(await api.generateClientSigningKey("c")).toEqual({ kid: "k1", jwksUri: jwks });
    expect(await api.rotateClientSigningKey("c", "staged")).toEqual({ kid: "k2", status: "pending", activatesAt: "2026-12-01T11:15:00Z", orphanedSessions: 2 });
    await api.rotateClientSigningKey("c", "immediate");
    expect(await api.revokeClientSigningKey("c", "k0")).toEqual({ sessionsDestroyed: 5 });
    expect(await api.removeClientSigningKeys("c")).toEqual({ removed: 2, sessionsDestroyed: 7 });
    expect(await api.checkClientConfidentiality("c")).toEqual({ confidential: false, reason: "jwks_uri doesn't match.", checkedAt: at });
    expect(calls.map((c) => [c.method, c.path, c.json])).toEqual([
      ["GET", "/admin/api-clients/c/auth-keys", undefined],
      ["POST", "/admin/api-clients/c/auth-key", undefined],
      ["POST", "/admin/api-clients/c/auth-key/rotate", { immediate: false }],
      ["POST", "/admin/api-clients/c/auth-key/rotate", { immediate: true }],
      ["DELETE", "/admin/api-clients/c/auth-key/k0", undefined],
      ["DELETE", "/admin/api-clients/c/auth-keys", undefined],
      ["POST", "/admin/api-clients/c/auth-key/recheck", undefined],
    ]);
  });
});

describe("allowed origins, owner and parent", () => {
  const wire = {
    id: "c",
    client_key: "hvc_c",
    name: "App",
    client_id_url: "https://a.example/meta.json",
    client_uri: "https://a.example",
    scopes: "atproto",
    client_type: "public",
    is_active: true,
    created_at: at,
  };

  test("are read from the listing, and null origins mean any", async () => {
    const { api } = recorder({
      "GET /admin/api-clients": [
        { ...wire, allowed_origins: ["https://a.example"], owner_did: "did:plc:owner", parent_client_id: "p" },
        { ...wire, id: "d", allowed_origins: null, owner_did: null, parent_client_id: null },
        { ...wire, id: "e" },
      ],
    });
    const [a, d, e] = await api.listApiClients();
    expect(a).toMatchObject({ allowedOrigins: ["https://a.example"], ownerDid: "did:plc:owner", parentClientId: "p" });
    expect(d).toMatchObject({ allowedOrigins: [], ownerDid: null, parentClientId: null });
    expect(e!.allowedOrigins).toBeUndefined();
  });

  test("are sent on create for a public client only, and an empty edit clears them", async () => {
    const { api, calls } = recorder({ "POST /admin/api-clients": { id: "n", client_key: "k", client_secret: null, name: "N", client_id_url: "https://n/m.json" } });
    const base = { name: "N", clientIdUrl: "https://n/m.json", clientUri: "https://n", redirectUris: ["https://n/cb"] };
    await api.createApiClient({ ...base, type: "public", allowedOrigins: ["https://n"] });
    await api.createApiClient({ ...base, type: "public", allowedOrigins: [] });
    await api.createApiClient({ ...base, type: "confidential", allowedOrigins: ["https://n"] });
    await api.updateApiClient("n", { allowedOrigins: ["https://n", "https://m"] });
    await api.updateApiClient("n", { allowedOrigins: [] });
    await api.updateApiClient("n", { name: "M" });
    const sent = calls.map((c) => (c.json as Record<string, unknown>).allowed_origins);
    expect(sent).toEqual([["https://n"], undefined, undefined, ["https://n", "https://m"], null, undefined]);
  });

  test("the form edits a public client's origins, and a copy keeps them", () => {
    const client = { id: "c", key: "k", name: "App", clientUri: "https://a", clientIdUrl: "https://a/m.json", scopes: "atproto", rateLimitCapacity: null, rateLimitRefill: null, type: "public" as const, active: true, createdAt: at, builtin: false, allowedOrigins: ["https://a", "https://b"] };
    expect(formFrom(client, "duplicate").origins).toBe("https://a\nhttps://b");
    expect(editsOrigins(client)).toBe(true);
    expect(editsOrigins({ ...client, allowedOrigins: undefined })).toBe(false);
    expect(editsOrigins({ ...client, type: "confidential" })).toBe(false);
  });
});

describe("credential views and wording", () => {
  test("secrets are a confidential client's; the built-in client has only details", () => {
    expect(clientViews({ builtin: false, type: "confidential" })).toEqual(["details", "secrets", "signing"]);
    expect(clientViews({ builtin: false, type: "public" })).toEqual(["details", "signing"]);
    expect(clientViews({ builtin: true, type: "confidential" })).toEqual(["details"]);
  });

  test("the fields to publish are exactly HappyView's three, with the jwks_uri untouched", () => {
    const uri = "https://i.example/oauth/clients/c/jwks.json";
    expect(JSON.parse(publishFields(uri))).toEqual({ token_endpoint_auth_method: "private_key_jwt", token_endpoint_auth_signing_alg: "ES256", jwks_uri: uri });
  });

  test("a revoke says how many secrets still work", () => {
    expect(secretsLeftNote("App", 0)).toContain("App has no working secret left");
    expect(secretsLeftNote("App", 1)).toBe("1 secret still works.");
    expect(secretsLeftNote("App", 3)).toBe("3 secrets still work.");
  });

  test("a rotation names the new key and the sessions no rotation can end", () => {
    expect(orphanNote(0)).toBe("");
    expect(rotationNote({ kid: "abcdef0123", status: "current", activatesAt: null, orphanedSessions: 0 }, "99887766aa")).toBe(
      "Key abcdef01 is signing now. Key 99887766 is still published and keeps its sessions: revoke it to end them.",
    );
    expect(rotationNote({ kid: "abcdef0123", status: "current", activatesAt: null, orphanedSessions: 1 })).toBe(
      "Key abcdef01 is signing now. 1 session from before key pinning can't be ended by this or any rotation.",
    );
    expect(rotationNote({ kid: "abcdef0123", status: "pending", activatesAt: null, orphanedSessions: 0 })).toBe("Key abcdef01 takes over shortly.");
  });

  test("live keys leave the revoked out", () => {
    const key = { createdAt: at, activatesAt: null, sessionCount: 0 };
    expect(liveKeys([{ ...key, kid: "a", status: "current" }, { ...key, kid: "b", status: "revoked" }, { ...key, kid: "c", status: "retiring" }]).map((k) => k.kid)).toEqual(["a", "c"]);
  });
});

describe("credentials on fixtures", () => {
  test("a secret is added beside the others, shown once, and revoked", async () => {
    const api = fixtures();
    const before = await api.listClientSecrets(WEB);
    const { secret, value } = await api.addClientSecret(WEB, " ci ");
    expect(secret.label).toBe("ci");
    expect(value).toMatch(/^hvs_/);
    const after = await api.listClientSecrets(WEB);
    expect(after).toHaveLength(before.length + 1);
    expect(JSON.stringify(after)).not.toContain(value);
    const active = after.filter((s) => s.revokedAt === null).length;
    expect(await api.revokeClientSecret(WEB, secret.id)).toEqual({ alreadyRevoked: false, activeSecrets: active - 1 });
    expect(await api.revokeClientSecret(WEB, secret.id)).toEqual({ alreadyRevoked: true, activeSecrets: active - 1 });
    await expect(api.addClientSecret(WEB, "x".repeat(101))).rejects.toMatchObject({ kind: "invalid" });
  });

  test("the built-in client's credentials can't be touched", async () => {
    await expect(fixtures().addClientSecret("builtin-hpy", "x")).rejects.toMatchObject({ kind: "forbidden" });
  });

  test("a key is generated, staged, switched, revoked and removed", async () => {
    const api = fixtures();
    const client = "01JB8W9A2K";
    expect((await api.listClientSigningKeys(client)).keys).toEqual([]);
    const { kid } = await api.generateClientSigningKey(client);
    expect((await api.generateClientSigningKey(client)).kid).toBe(kid);
    const staged = await api.rotateClientSigningKey(client, "staged");
    expect(staged.status).toBe("pending");
    const switched = await api.rotateClientSigningKey(client, "immediate");
    expect(switched.kid).toBe(staged.kid);
    const { keys } = await api.listClientSigningKeys(client);
    expect(keys.find((k) => k.kid === kid)!.status).toBe("retiring");
    await expect(api.revokeClientSigningKey(client, switched.kid)).rejects.toMatchObject({ kind: "invalid" });
    await api.revokeClientSigningKey(client, kid);
    expect((await api.checkClientConfidentiality(client)).confidential).toBe(true);
    expect(await api.removeClientSigningKeys(client)).toEqual({ removed: 1, sessionsDestroyed: 0 });
    expect((await api.checkClientConfidentiality(client)).confidential).toBe(false);
    expect(liveKeys((await api.listClientSigningKeys(client)).keys)).toEqual([]);
  });
});
