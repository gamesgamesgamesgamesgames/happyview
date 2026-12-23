import { afterEach, describe, expect, test } from "bun:test";
import { h } from "../dom/h";
import { withDom } from "../testing/dom";
import { actorTypeahead } from "./typeahead";

withDom();

const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

function field() {
  const root = h(
    "div",
    { "data-typeahead": true },
    h("input", { role: "combobox", "aria-expanded": "false" }),
    h("ul", { id: "who-list", role: "listbox", hidden: true }),
  );
  document.body.append(root);
  return { root, input: root.querySelector("input")!, list: root.querySelector("ul")! };
}

const type = (input: HTMLInputElement, value: string) => {
  input.value = value;
  input.dispatchEvent(new Event("input"));
};

describe("actorTypeahead", () => {
  test("suggests accounts as a handle is typed, and Enter picks one", async () => {
    globalThis.fetch = (() => Promise.resolve(new Response(JSON.stringify({ actors: [{ did: "did:plc:a", handle: "alice.test", displayName: "Alice" }, { did: "did:plc:b", handle: "alf.test" }] })))) as unknown as typeof fetch;
    const { root, input, list } = field();
    const picked: string[] = [];
    const typed: string[] = [];
    actorTypeahead(root, { onInput: (v) => typed.push(v), onPick: (a) => picked.push(a.did) }, new AbortController().signal);
    type(input, "al");
    await wait(260);
    expect(list.hidden).toBe(false);
    expect(input.getAttribute("aria-expanded")).toBe("true");
    expect(list.textContent).toBe("@alice.testAlice@alf.test");
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown" }));
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown" }));
    expect(input.getAttribute("aria-activedescendant")).toBe("who-list-1");
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    expect(input.value).toBe("alf.test");
    expect(picked).toEqual(["did:plc:b"]);
    expect(typed).toEqual(["al", "alf.test"]);
    expect(list.hidden).toBe(true);
  });

  test("a DID or a single letter asks nothing; Escape closes the list", async () => {
    let asked = 0;
    globalThis.fetch = (() => (asked++, Promise.resolve(new Response(JSON.stringify({ actors: [{ did: "did:plc:a", handle: "alice.test" }] }))))) as unknown as typeof fetch;
    const { root, input, list } = field();
    const typeahead = actorTypeahead(root, {}, new AbortController().signal);
    type(input, "did:plc:abc");
    type(input, "a");
    await wait(260);
    expect(asked).toBe(0);
    type(input, "ali");
    await wait(260);
    expect(list.hidden).toBe(false);
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(list.hidden).toBe(true);
    typeahead.set("");
    expect(input.value).toBe("");
  });
});
