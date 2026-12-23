import { describe, expect, test } from "bun:test";
import type { SpaceHandoff, SpaceIdentity } from "../../data/types";
import { withDom } from "../../testing/dom";
import { hostingView, identityView } from "./views";

withDom();

const name = (did: string) => document.createTextNode(did);

const identity: SpaceIdentity = {
  did: "did:plc:abc",
  rotationKeys: [
    { key: "did:key:zHV", holder: "happyview" },
    { key: "did:key:zCreator", holder: "creator" },
  ],
  verificationMethods: { atproto: "did:key:zSign" },
  services: { atproto_pds: { type: "AtprotoPersonalDataServer", endpoint: "https://hv.example" } },
  alsoKnownAs: [],
  headCid: "bafy",
  headCreatedAt: "2026-12-01T00:00:00Z",
  happyviewCanSign: true,
  operations: [],
};

const none = {
  rotationKeysAdded: [],
  rotationKeysRemoved: [],
  rotationKeysReordered: false,
  verificationMethodsChanged: [],
  servicesChanged: [],
  alsoKnownAsChanged: false,
  relinquishes: false,
  warnings: [],
};

const handoff = (over: Partial<SpaceHandoff> = {}): SpaceHandoff => ({
  id: "ho-1",
  kind: "space_did",
  targetPds: "https://pds.example.com",
  handle: "x.pds.example.com",
  step: "frozen",
  state: "active",
  error: null,
  startedBy: "did:plc:me",
  switchedAt: null,
  watchUntil: null,
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
  move: null,
  ...over,
});

describe("the identity view", () => {
  test("keys in order with their holders, the document and the operations", () => {
    const copy = document.createElement("template");
    copy.innerHTML = "<button data-hv-copy></button>";
    const out = identityView(
      { ...identity, operations: [{ id: "op-1", prev: "bafy", summary: { ...none, rotationKeysAdded: ["did:key:zNew"] }, state: "submitted", actorDid: "did:plc:me", createdAt: "2026-12-02T00:00:00Z" }] },
      name,
      copy,
    ).textContent!;
    expect(out).toContain("1. did:key:zHV");
    expect(out).toContain("this instance");
    expect(out).toContain("2. did:key:zCreator");
    expect(out).toContain("#atproto_pds");
    expect(out).toContain("Adds rotation key did:key:zNew");
    expect(out).toContain("can sign");
  });
});

describe("the hosting view", () => {
  test("a hand-off reads as a hand-off, a creator's move as a move", () => {
    const html = (h: SpaceHandoff | null) => hostingView("handing_off", h, name).outerHTML;
    expect(html(handoff())).toContain(">hand-off<");
    const held = html(handoff({ kind: "user_authority", move: { importStartedAt: null, importedAt: null, heldAt: "2026-12-01T00:01:00Z" } }));
    expect(held).toContain("creator's move");
    expect(held).toContain(">held<");
    expect(html(null)).not.toContain("hv-section");
  });
});
