import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import type { ServiceIdentity } from "../../data/types";
import type { CoreInstance } from "../../shell/instance";
import { h } from "../../dom/h";
import { withDom } from "../../testing/dom";
import { hostPicker } from "./hostPicker";
import { modeChoices, modeSheet, modeStatus } from "./modeSheet";
import { attachReturn, firstUsable, fragmentProblem, hostToSend, keyNameProblem, needsTypedDid, readWebSetup, withoutAttach } from "./rules";
import { setupSection } from "./setupSection";

withDom();

const api = () => createFixtureAdapter({ latencyMs: 0 });
const base = { attachedAccountDid: null, setupComplete: true, updatedAt: null };
const instance = (): CoreInstance => ({ key: "x", api: api(), basePath: "/projects/x" });
async function until(done: () => boolean) {
  for (let i = 0; i < 50 && !done(); i++) await new Promise((resolve) => setTimeout(resolve, 5));
}

/** The mode sheet's markup, as ServiceIdentity.astro draws it. */
function modeDialog() {
  const root = h(
    "div",
    null,
    h(
      "dialog",
      { id: "si-mode", "data-hv-dialog": "sheet" },
      h(
        "div",
        { "data-step": "confirm" },
        h("p", { "data-slot": "plc-loss", hidden: true }),
        h("p", { "data-slot": "attached-note", hidden: true }),
        h("div", { "data-slot": "typed", hidden: true }, h("label", { for: "si-mode-did" }), h("input", { id: "si-mode-did" })),
      ),
      h(
        "div",
        { "data-step": "choose", hidden: true },
        h("div", { "data-slot": "status" }),
        h("div", { "data-slot": "modes" }),
        h("div", { "data-slot": "hosts" }),
        h("div", { "data-slot": "account", hidden: true }, h("div", { "data-typeahead": true }, h("input", { role: "combobox" }), h("ul", { role: "listbox" }))),
        h("p", { "data-slot": "error", hidden: true }),
      ),
      h("button", { "data-step": "confirm", "data-action": "continue" }, h("span", { class: "hv-button-body" }, h("span", null, "Continue"))),
      h("button", { "data-step": "choose", "data-action": "back" }, h("span", { class: "hv-button-body" }, h("span", null, "Back"))),
      h("button", { "data-step": "choose", "data-action": "change" }, h("span", { class: "hv-button-body" }, h("span", null, "Change mode"))),
    ),
  );
  document.body.replaceChildren(root);
  return root;
}

describe("changing the identity mode (port of HappyView's reset)", () => {
  const open = (identity: ServiceIdentity) => {
    const root = modeDialog();
    modeSheet(root, instance(), () => {}, new AbortController().signal)(identity);
    return root;
  };
  const shown = (root: HTMLElement, slot: string) => {
    const part = root.querySelector<HTMLElement>(`[data-slot=${slot}]`)!;
    return part.hidden ? "" : part.textContent!;
  };

  test("leaving a registered did:plc says the DID and rotation key are lost, and is typed", () => {
    const root = open({ ...base, mode: "did_plc", did: "did:plc:abc" });
    expect(shown(root, "plc-loss")).toContain("did:plc:abc is deleted from this instance, with its rotation key.");
    expect(shown(root, "typed")).toBe("Type did:plc:abc to continue");
    const proceed = root.querySelector("[data-action=continue]")!;
    expect(proceed.getAttribute("aria-disabled")).toBe("true");
    const typed = root.querySelector<HTMLInputElement>("#si-mode-did")!;
    typed.value = "did:plc:abc";
    typed.dispatchEvent(new Event("input"));
    expect(proceed.getAttribute("aria-disabled")).toBeNull();
  });

  test("leaving did:web needs no typing", () => {
    const root = open({ ...base, mode: "did_web", did: "did:web:x.test" });
    expect(shown(root, "typed")).toBe("");
    expect(shown(root, "plc-loss")).toBe("");
  });

  test("leaving an attached account says its DID document still lists the instance", () => {
    expect(shown(open({ ...base, mode: "attach_account", did: "did:plc:acct" }), "attached-note")).toContain("keeps listing this instance");
  });
});

