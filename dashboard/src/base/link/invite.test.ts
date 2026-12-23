import { describe, expect, test } from "bun:test";
import { linkResult, permissions, startUrl, toInviteInfo } from "./invite";
import { describeScope, groupScopes } from "./scopes";

describe("describeScope", () => {
  test("names what a repo scope lets the app do, and what it can't", () => {
    expect(describeScope("repo:app.bsky.feed.post?action=create")).toMatchObject({ heading: "Create only", target: "app.bsky.feed.post", quiet: false });
    expect(describeScope("repo:*")).toMatchObject({ heading: "Create, update, and delete", target: "every collection" });
    expect(describeScope("repo:x.y.z?action=create&action=delete")).toMatchObject({ heading: "Create and delete" });
    expect(describeScope("repo:x.y.z?action=")).toMatchObject({ heading: "repo:x.y.z?action=", target: null });
  });

  test("blobs, spaces, and the rest", () => {
    expect(describeScope("blob:*/*")).toMatchObject({ heading: "Upload files", target: null });
    expect(describeScope("blob:image/*")).toMatchObject({ heading: "Upload files of type", target: "image/*" });
    expect(describeScope("space:com.example.chat")).toMatchObject({ heading: "Use spaces", target: "com.example.chat" });
    expect(describeScope("space:*")).toMatchObject({ target: "every space type" });
    expect(describeScope("rpc:app.bsky.actor.getProfile?aud=*")).toMatchObject({ heading: "Call API methods" });
    expect(describeScope("weird")).toMatchObject({ heading: "weird", target: null, quiet: false });
  });

  test("the plumbing every grant carries is quiet", () => {
    for (const scope of ["atproto", "identity:*", "rpc:*"]) expect(describeScope(scope).quiet).toBe(true);
  });

  test("one heading per permission, keeping first-seen order", () => {
    const groups = groupScopes(["repo:a.b.c?action=create", "blob:*/*", "repo:d.e.f?action=create", "repo:a.b.c?action=create"].map(describeScope));
    expect(groups).toEqual([
      { heading: "Create only", targets: ["a.b.c", "d.e.f"] },
      { heading: "Upload files", targets: [] },
    ]);
  });
});

describe("invites", () => {
  test("reads the wire, and leaves the quiet scopes out of the permissions", () => {
    const info = toInviteInfo({ valid: true, app_name: "Chat", logo_url: "", scopes: ["atproto", "repo:a.b.c", 3], reason: null, pinned_identifier: "alice.test", expires_at: null });
    expect(info).toEqual({ valid: true, appName: "Chat", logoUrl: null, scopes: ["atproto", "repo:a.b.c"], reason: null, pinnedIdentifier: "alice.test", expiresAt: null });
    const { groups, capabilities, basic } = permissions(info.scopes);
    expect(basic).toBe(true);
    expect(capabilities.map((c) => c.raw)).toEqual(["repo:a.b.c"]);
    expect(groups).toHaveLength(1);
    expect(toInviteInfo(null).valid).toBe(false);
  });

  test("Continue goes to the instance's own start route", () => {
    expect(startUrl("https://hv.example", "t 1", "alice.test")).toBe("https://hv.example/auth/linked-repo/start?token=t+1&handle=alice.test");
    expect(startUrl("https://hv.example/", "t", "")).toBe("https://hv.example/auth/linked-repo/start?token=t");
  });

  test("an unknown result is a failure", () => {
    expect(linkResult("?status=success&handle=alice.test")).toEqual({ status: "success", handle: "alice.test" });
    expect(linkResult("?status=toString")).toEqual({ status: "failed", handle: null });
    expect(linkResult("")).toEqual({ status: "failed", handle: null });
  });
});
