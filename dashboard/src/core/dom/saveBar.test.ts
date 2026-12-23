import { describe, expect, test } from "bun:test";
import { unsavedBars } from "@happyview/design-system/behaviors";
import { saveBar } from "./saveBar";
import { withDom } from "../testing/dom";

withDom();

describe("the save bar", () => {
  const mount = () => {
    const host = document.createElement("div");
    document.body.replaceChildren(host);
    const calls: string[] = [];
    const dialog = document.createElement("dialog");
    const update = saveBar(host, { label: "Save overage", dialog, onDiscard: () => calls.push("discard"), onSave: () => calls.push("save") }, new AbortController().signal);
    return { host, calls, update, bar: () => host.querySelector<HTMLElement>(".hv-save-bar") };
  };

  test("docks with changes, says so once, and offers Discard and Save", () => {
    const { host, update, bar, calls } = mount();
    update({ dirty: false, saving: false, saved: false });
    expect(bar()!.hidden).toBe(true);
    update({ dirty: true, saving: false, saved: false });
    expect(bar()!.getAttribute("aria-label")).toBe("Save overage");
    expect(bar()!.textContent).toBe("Unsaved changesDiscardSave");
    expect(host.querySelector("[role=status]")!.textContent).toBe("Unsaved changes");
    for (const press of bar()!.querySelectorAll("button")) press.click();
    expect(calls).toEqual(["discard", "save"]);
  });

  test("a form with a review step docks Discard, Review changes and Save; Continue editing while reviewing (Trezy, Dec 3 round 3)", () => {
    const host = document.createElement("div");
    document.body.replaceChildren(host);
    const update = saveBar(host, { label: "Save", dialog: document.createElement("dialog"), onDiscard: () => {}, onSave: () => {}, onReview: () => {} }, new AbortController().signal);
    const words = () => [...host.querySelectorAll<HTMLButtonElement>(".hv-save-bar button")].filter((b) => !b.hidden).map((b) => b.textContent);
    update({ dirty: true, saving: false, saved: false, review: { reviewing: false } });
    expect(words()).toEqual(["Discard", "Review changes", "Save"]);
    update({ dirty: true, saving: false, saved: false, review: { reviewing: true } });
    expect(words()).toEqual(["Discard", "Continue editing", "Save"]);
  });

  test("the DS guard finds its changes, the page's dialog, and the paths that keep them", () => {
    const host = document.createElement("div");
    document.body.replaceChildren(host);
    const dialog = document.createElement("dialog");
    const update = saveBar(host, { label: "Save", dialog, keep: ["/lexicons/a b/*"], keepsDraft: true, onDiscard: () => {}, onSave: () => {} }, new AbortController().signal);
    const slot = host.querySelector<HTMLElement>("[data-hv-save-bar]")!;
    expect([dialog.parentElement, slot.dataset.hvKeep, slot.hasAttribute("data-hv-keep-draft")]).toEqual([slot, "/lexicons/a%20b/*", true]);
    update({ dirty: true, saving: false, saved: false });
    expect(unsavedBars()).toEqual([slot]);
    update({ dirty: false, saving: false, saved: true });
    expect(unsavedBars()).toEqual([]);
  });

  test("a save that can't go yet is disabled; one under way is busy", () => {
    const { update, bar } = mount();
    update({ dirty: true, saving: false, saved: false, saveDisabled: true });
    expect(bar()!.querySelector<HTMLButtonElement>(".hv-button--primary")!.disabled).toBe(true);
    update({ dirty: true, saving: true, saved: false });
    const save = bar()!.querySelector<HTMLButtonElement>(".hv-button--primary")!;
    expect(save.getAttribute("aria-busy")).toBe("true");
    expect(bar()!.querySelector<HTMLButtonElement>("button")!.disabled).toBe(true);
  });

  test("a failed save stays docked and says Not saved; a saved one leaves, and focus waits where it was", () => {
    const { host, update, bar } = mount();
    update({ dirty: true, saving: true, saved: false });
    update({ dirty: true, saving: false, saved: false, error: "No card on file." });
    expect(bar()!.querySelector(".hv-save-bar-status")!.textContent).toBe("Not saved");
    bar()!.querySelector<HTMLButtonElement>(".hv-button--primary")!.focus();
    update({ dirty: true, saving: true, saved: false });
    update({ dirty: false, saving: false, saved: true });
    expect(bar()!.hidden).toBe(true);
    expect(document.activeElement).toBe(host.querySelector("p[tabindex='-1']"));
  });
});
