import { describe, expect, test } from "bun:test";
import type { Permission } from "../data/types";
import { h } from "../dom/h";
import { withDom } from "../testing/dom";
import { accountChecker } from "./accountCheck";
import { permissionPicker } from "./picker";

withDom();

const catalog: Permission[] = [
  ["lexicons:create", "Create lexicons", "lexicons"],
  ["lexicons:read", "Read lexicons", "lexicons"],
  ["records:read", "Read records", "records"],
  ["records:delete", "Delete records", "records"],
].map(([key, name, category]) => ({ key: key!, name: name!, description: "", category: category! }));

function mount() {
  const root = h(
    "div",
    { "data-permission-picker": true },
    h("div", { "data-hv-search": true }, h("input", { type: "search" })),
    h("div", { "data-slot": "tally" }),
    h("label", { "data-slot": "all", hidden: true }, h("input", { type: "checkbox" })),
    h("div", { "data-slot": "groups" }),
  );
  document.body.replaceChildren(root);
  return root;
}

const switchFor = (root: HTMLElement, name: string) => [...root.querySelectorAll<HTMLButtonElement>("[role=switch]")].find((s) => s.closest(".hv-setting")!.textContent!.startsWith(name))!;

describe("permissionPicker", () => {
  test("opened again on the same dialog, it says All permissions once", () => {
    const root = mount();
    for (let i = 0; i < 3; i++) permissionPicker(root, { catalog }, new AbortController().signal).set(new Set(), []);
    expect(root.querySelector("[data-slot=all]")!.textContent).toBe("All permissions");
  });

  test("switches keep linked keys, and the tally counts what changed", () => {
    const root = mount();
    const seen: string[][] = [];
    const picker = permissionPicker(root, { catalog, onChange: (v) => seen.push([...v].sort()) }, new AbortController().signal);
    picker.set(new Set(["records:read"]), ["records:read"]);
    expect(root.querySelector("[data-slot=tally]")!.textContent).toBe("1 of 4");
    switchFor(root, "Create lexicons").click();
    expect(seen.at(-1)).toEqual(["lexicons:create", "lexicons:read", "records:read"]);
    expect(root.querySelector("[data-slot=tally]")!.textContent).toBe("3 of 4+2 added");
    expect(switchFor(root, "Create lexicons").closest(".hv-setting")!.textContent).toContain("(added)");
  });

  test("a category's check turns it all on; the head's check covers what a search shows", () => {
    const root = mount();
    const picker = permissionPicker(root, { catalog }, new AbortController().signal);
    picker.set(new Set());
    root.querySelector<HTMLInputElement>("input[aria-label='All records']")!.click();
    expect([...picker.get()].sort()).toEqual(["records:delete", "records:read"]);
    const search = root.querySelector<HTMLInputElement>("[data-hv-search] input")!;
    search.value = "lexicons";
    search.dispatchEvent(new Event("input"));
    const all = root.querySelector<HTMLLabelElement>("[data-slot=all]")!;
    expect(all.hidden).toBe(false);
    expect(all.textContent).toBe("All matches");
    all.querySelector("input")!.click();
    expect(picker.get().size).toBe(4);
    search.value = "nothing";
    search.dispatchEvent(new Event("input"));
    expect(root.textContent).toContain('No permission matches "nothing".');
    expect(all.hidden).toBe(true);
  });

  test("a permission the viewer can't grant can't be switched", () => {
    const root = mount();
    permissionPicker(root, { catalog, grantable: (key) => key.startsWith("records") }, new AbortController().signal).set(new Set());
    expect(switchFor(root, "Read lexicons").disabled).toBe(true);
    expect(switchFor(root, "Read records").disabled).toBe(false);
  });
});

describe("accountChecker", () => {
  const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

  test("says nothing while typing, checks a handle, and confirms only one that names its DID back", async () => {
    const line = h("p");
    const api = { resolveIdentity: async (value: string) => ({ did: "did:plc:alice", handle: value === "alice.test" ? "alice.test" : "someone.else" }) };
    const check = accountChecker(api, line, () => {}, new AbortController().signal);
    check.check("ali");
    expect(check.state().state).toBe("typing");
    expect(line.className).toBe("hv-visually-hidden");
    check.check("alice.test");
    expect(line.textContent).toBe("Checking…");
    await wait(450);
    expect(check.state()).toEqual({ state: "confirmed", did: "did:plc:alice" });
    expect(line.textContent).toBe("Confirmed: did:plc:alice.");
    check.check("bob.test");
    await wait(450);
    expect(check.state().state).toBe("failed");
    expect(line.textContent).toContain("Check again");
  });
});
