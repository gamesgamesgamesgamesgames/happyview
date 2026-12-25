import { describe, expect, test } from "bun:test";
import { withDom } from "../../testing/dom";
import { BLANK_ROW, builtScopes, grantProblem, presetApplied, PUBLISHING_PRESET, rowProblem, scopeProblem, scopeRows, withPreset } from "./scopes";

withDom();

describe("linked repo scopes", () => {
  test("each scope follows the instance's grammar", () => {
    expect(scopeProblem("atproto")).toBeNull();
    expect(scopeProblem("repo:com.example.note?action=create&action=update")).toBeNull();
    expect(scopeProblem("repo:*")).toBeNull();
    expect(scopeProblem("repo:com.example.note?action=create,update")).toBe("Repeat action instead of listing with commas: action=create&action=update.");
    expect(scopeProblem("repo:com.example.note?action=publish")).toContain("publish isn't an action");
    expect(scopeProblem("repo:nope")).toBe("nope isn't an NSID.");
    expect(scopeProblem("blob:image")).toContain("type and subtype");
    expect(scopeProblem("blob:image/*")).toBeNull();
    expect(scopeProblem("space:com.example.forum?authority=*&action=read")).toBeNull();
    expect(scopeProblem("space:com.example.forum?authority=bob")).toContain("isn't an authority");
    expect(scopeProblem("space:?action=read")).toBe("Name a space type, or *.");
    expect(scopeProblem("space:com.example.forum?action=write")).toBe("write isn't an action.");
    expect(scopeProblem("space:com.example.forum?collection=nope")).toBe("nope isn't a collection.");
    expect(scopeProblem("rpc:")).toBe("Give the rpc scope a value.");
    expect(scopeProblem("transition:generic")).toBeNull();
    expect(scopeProblem("chat:bsky")).toBe("chat isn't a scope prefix.");
  });

  test("a repo row must pick its actions, and writes them as repeated parameters", () => {
    expect(rowProblem({ prefix: "repo", rest: "com.example.note", actions: [] })).toBe("Pick at least one action.");
    expect(rowProblem({ ...BLANK_ROW })).toBeNull();
    expect(builtScopes([{ prefix: "repo", rest: "com.example.note", actions: ["update", "create"] }, { prefix: "blob", rest: "image/*", actions: [] }])).toBe(
      "atproto repo:com.example.note?action=create&action=update blob:image/*",
    );
  });

  test("a repo value with its own query is sent as typed, not with the boxes' actions after it", () => {
    const row = { prefix: "repo", rest: "com.example.note?action=frobnicate", actions: ["create" as const, "update" as const] };
    expect(builtScopes([row])).toBe("atproto repo:com.example.note?action=frobnicate");
    expect(rowProblem(row)).toBe("frobnicate isn't an action. Use create, update, or delete.");
  });

  test("a pasted list becomes rows, and atproto isn't one", () => {
    expect(scopeRows("atproto repo:com.example.note?action=delete\nrpc:*")).toEqual([
      { prefix: "repo", rest: "com.example.note", actions: ["delete"] },
      { prefix: "rpc", rest: "*", actions: [] },
    ]);
  });

  test("the publishing preset widens a row that names its collection", () => {
    const rows = withPreset([{ prefix: "repo", rest: "com.atproto.lexicon.schema", actions: ["create"] }, { ...BLANK_ROW }], PUBLISHING_PRESET);
    expect(rows).toEqual([PUBLISHING_PRESET]);
    expect(presetApplied(rows, PUBLISHING_PRESET)).toBe(true);
  });

  test("a grant needs more than atproto", () => {
    expect(grantProblem([{ ...BLANK_ROW }])).toContain("Add a scope");
    expect(grantProblem([PUBLISHING_PRESET])).toBeNull();
  });

  test("the builder: rows, actions, the preset, and per-row problems", async () => {
    const { scopeBuilder } = await import("./scopeBuilder");
    const slot = document.createElement("div");
    document.body.append(slot);
    let changes = 0;
    const built = scopeBuilder(slot, () => changes++);
    expect(built.scopes()).toBe("atproto");
    const value = slot.querySelector<HTMLInputElement>("#scope-0-value")!;
    value.value = "com.example.note";
    value.dispatchEvent(new Event("input", { bubbles: true }));
    expect(built.problem()).toBe("Pick at least one action.");
    expect(slot.querySelector("[data-row-error='0']")!.textContent).toBe("Pick at least one action.");
    const create = slot.querySelector<HTMLInputElement>("[data-keep='scope-0-create']")!;
    create.checked = true;
    create.dispatchEvent(new Event("change", { bubbles: true }));
    expect(built.scopes()).toBe("atproto repo:com.example.note?action=create");
    expect(built.problem()).toBeNull();
    const upsert = slot.querySelector<HTMLElement>("[data-row-upsert='0']")!;
    expect(upsert.hidden).toBe(true);
    const update = slot.querySelector<HTMLInputElement>("[data-keep='scope-0-update']")!;
    update.checked = true;
    update.dispatchEvent(new Event("change", { bubbles: true }));
    create.checked = false;
    create.dispatchEvent(new Event("change", { bubbles: true }));
    expect(upsert.hidden).toBe(false);
    create.checked = true;
    create.dispatchEvent(new Event("change", { bubbles: true }));
    update.checked = false;
    update.dispatchEvent(new Event("change", { bubbles: true }));
    expect(slot.querySelector("#scope-1-value")).not.toBeNull();
    slot.querySelector<HTMLButtonElement>("[data-keep=scope-preset]")!.click();
    expect(built.scopes()).toBe("atproto repo:com.example.note?action=create repo:com.atproto.lexicon.schema?action=create&action=update&action=delete");
    expect(slot.querySelector("[data-keep=scope-preset]")!.getAttribute("aria-pressed")).toBe("true");
    const generic = slot.querySelector<HTMLElement>(".hv-notice--danger")!;
    expect(generic.hidden).toBe(true);
    const last = slot.querySelector<HTMLInputElement>("#scope-2-value")!;
    last.value = "transition:generic";
    last.dispatchEvent(new Event("input", { bubbles: true }));
    expect(generic.hidden).toBe(false);
    expect(built.scopes()).toContain(" transition:generic");
    const next = slot.querySelector<HTMLInputElement>("#scope-3-value")!;
    next.value = "com.example.note?action=create,update";
    next.dispatchEvent(new Event("input", { bubbles: true }));
    expect(built.problem()).toContain("Repeat action");
    expect(slot.querySelector("[data-row-error='3']")!.textContent).toContain("Repeat action");
    built.reset();
    expect(built.scopes()).toBe("atproto");
    expect(changes).toBeGreaterThan(0);
    slot.remove();
  });
});
