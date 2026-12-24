import { describe, expect, test } from "bun:test";
import { confirming } from "./confirm";
import { h } from "./h";
import { withDom } from "../testing/dom";

withDom();

const tick = () => new Promise((done) => setTimeout(done, 0));

function dialog() {
  const input = h("input");
  const confirm = h("button", { "data-confirm": true }, h("span", { class: "hv-button-body" }, "Cancel tenant-5"));
  const error = h("p", { "data-slot": "error", hidden: true });
  const root = h("dialog", null, input, error, confirm) as HTMLDialogElement;
  document.body.append(root);
  root.showModal();
  return { root, input, confirm, error };
}

describe("confirming", () => {
  test("waits until ready, confirms, closes, and focuses what comes after", async () => {
    const { root, input, confirm } = dialog();
    const after = h("h2", { tabindex: "-1" }, "tenant-5");
    document.body.append(after);
    let runs = 0;
    confirming(root, async () => void runs++, { ready: () => input.value === "tenant-5", after: () => after }, new AbortController().signal);
    expect(confirm.getAttribute("aria-disabled")).toBe("true");
    confirm.click();
    await tick();
    expect(runs).toBe(0);
    input.value = "tenant-5";
    root.dispatchEvent(new Event("input"));
    expect(confirm.hasAttribute("aria-disabled")).toBe(false);
    confirm.click();
    expect(root.getAttribute("aria-busy")).toBe("true");
    expect(confirm.querySelector(".hv-spinner")).not.toBeNull();
    await tick();
    expect(runs).toBe(1);
    expect(root.open).toBe(false);
    expect(root.returnValue).toBe("confirm");
    confirm.focus();
    root.dispatchEvent(new CustomEvent("hv-dialog-close"));
    expect(document.activeElement).toBe(after);
    root.remove();
    after.remove();
  });
  test("a refusal stays open and says why", async () => {
    const { root, confirm, error } = dialog();
    confirming(root, async () => Promise.reject(new Error("That isn’t the host’s name.")), {}, new AbortController().signal);
    confirm.click();
    await tick();
    expect(root.open).toBe(true);
    expect(root.hasAttribute("aria-busy")).toBe(false);
    expect(error.hidden).toBe(false);
    expect(error.textContent).toBe("That isn’t the host’s name.");
    root.remove();
  });
  test("Enter in the field confirms when asked to", async () => {
    const { root, input } = dialog();
    let runs = 0;
    confirming(root, async () => void runs++, { enter: true }, new AbortController().signal);
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await tick();
    expect(runs).toBe(1);
    root.remove();
  });
  test("closing clears the field and the error", async () => {
    const { root, input, confirm, error } = dialog();
    confirming(root, async () => Promise.reject(new Error("No.")), {}, new AbortController().signal);
    input.value = "tenant-6";
    confirm.click();
    await tick();
    root.dispatchEvent(new CustomEvent("hv-dialog-close"));
    expect(input.value).toBe("");
    expect(error.hidden).toBe(true);
    expect(error.textContent).toBe("");
    root.remove();
  });

  test("closing unticks a checkbox and keeps its value", () => {
    const { root } = dialog();
    const box = h("input", { type: "checkbox", value: "purge" });
    root.append(box);
    confirming(root, async () => {}, {}, new AbortController().signal);
    box.checked = true;
    root.dispatchEvent(new CustomEvent("hv-dialog-close"));
    expect([box.checked, box.value]).toEqual([false, "purge"]);
    root.remove();
  });
});
