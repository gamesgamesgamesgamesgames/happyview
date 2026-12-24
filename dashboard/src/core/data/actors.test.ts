import { describe, expect, test } from "bun:test";
import type { AdminApi } from "./api";
import { actorFor, confirmAccount, profileFor } from "./actors";
import { createHappyViewAdapter, type AdminRequest } from "./happyview";

const instance = (answers: Record<string, { did: string; handle: string | null } | Error>) => {
  const asked: string[] = [];
  const api = {
    resolveIdentity: async (identifier: string) => {
      asked.push(identifier);
      const answer = answers[identifier];
      if (!answer || answer instanceof Error) throw answer ?? new Error("unknown");
      return answer;
    },
  } as unknown as AdminApi;
  return { api, asked };
};

describe("identity through the instance (review, Dec 2)", () => {
  test("a handle counts only when its DID names it back", async () => {
    const { api } = instance({
      "alice.test": { did: "did:plc:alice", handle: "alice.test" },
      "liar.test": { did: "did:plc:alice", handle: null },
    });
    expect(await confirmAccount(api, " @alice.test ")).toBe("did:plc:alice");
    await expect(confirmAccount(api, "liar.test")).rejects.toThrow("doesn't match its DID's handle");
  });

  test("a DID goes through only when it resolves to itself", async () => {
    const { api } = instance({ "did:plc:bob": { did: "did:plc:bob", handle: null }, "did:plc:odd": { did: "did:plc:other", handle: null } });
    expect(await confirmAccount(api, "did:plc:bob")).toBe("did:plc:bob");
    await expect(confirmAccount(api, "did:plc:odd")).rejects.toThrow("didn't resolve to itself");
  });

  test("an actor's handle is asked of the instance once, and a failure reads as none", async () => {
    const { api, asked } = instance({ "did:plc:carol": { did: "did:plc:carol", handle: "carol.test" } });
    expect(await actorFor(api, "did:plc:carol")).toEqual({ handle: "carol.test" });
    expect(await actorFor(api, "did:plc:carol")).toEqual({ handle: "carol.test" });
    expect(asked).toEqual(["did:plc:carol"]);
    expect(await actorFor(api, "did:plc:dave")).toEqual({});
  });

  test("an answer for another DID shows no handle", async () => {
    const { api } = instance({ "did:plc:erin": { did: "did:plc:other", handle: "other.test" } });
    expect(await actorFor(api, "did:plc:erin")).toEqual({});
  });
});

describe("display names through the instance", () => {
  test("the profile is asked for once, with profile=true, and never from the browser", async () => {
    const calls: string[] = [];
    const api = createHappyViewAdapter({
      send: async ({ path, query }: AdminRequest) => {
        calls.push(`${path}?${query}`);
        return new Response(JSON.stringify({ did: "did:plc:dana", handle: "dana.test", display_name: " Dana ", avatar: "https://pds.example.com/blob" }), { status: 200 });
      },
    });
    expect(await profileFor(api, "did:plc:dana")).toEqual({ handle: "dana.test", displayName: "Dana" });
    expect(await profileFor(api, "did:plc:dana")).toEqual({ handle: "dana.test", displayName: "Dana" });
    expect(calls).toEqual(["/admin/identity/resolve?identifier=did%3Aplc%3Adana&profile=true"]);
    expect(await api.resolveIdentity("did:plc:dana")).toEqual({ did: "did:plc:dana", handle: "dana.test", displayName: "Dana" });
    expect(calls[1]).toBe("/admin/identity/resolve?identifier=did%3Aplc%3Adana");
  });
});
