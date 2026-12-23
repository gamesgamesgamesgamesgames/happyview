import type { SpaceHandoff, SpaceHosting, SpaceIdentity, SpaceIdentityChange } from "../../data/types";
import { badge, stacked, timestamp } from "../../dom/bits";
import { copyButton } from "../../dom/copy";
import { emptyState, fact, h } from "../../dom/h";
import { HOSTING, STATE_TONES } from "./hosting";
import { describeChange, HOLDER_LABELS, OPERATION_TONES } from "./spaceIdentity";

type Name = (did: string) => Node;

const row = (...children: Parameters<typeof h>[2][]) => h("div", { class: "hv-setting" }, ...children);
const section = (id: string, title: string, ...children: Parameters<typeof h>[2][]) =>
  h("section", { class: "hv-section", "aria-labelledby": id }, h("h2", { id, class: "hv-section-title" }, title), ...children);

/** What an operation changes, a line each. */
export const changeLines = (change: SpaceIdentityChange) => h("ul", { class: "hv-notes" }, describeChange(change).map((line) => h("li", { class: "hv-break" }, line)));

/** A space's DID: its keys in order with their holders, its document, and the operations signed here. */
export function identityView(identity: SpaceIdentity, name: Name, copy: HTMLTemplateElement): HTMLElement {
  return h(
    "div",
    { class: "hv-stack" },
    h(
      "dl",
      { class: "hv-facts" },
      fact("DID", [h("span", { class: "hv-mono hv-break" }, identity.did), " ", copyButton(copy, identity.did, "Copy DID")], true),
      fact("last operation", stacked(identity.headCreatedAt)),
      fact("this instance", identity.happyviewCanSign ? badge("can sign", "success") : badge("can't sign", "warning")),
    ),
    section(
      "space-rotation-keys",
      "rotation keys",
      identity.rotationKeys.map(({ key, holder }, i) =>
        row(
          h("span", { class: "hv-setting-label hv-mono hv-break" }, `${i + 1}. ${key}`),
          h("span", { class: "hv-setting-value" }, badge(HOLDER_LABELS[holder], holder === "happyview" ? "accent" : "neutral")),
        ),
      ),
    ),
    section(
      "space-verification-methods",
      "verification methods",
      Object.entries(identity.verificationMethods).map(([method, key]) =>
        row(h("span", { class: "hv-setting-label hv-mono" }, `#${method}`), h("span", { class: "hv-setting-value hv-mono hv-break" }, key)),
      ),
    ),
    section(
      "space-services",
      "services",
      Object.entries(identity.services).map(([service, { type, endpoint }]) =>
        row(h("span", { class: "hv-setting-label hv-mono" }, `#${service}`), h("span", { class: "hv-setting-value" }, h("span", { class: "hv-mono hv-break" }, endpoint), " ", badge(type))),
      ),
    ),
    identity.alsoKnownAs.length > 0 &&
      section(
        "space-aka",
        "also known as",
        identity.alsoKnownAs.map((aka) => row(h("span", { class: "hv-setting-label hv-mono hv-break" }, aka))),
      ),
    section(
      "space-operations",
      "operations signed here",
      identity.operations.length === 0
        ? emptyState("None yet")
        : identity.operations.map((op) =>
            row(
              h("span", { class: "hv-setting-text" }, h("span", { class: "hv-setting-label" }, timestamp(op.createdAt), " · ", name(op.actorDid)), changeLines(op.summary)),
              h("span", { class: "hv-setting-value" }, badge(op.state, OPERATION_TONES[op.state] ?? "neutral")),
            ),
          ),
    ),
  );
}

/** Where a space is hosted, and the hand-off or creator's move under way or last made. */
export function hostingView(hosting: SpaceHosting, handoff: SpaceHandoff | null, name: Name): HTMLElement {
  return h(
    "div",
    { class: "hv-stack" },
    h("dl", { class: "hv-facts" }, fact("hosted", badge(HOSTING[hosting].label, HOSTING[hosting].tone))),
    handoff &&
      section(
        "space-handoff",
        handoff.kind === "user_authority" ? "creator's move" : "hand-off",
        h(
          "dl",
          { class: "hv-facts" },
          fact("to", h("span", { class: "hv-mono hv-break" }, handoff.targetPds), true),
          fact("state", badge(handoff.state, STATE_TONES[handoff.state] ?? "neutral")),
          fact("step", h("span", { class: "hv-mono" }, handoff.step)),
          fact("started", stacked(handoff.createdAt)),
          fact("started by", name(handoff.startedBy)),
          handoff.move?.heldAt && fact("held", stacked(handoff.move.heldAt)),
          handoff.switchedAt && fact("switched", stacked(handoff.switchedAt)),
          handoff.error && fact("error", h("span", { class: "hv-danger-text hv-break" }, handoff.error), true),
        ),
      ),
  );
}
