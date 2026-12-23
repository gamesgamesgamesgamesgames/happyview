import { describe, expect, test } from "bun:test";
import type { Loaded } from "../../dom/resource";
import type { TeamMember } from "../../data/types";
import { resolveViewer } from "./viewer";

const OWNER = "did:plc:owner";
const MEMBER = "did:plc:member";
const at = "2026-12-01T00:00:00.000Z";
const team: TeamMember[] = [
  { id: "u1", did: OWNER, isSuper: true, permissions: ["*"], createdAt: at, lastUsedAt: null },
  { id: "u2", did: MEMBER, isSuper: false, permissions: ["api-clients:edit", "lexicons:read"], createdAt: at, lastUsedAt: null },
];
const ready: Loaded<TeamMember[]> = { status: "ready", data: team, failures: 0 };
const refused: Loaded<TeamMember[]> = { status: "error", kind: "forbidden", message: "Missing permission: users:read", failures: 1 };
const loading: Loaded<TeamMember[]> = { status: "loading" };

describe("the viewer", () => {
  test("a named member found in the team holds what they were granted", () => {
    const viewer = resolveViewer(ready, MEMBER);
    expect(viewer).toMatchObject({ ready: true, all: false, did: MEMBER });
    expect(viewer.holds("api-clients:edit")).toBe(true);
    expect(viewer.holds("settings:manage")).toBe(false);
  });

  test("a named viewer missing from the team holds nothing", () => {
    const viewer = resolveViewer(ready, "did:plc:stranger");
    expect(viewer.ready).toBe(true);
    expect(viewer.holds("api-clients:edit")).toBe(false);
  });

  test("a named viewer who can't read the team holds nothing", () => {
    const viewer = resolveViewer(refused, MEMBER);
    expect(viewer).toMatchObject({ ready: true, all: false, did: MEMBER });
    expect(viewer.unknown).toBeUndefined();
    expect(viewer.holds("api-clients:edit")).toBe(false);
    expect(viewer.holds("settings:manage")).toBe(false);
  });

  test("unnamed, it's the owner: everything, and the instance decides when the team can't be read", () => {
    const owner = resolveViewer(ready);
    expect(owner).toMatchObject({ ready: true, all: true, did: OWNER });
    expect(owner.holds("settings:manage")).toBe(true);
    const failed = resolveViewer(refused);
    expect(failed).toMatchObject({ ready: true, unknown: true });
    expect(failed.holds("settings:manage")).toBe(true);
  });

  test("nothing while the team loads", () => {
    expect(resolveViewer(loading, MEMBER)).toMatchObject({ ready: false });
    expect(resolveViewer(loading).holds("settings:manage")).toBe(false);
  });
});
