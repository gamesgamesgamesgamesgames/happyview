import { describe, expect, test } from "bun:test";
import type { LexiconDisposal } from "../../data/plugins";
import { withDom } from "../../testing/dom";
import { firstDisposal, lexiconChoices } from "./parts";

withDom();

const radios = (el: HTMLElement) => [...el.querySelectorAll<HTMLInputElement>("input[type=radio]")].map((r) => ({ checked: r.checked, disabled: r.disabled }));

describe("removing a plugin's lexicons by permission (parity audit, Dec 23)", () => {
  test("keeps by default when the viewer may keep one", () => {
    expect(firstDisposal({ keep: true, remove: true })).toBe("keep");
    expect(firstDisposal({ keep: false, remove: true })).toBe("remove");
    expect(firstDisposal({ keep: false, remove: false })).toBeUndefined();
  });

  test("disables the choice the viewer can't make and says which permission it needs", () => {
    const choices: Partial<Record<string, LexiconDisposal>> = { "com.example.steam.game": "remove" };
    const el = lexiconChoices(["com.example.steam.game"], choices, { keep: false, remove: true });
    expect(radios(el)).toEqual([
      { checked: false, disabled: true },
      { checked: true, disabled: false },
    ]);
    expect(el.textContent).toContain("Keeping a lexicon needs the lexicons:create permission.");
    expect(el.textContent).not.toContain("Removing a lexicon");
  });

  test("records the choice as it changes", () => {
    const choices: Partial<Record<string, LexiconDisposal>> = { "com.example.steam.game": "keep" };
    const el = lexiconChoices(["com.example.steam.game"], choices, { keep: true, remove: true });
    const remove = el.querySelectorAll<HTMLInputElement>("input[type=radio]")[1]!;
    remove.checked = true;
    remove.dispatchEvent(new Event("change"));
    expect(choices["com.example.steam.game"]).toBe("remove");
  });
});
