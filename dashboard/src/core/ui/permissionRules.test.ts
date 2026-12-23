import { describe, expect, test } from "bun:test";
import type { Permission } from "../data/types";
import { groupState, parentOf, permissionTree, setAll } from "./permissionRules";

const catalog: Permission[] = [
  ["lexicons:create", "Create lexicons", "lexicons"],
  ["lexicons:read", "Read lexicons", "lexicons"],
  ["lexicons:delete", "Delete lexicons", "lexicons"],
  ["records:read", "Read records", "records"],
  ["records:delete", "Delete records", "records"],
  ["records:delete-collection", "Delete collections", "records"],
  ["stats:read", "Read stats", "stats"],
].map(([key, name, category]) => ({ key: key!, name: name!, description: "", category: category! }));

const keysOf = (category: string) => catalog.filter((p) => p.category === category).map((p) => p.key);

describe("permission hierarchy (tierney, Dec 16)", () => {
  test("each permission sits under the one it needs", () => {
    expect(parentOf("lexicons:create", catalog)).toBe("lexicons:read");
    expect(parentOf("lexicons:read", catalog)).toBeUndefined();
    expect(parentOf("records:delete-collection", catalog)).toBe("records:delete");
    expect(parentOf("stats:read", catalog)).toBeUndefined();
  });

  test("the read key leads its category, even when the instance lists it second", () => {
    const tree = permissionTree(catalog.filter((p) => p.category === "lexicons"), catalog);
    expect(tree.map((n) => n.permission.key)).toEqual(["lexicons:read"]);
    expect(tree[0]!.children.map((n) => n.permission.key)).toEqual(["lexicons:create", "lexicons:delete"]);
  });

  test("a permission whose parent a search hides stands on its own", () => {
    const tree = permissionTree(catalog.filter((p) => p.key === "records:delete-collection"), catalog);
    expect(tree.map((n) => n.permission.key)).toEqual(["records:delete-collection"]);
  });

  test("records nest two deep", () => {
    const [read] = permissionTree(catalog.filter((p) => p.category === "records"), catalog);
    expect(read!.children[0]!.permission.key).toBe("records:delete");
    expect(read!.children[0]!.children.map((n) => n.permission.key)).toEqual(["records:delete-collection"]);
  });
});

describe("toggle all (tierney, Dec 16)", () => {
  const lexicons = keysOf("lexicons");

  test("a group is on, off or mixed", () => {
    expect(groupState(lexicons, new Set())).toBe("off");
    expect(groupState(lexicons, new Set(["lexicons:read"]))).toBe("mixed");
    expect(groupState(lexicons, new Set(lexicons))).toBe("on");
  });

  test("only what the viewer can change counts", () => {
    const holds = (k: string) => k !== "lexicons:delete";
    expect(groupState(lexicons, new Set(["lexicons:read", "lexicons:create"]), holds)).toBe("on");
    expect(groupState(lexicons, new Set(["lexicons:delete"]), () => false)).toBe("mixed");
  });

  test("turns a whole category on and off, links included", () => {
    const on = setAll(new Set(), lexicons, true, catalog);
    expect([...on].sort()).toEqual([...lexicons].sort());
    expect([...setAll(new Set([...on, "stats:read"]), lexicons, false, catalog)]).toEqual(["stats:read"]);
  });

  test("never moves a permission the viewer doesn't hold", () => {
    const holds = (k: string) => k !== "lexicons:delete";
    expect([...setAll(new Set(), lexicons, true, catalog, holds)].sort()).toEqual(["lexicons:create", "lexicons:read"]);
    expect([...setAll(new Set(["lexicons:delete", "lexicons:create"]), ["lexicons:create"], false, catalog, holds)]).toEqual(["lexicons:delete"]);
  });
});
