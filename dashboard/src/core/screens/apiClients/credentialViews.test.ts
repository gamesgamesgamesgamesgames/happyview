import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import type { ApiClient } from "../../data/types";
import { h } from "../../dom/h";
import { withDom } from "../../testing/dom";
import { credentials, newSecret } from "./credentials";

withDom();

async function until(done: () => boolean) {
  for (let i = 0; i < 50 && !done(); i++) await new Promise((resolve) => setTimeout(resolve, 5));
}

/** The templates and dialogs credentials() uses, as Api.astro draws them. */
function page() {
  const dialog = (id: string, ...extra: Node[]) =>
    h(
      "dialog",
      { id },
      h("h2", { class: "hv-dialog-title" }),
      h("p", { "data-slot": "text" }),
      h("p", { "data-slot": "warning", hidden: true }),
      ...extra,
      h("p", { "data-slot": "error", hidden: true }),
      h("button", { "data-confirm": true }, h("span", { class: "hv-button-body" }, h("span", null, "Confirm"))),
    );
  const template = (attrs: Record<string, string>, ...children: Node[]) => {
    const t = h("template", attrs);
    t.content.append(...children);
    return t;
  };
  const root = h(
    "div",
    null,
    template({ "data-copy": "" }, h("button", { "data-hv-copy": "" })),
    template({ "data-icon": "plus" }, h("svg" as "span")),
    template({ "data-icon": "key" }, h("svg" as "span")),
    dialog("api-secret-revoke"),
    dialog("api-signing-rotate", h("input", { type: "checkbox", id: "api-signing-now" })),
    dialog("api-signing-revoke"),
    dialog("api-signing-remove"),
  );
  document.body.replaceChildren(root);
  return root;
}

const sample: ApiClient = {
  id: "01JB8W7Q5Z",
  key: "hvc_8f3a1c9d2e7b",
  name: "Cartridge web",
  clientUri: "https://cartridge.games",
  clientIdUrl: "https://cartridge.games/client-metadata.json",
  scopes: "atproto",
  rateLimitCapacity: null,
  rateLimitRefill: null,
  type: "confidential",
  active: true,
  createdAt: "2026-12-01T00:00:00Z",
  builtin: false,
};

describe("the one-time secret", () => {
  test("shows the value with a copy button and says it won't be shown again", () => {
    const root = page();
    const out = newSecret(root.querySelector("template[data-copy]")!, "staging", "hvs_once");
    expect(out.textContent).toContain("hvs_once");
    expect(out.querySelector("[aria-label='Copy the staging secret']")).not.toBeNull();
    expect(out.textContent).toContain("It won't be shown again.");
  });

  test("the secrets view starts with no secret value, and closing it empties it", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const client = (await api.listApiClients()).find((c) => c.type === "confidential" && !c.builtin)!;
    const root = page();
    const slot = root.appendChild(h("div"));
    const views = credentials(root, api, new AbortController().signal);
    views.show(client, "secrets", true, slot);
    expect(slot.querySelector(".hv-secret")).toBeNull();
    await until(() => slot.querySelector("table, .hv-state--empty") !== null);
    const label = slot.querySelector<HTMLInputElement>("#client-secret-label")!;
    label.value = "staging";
    slot.querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await until(() => slot.querySelector(".hv-secret") !== null);
    expect(slot.querySelector(".hv-secret")!.textContent).toMatch(/\S{16,}/);
    views.stop();
    expect(slot.childElementCount).toBe(0);
  });
});

describe("credential actions follow api-clients:edit", () => {
  test("only an editor can add a secret", () => {
    const root = page();
    const views = credentials(root, createFixtureAdapter({ latencyMs: 0 }), new AbortController().signal);
    const slot = root.appendChild(h("div"));
    views.show(sample, "secrets", true, slot);
    expect(slot.textContent).toContain("Add a secret");
    views.show(sample, "signing", false, slot);
    views.show(sample, "secrets", false, slot);
    expect(slot.textContent).not.toContain("Add a secret");
  });
});