describe("finishing an identity change", () => {
  const panel = async (identity: ServiceIdentity) => {
    const root = h("div", null, h("dialog", { id: "si-did-document" }, h("div", { "data-slot": "code" })));
    const slot = h("div");
    root.append(slot);
    document.body.replaceChildren(root);
    const icon = () => h("template");
    setupSection(slot, { ...instance(), root, icons: { plus: icon(), check: icon(), alert: icon(), close: icon() }, done: () => {}, changed: () => {} }, new AbortController().signal)(identity, 1);
    return slot;
  };

  test("nothing once setup is complete", async () => {
    expect((await panel({ ...base, mode: "did_plc", did: "did:plc:abc" })).textContent).toBe("");
  });

  test("did:plc waits for Register; did:web starts by reading its document", async () => {
    expect((await panel({ ...base, setupComplete: false, mode: "did_plc", did: null })).textContent).toContain("Register the DID");
    expect((await panel({ ...base, setupComplete: false, mode: "did_web", did: null })).textContent).toContain("Checking the DID document");
  });

  test("a did:plc already registered goes straight to its key, never registering again", async () => {
    const text = (await panel({ ...base, setupComplete: false, mode: "did_plc", did: "did:plc:abc" })).textContent!;
    expect(text).toContain("did:plc:abc");
    expect(text).toContain("Download the rotation key");
    expect(text).not.toContain("Register the DID");
    expect(text).toContain("I've stored the rotation key somewhere safe.");
  });

  test("a did:web's checks come back, and Finish waits on them", async () => {
    const slot = await panel({ ...base, setupComplete: false, mode: "did_web", did: "did:web:cartridge.happyview.dev" });
    await until(() => slot.querySelector(".hv-checklist") !== null);
    expect(slot.textContent).toContain("did:web:cartridge.happyview.dev");
    expect(slot.querySelectorAll(".hv-checklist li").length).toBeGreaterThan(0);
    const finish = [...slot.querySelectorAll("button")].find((b) => b.textContent === "Finish setup")!;
    const passing = slot.querySelectorAll(".hv-checklist-failed").length === 0;
    expect(finish.getAttribute("aria-disabled")).toBe(passing ? null : "true");
  });
});

describe("modes the instance doesn't allow", () => {
  const input = (field: HTMLElement, mode: string) => field.querySelector<HTMLInputElement>(`#identity-mode-${mode}`)!;
  const choices = (allowed?: Parameters<typeof modeChoices>[0]["allowed"], webHost?: string) => modeChoices({ current: "did_plc", chosen: null, allowed, webHost, onChoose: () => {} });

  test("a refused mode is disabled and says why, in place of its description", () => {
    const field = choices({ did_web: { ok: false, reason: "did:web is only available on the project's own HappyProto address." } });
    expect(input(field, "did_web").disabled).toBe(true);
    expect(field.textContent).toContain("did:web is only available on the project's own HappyProto address.");
    expect(field.textContent).not.toContain("A did:web from the instance");
    expect(field.textContent).not.toContain("(recommended)");
    expect(input(field, "attach_account").disabled).toBe(false);
  });

  test("a refusal without a reason still says so; the current mode shows selected, not disabled (Trezy, Dec 3 round 4)", () => {
    expect(choices({ attach_account: { ok: false } }).textContent).toContain("Not available on this instance.");
    const field = choices();
    expect(input(field, "did_web").disabled).toBe(false);
    // The domain a did:web would use is said up front (MARVIN, Dec 3).
    expect(choices(undefined, "birbhouse1.happyproto.at").textContent).toContain("did:web:birbhouse1.happyproto.at");
    expect(input(field, "did_plc").disabled).toBe(false);
    expect(input(field, "did_plc").checked).toBe(true);
    expect(input(field, "did_web").checked).toBe(false);
  });
});

