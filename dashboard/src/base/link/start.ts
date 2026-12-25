import { onPage } from "../../core/dom/lifecycle";
import { ariaDisabled, button, h, redraw, type Child } from "../../core/dom/h";
import { safeUrl } from "../../core/safeUrl";
import { loadInstanceUrl } from "../config";
import { permissions, readInvite, startUrl, type InviteInfo } from "./invite";

const heading = (title: Child, purpose?: Child) =>
  h("div", null, h("h1", { class: "hv-gate-title" }, title), purpose ? h("p", { class: "hv-gate-purpose" }, purpose) : null);

export function deadLink(): Child {
  return heading(
    "This link is no longer usable",
    "It may have expired, already been used, or been revoked. Ask whoever sent it to you for a new one. Retrying this one won't help.",
  );
}

export function unreachable(retry: () => void): Child {
  return [
    h("div", { role: "alert" }, heading("Couldn't load this link", "Something went wrong reaching the server. Check your connection and try again.")),
    button({ onclick: retry }, "Try again"),
  ];
}

/** What the invite asks for and the account it's for, then Continue to the account's own PDS. */
export function inviteForm(info: InviteInfo, go: (handle: string) => void): Child {
  const { groups, capabilities, basic } = permissions(info.scopes);
  const logo = info.logoUrl ? safeUrl(info.logoUrl) : null;
  const handle = info.pinnedIdentifier
    ? null
    : h("input", {
        id: "link-handle",
        name: "handle",
        placeholder: "you.bsky.social",
        autocomplete: "off",
        autocapitalize: "none",
        spellcheck: "false",
        inputmode: "url",
      });
  const chosen = () => info.pinnedIdentifier ?? handle!.value.trim().replace(/^@/, "");
  const proceed = button({ variant: "primary", type: "submit" }, "Continue");
  const sync = () => ariaDisabled(proceed, !chosen());
  handle?.addEventListener("input", sync);
  sync();
  const form = h(
    "form",
    {
      class: "hv-gate-form",
      novalidate: true,
      onsubmit: (event: Event) => {
        event.preventDefault();
        if (chosen()) go(chosen());
      },
    },
    info.pinnedIdentifier
      ? [
          h("span", { class: "hv-gate-label" }, "Account"),
          h("p", { class: "hv-link-account" }, info.pinnedIdentifier),
          h("p", { class: "hv-gate-consent" }, "This link is only valid for this account."),
        ]
      : [
          h("label", { class: "hv-gate-label", for: "link-handle" }, "Your handle"),
          h("div", { class: "hv-gate-field" }, h("span", { class: "hv-gate-affix", "aria-hidden": "true" }, "@"), handle),
        ],
    info.expiresAt && h("p", { class: "hv-gate-consent" }, `This link expires ${new Date(info.expiresAt).toLocaleString()}.`),
    h("p", { class: "hv-gate-consent" }, `Continuing takes you to your own PDS to approve this. ${info.appName} never sees your password.`),
    proceed,
  );
  return [
    h(
      "div",
      null,
      logo && h("div", { class: "hv-gate-logo" }, h("img", { class: "hv-link-logo", src: logo, alt: "", width: "40", height: "40" })),
      h("h1", { class: "hv-gate-title" }, info.appName),
      h("p", { class: "hv-gate-purpose" }, "is asking for access to your ATProto repo."),
    ),
    info.reason && h("section", { class: "hv-link-part", "aria-labelledby": "link-reason" }, h("h2", { id: "link-reason", class: "hv-gate-label" }, "Reason"), h("p", { class: "hv-link-reason" }, info.reason)),
    h(
      "section",
      { class: "hv-link-part", "aria-labelledby": "link-grants" },
      h("h2", { id: "link-grants", class: "hv-gate-label" }, `What this will let ${info.appName} do`),
      groups.length === 0
        ? h("p", null, "No specific record or file access was requested.")
        : h(
            "ul",
            { class: "hv-link-grants" },
            groups.map((group) =>
              h("li", null, h("span", null, group.heading), group.targets.length > 0 && h("ul", { class: "hv-link-targets" }, group.targets.map((target) => h("li", null, target)))),
            ),
          ),
      basic && h("p", { class: "hv-gate-consent" }, "Basic account access is also included. It only identifies which account is linked, and isn't a separate permission."),
      capabilities.length > 0 &&
        h("details", { class: "hv-link-raw" }, h("summary", null, "Show raw scope strings"), h("ul", null, capabilities.map((c) => h("li", null, c.raw)))),
    ),
    form,
  ];
}

onPage((signal) => {
  const column = document.querySelector<HTMLElement>("[data-link=start] .hv-gate-column");
  if (!column) return;
  const token = new URLSearchParams(window.location.search).get("token") ?? "";
  if (!token) return redraw(column, deadLink());
  const load = () => {
    redraw(column, h("p", { role: "status", class: "hv-gate-purpose" }, "Loading…"));
    void loadInstanceUrl().then((instanceUrl) =>
      readInvite(instanceUrl, token, signal).then(
        (info) => {
          if (signal.aborted) return;
          redraw(column, info.valid ? inviteForm(info, (handle) => window.location.assign(startUrl(instanceUrl, token, handle))) : deadLink());
        },
        () => !signal.aborted && redraw(column, unreachable(load)),
      ),
    );
  };
  load();
});
