import { describe, expect, test } from "bun:test";
import { teamActions } from "./viewer";

const holding = (...keys: string[]) => ({ ready: true, holds: (key: string) => keys.includes(key) });

/** qa-member's 11 permissions: none of them users:*. */
const MEMBER = [
  "lexicons:read",
  "lexicons:create",
  "records:read",
  "scripts:read",
  "scripts:manage",
  "backfill:create",
  "metrics:read",
  "stats:read",
  "events:read",
  "labelers:read",
  "plugins:read",
];

describe("the Team actions a viewer gets", () => {
  test("the owner gets every one", () => {
    expect(teamActions({ ready: true, holds: () => true })).toEqual({ canAdd: true, canChange: true, canRemove: true });
  });

  test("a member without users:* permissions gets none", () => {
    expect(teamActions(holding(...MEMBER))).toEqual({ canAdd: false, canChange: false, canRemove: false });
  });

  test("each follows its own permission", () => {
    expect(teamActions(holding("users:create"))).toEqual({ canAdd: true, canChange: false, canRemove: false });
    expect(teamActions(holding("users:update"))).toEqual({ canAdd: false, canChange: true, canRemove: false });
    expect(teamActions(holding("users:delete"))).toEqual({ canAdd: false, canChange: false, canRemove: true });
  });

  test("none until the viewer is known", () => {
    expect(teamActions({ ready: false, holds: () => true })).toEqual({ canAdd: false, canChange: false, canRemove: false });
  });
});