describe("choosing a mode fails closed (MARVIN, Dec 3)", () => {
  const status = (read: boolean, failure: unknown) => h("div", null, modeStatus(read, failure, () => {}));

  test("when the instance can't say which modes it allows: the error, Try again, and no mode can be chosen", () => {
    const shown = status(false, new Error("The instance didn't answer."));
    expect(shown.querySelector("[role=alert]")!.textContent).toBe("The instance didn't answer.");
    expect(shown.querySelector("button")!.textContent).toBe("Try again");
    expect(modeChoices({ current: "did_web", chosen: null, locked: true, onChoose: () => {} }).disabled).toBe(true);
  });

  test("while it's asked, nothing can be chosen; once read, the modes open", () => {
    expect(status(false, null).textContent).toContain("Checking which modes this instance allows");
    expect(status(true, null).textContent).toBe("");
    expect(modeChoices({ current: "did_web", chosen: null, onChoose: () => {} }).disabled).toBe(false);
  });
});

describe("choosing a did:web's domain (hv#623)", () => {
  const hosts = [
    { host: "acme.hpy.at", primary: true },
    { host: "api.acme.dev", primary: false },
    { host: "old.acme.dev", primary: false },
  ];

  test("the usable domain chosen first: the current one, else the primary, else any that passed", () => {
    const ok = { state: "ok" } as const;
    const failed = { state: "failed", reason: "no" } as const;
    expect(firstUsable(hosts, { "acme.hpy.at": ok, "api.acme.dev": ok }, "api.acme.dev")).toBe("api.acme.dev");
    expect(firstUsable(hosts, { "acme.hpy.at": ok, "api.acme.dev": ok }, null)).toBe("acme.hpy.at");
    expect(firstUsable(hosts, { "acme.hpy.at": failed, "api.acme.dev": ok }, null)).toBe("api.acme.dev");
    expect(firstUsable(hosts, { "acme.hpy.at": { state: "checking" } }, null)).toBeNull();
  });

  test("a domain that doesn't reach the instance says why and can't be chosen; the note says what the choice ties", () => {
    const picker = hostPicker({
      hosts,
      checks: { "acme.hpy.at": { state: "ok" }, "api.acme.dev": { state: "failed", reason: "api.acme.dev doesn't reach this instance yet." }, "old.acme.dev": { state: "checking" } },
      value: "acme.hpy.at",
      onChange: () => {},
    });
    const text = picker.textContent!;
    expect(text).toContain("did:web:acme.hpy.at");
    expect(text).toContain("api.acme.dev doesn't reach this instance yet.");
    expect(text).toContain("Checking it reaches this instance");
    expect(text).toContain("The identity is tied to this domain.");
    const input = (host: string) => picker.querySelector<HTMLInputElement>(`#did-web-host-${host.replace(/[^a-z0-9]/gi, "-")}`)!;
    expect(input("acme.hpy.at").disabled).toBe(false);
    expect(input("acme.hpy.at").checked).toBe(true);
    expect(input("api.acme.dev").disabled).toBe(true);
    expect(input("old.acme.dev").disabled).toBe(true);
  });

  test("moving a chosen did:web asks for the DID typed, keeps setup, and the same domain is a no-op", async () => {
    const fixture = api();
    await fixture.identitySetup.changeMode("not_exposed", undefined, { expectedMode: "did_web" });
    await fixture.identitySetup.changeMode("did_web", undefined, { expectedMode: "not_exposed", didWebHost: "cartridge.happyview.dev" });
    expect((await fixture.identitySetup.status()).didWeb?.chosen).toBe("cartridge.happyview.dev");
    await fixture.identitySetup.changeMode("did_web", undefined, { expectedMode: "did_web", didWebHost: "cartridge.happyview.dev" });
    // Leaving a chosen did:web is typed, as leaving a did:plc is.
    expect(fixture.identitySetup.changeMode("not_exposed", undefined, { expectedMode: "did_web" })).rejects.toMatchObject({ code: "confirm" });
    // A domain that doesn't reach the instance is refused with the reason.
    expect(fixture.identitySetup.changeMode("did_web", undefined, { expectedMode: "did_web", didWebHost: "api.cartridge.games" })).rejects.toThrow("doesn't reach this instance");
    expect(await fixture.identitySetup.checkDidWebHost("nope.example")).toMatchObject({ ok: false });
  });
});

describe("the DID document's entries", () => {
  test("a key is added under its name and removed by it; a duplicate or bad name is refused", async () => {
    const fixture = api();
    const added = await fixture.createVerificationMethod("signing_2");
    expect(added.fragment).toBe("#signing_2");
    expect((await fixture.listVerificationMethods()).map((m) => m.fragment)).toContain("#signing_2");
    expect(fixture.createVerificationMethod("signing_2")).rejects.toThrow("already exists");
    expect(fixture.createVerificationMethod("bad-name")).rejects.toThrow();
    await fixture.deleteVerificationMethod("#signing_2");
    expect((await fixture.listVerificationMethods()).map((m) => m.fragment)).not.toContain("#signing_2");
  });

  test("a key's name is checked as it's typed: its form, the instance's own, and the document's", () => {
    expect(keyNameProblem("", [])).toBeUndefined();
    expect(keyNameProblem("bad-name", [])).toBe("Letters, numbers and _ only.");
    expect(keyNameProblem("atproto", [])).toBe("#atproto is managed by the instance.");
    expect(keyNameProblem("signing", ["signing"])).toBe("#signing is already in the document.");
    expect(keyNameProblem("signing_2", ["signing"])).toBeUndefined();
    expect(fragmentProblem("#9lives")).toBe("Start with a letter; then letters, numbers, - and _.");
    expect(fragmentProblem("#atproto_appview")).toBeUndefined();
  });

  test("a fragment already in the document is refused, as HappyView's unique index does", async () => {
    const fixture = api();
    await fixture.createServiceEntry({ fragment: "atproto_appview", type: "AtprotoAppView" });
    expect(fixture.createServiceEntry({ fragment: "#atproto_appview", type: "AtprotoAppView" })).rejects.toThrow("already in the DID document");
  });
});

describe("the did:web domain choice is detected, not version-gated (MARVIN, Dec 3)", () => {
  const statusOf = async (body: Record<string, unknown>) => {
    const { createHappyViewAdapter } = await import("../../data/happyview");
    const send = async () => new Response(JSON.stringify({ identity_mode: "did_web", identity_configured: true, plc_verified: false, setup_complete: true, ...body }), { status: 200 });
    return createHappyViewAdapter({ send, identityModes: true }).identitySetup.status();
  };

  test("an instance whose setup status has no did_web gets no domain choice, whatever version it runs", async () => {
    expect((await statusOf({})).didWeb).toBeUndefined();
    expect((await statusOf({ did_web: null })).didWeb).toBeUndefined();
    expect((await statusOf({ did_web: { chosen: "a.test" } })).didWeb).toBeUndefined();
  });

  test("one that has it gets its domains and its choice", async () => {
    expect((await statusOf({ did_web: { hosts: [{ host: "a.test", primary: true }], chosen: null } })).didWeb).toEqual({ hosts: [{ host: "a.test", primary: true }], chosen: null });
    expect((await statusOf({ did_web: { hosts: [{ host: "a.test", primary: true }], chosen: "a.test" } })).didWeb?.chosen).toBe("a.test");
  });
});

describe("without did_web in the setup status (no domain choice)", () => {
  test("the mode sheet sends no domain, and leaving a did:web isn't typed", () => {
    expect(hostToSend("did_web", false, "api.acme.dev")).toBeUndefined();
    expect(hostToSend("did_web", true, "api.acme.dev")).toBe("api.acme.dev");
    expect(hostToSend("did_plc", true, "api.acme.dev")).toBeUndefined();
    expect(needsTypedDid("did_web", "did:web:a.test", false, "a.test")).toBe(false);
    expect(needsTypedDid("did_web", "did:web:a.test", true, null)).toBe(false);
    expect(needsTypedDid("did_web", "did:web:a.test", true, "a.test")).toBe(true);
    expect(needsTypedDid("did_plc", "did:plc:abc", false, null)).toBe(true);
  });

  test("setup reads the primary domain and checks what the dashboard's address serves; with did_web the instance checks the domain", async () => {
    const fixture = api();
    const asked: string[] = [];
    const spy = (detected: boolean) => ({
      ...fixture,
      identitySetup: {
        ...fixture.identitySetup,
        // An instance without hv#623 answers its status with no did_web.
        status: async () => {
          const status = await fixture.identitySetup.status();
          return detected ? status : { ...status, didWeb: undefined };
        },
        checkDidWebHost: (host: string) => (asked.push(`check ${host}`), fixture.identitySetup.checkDidWebHost(host)),
        publishedDidDocument: () => (asked.push("published"), fixture.identitySetup.publishedDidDocument()),
      },
    });
    const old = await readWebSetup(spy(false), "did:web:cartridge.happyview.dev");
    expect(old.host).toBe("cartridge.happyview.dev");
    expect(old.reach.ok).toBe(true);
    expect(asked).toEqual(["published"]);
    asked.length = 0;
    const next = await readWebSetup(spy(true), "did:web:cartridge.happyview.dev");
    expect(next.reach.ok).toBe(true);
    expect(asked).toEqual(["check cartridge.happyview.dev"]);
  });
});

describe("back from the attach sign-in", () => {
  const pending = { did: "did:plc:acct", at: 1_000, state: "s1" };

  test("only this tab's own state, in time, is confirmed; the sign-in's own failure is said", () => {
    expect(attachReturn(new URLSearchParams(""), "did:plc:acct", pending, 2_000)).toBeNull();
    expect(attachReturn(new URLSearchParams("attach_state=s1"), "did:plc:acct", pending, 2_000)).toEqual({ state: "s1" });
    expect(attachReturn(new URLSearchParams("attach_state=s2"), "did:plc:acct", pending, 2_000)).toEqual({ failure: "That sign-in has expired. Sign in again." });
    expect(attachReturn(new URLSearchParams("attach_state=s1"), "did:plc:acct", pending, 1_000 + 11 * 60_000)).toEqual({ failure: "That sign-in has expired. Sign in again." });
    expect(attachReturn(new URLSearchParams("attach_state=s1&attach=error&message=denied"), "did:plc:acct", pending, 2_000)).toEqual({ failure: "The sign-in didn't finish: denied. Sign in again." });
    expect(attachReturn(new URLSearchParams("attach_state=s2&attach=error&message=denied"), "did:plc:acct", pending, 2_000)).toEqual({ failure: "The sign-in didn't finish. Sign in again." });
    expect(attachReturn(new URLSearchParams("attach_state=s1&attach=error&message=denied"), "did:plc:acct", null, 2_000)).toEqual({ failure: "The sign-in didn't finish. Sign in again." });
  });

  test("the state leaves the address, and the rest stays", () => {
    expect(withoutAttach("/projects/x/service-identity", new URLSearchParams("fixture=normal&attach_state=s1&attach=error&message=no"))).toBe("/projects/x/service-identity?fixture=normal");
    expect(withoutAttach("/service-identity", new URLSearchParams("attach_state=s1"))).toBe("/service-identity");
  });
});
