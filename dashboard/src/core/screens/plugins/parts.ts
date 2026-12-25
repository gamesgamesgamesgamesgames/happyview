import type { AdminApi } from "../../data/api";
import { actorFor } from "../../data/actors";
import { capabilitiesByRisk, capabilityHosts, releasesByChannel, type Capability, type CapabilityReport, type CataloguePlugin, type HostChange, type LexiconDisposal, type ShippedLexicon } from "../../data/plugins";
import { badge, timestamp } from "../../dom/bits";
import { button, fact, h, type Child } from "../../dom/h";
import { RISK_TONES } from "./rules";

export const notice = (text: Child, danger = false) => h("p", { class: danger ? "hv-notice hv-notice--danger" : "hv-notice", role: "note" }, text);

/** A plugin's capabilities, worst risk first, each with its risk and what it allows. */
export function capabilityList(report: CapabilityReport, { allowedHosts, empty = "It asks for no permissions beyond logging." }: { allowedHosts?: string[]; empty?: string } = {}): HTMLElement {
  const list = capabilitiesByRisk(report);
  if (list.length === 0) return h("p", { class: "hv-muted" }, empty);
  return h(
    "ul",
    { class: "hv-cap-list" },
    list.map((c: Capability) => {
      const hosts = allowedHosts ? capabilityHosts(c.name, allowedHosts) : null;
      return h(
        "li",
        { class: "hv-setting" },
        h(
          "span",
          { class: "hv-setting-text" },
          h("span", { class: "hv-setting-label hv-mono" }, c.name),
          h("span", { class: "hv-sub" }, c.description),
          hosts && h("span", { class: "hv-sub hv-mono hv-break" }, hosts),
          c.collections?.length ? h("span", { class: "hv-sub hv-mono hv-break" }, `Collections: ${c.collections.join(", ")}`) : null,
        ),
        badge(`${c.risk} risk`, RISK_TONES[c.risk] ?? "neutral"),
      );
    }),
    report.undeclared.length > 0 && h("li", { class: "hv-danger-text" }, `Uses without declaring: ${report.undeclared.join(", ")}`),
  );
}

const lexiconStatus = (l: ShippedLexicon): string | null => {
  if (l.status === "held_elsewhere") return "already on this instance";
  if (l.status === "owned") return l.indexes ? "installed and indexed" : "installed";
  return l.backfills ? "indexed and backfilled" : l.indexes ? "indexed" : null;
};

/** The lexicons a plugin ships, and what installing each does here. */
export function lexiconList(lexicons: readonly ShippedLexicon[], { title = "lexicons", level = 2 }: { title?: string; level?: 2 | 3 } = {}): HTMLElement | null {
  if (lexicons.length === 0) return null;
  return h(
    "section",
    { class: "hv-section", "aria-label": title },
    h(level === 3 ? "h3" : "h2", { class: "hv-section-title" }, title),
    h(
      "ul",
      { class: "hv-cap-list" },
      lexicons.map((l) => {
        const status = lexiconStatus(l);
        return h(
          "li",
          { class: "hv-setting" },
          h("span", { class: "hv-setting-text" }, h("span", { class: "hv-setting-label hv-mono" }, l.id), l.type && h("span", { class: "hv-sub" }, l.type)),
          status && badge(status, l.backfills ? "accent" : "neutral"),
        );
      }),
    ),
  );
}

let releaseLists = 0;

/**
 * A plugin's versions by channel (Trezy, Dec 3), newest first in each, as
 * plain facts rather than pills; `onInstall` puts an Install on each one
 * that can be installed. Inside a dialog's own section the headings are a
 * level lower (review, Dec 3).
 */
export function releases(
  project: Pick<CataloguePlugin, "channels" | "releases">,
  { installed, onInstall, level = 2 }: { installed?: string; onInstall?: (version: string) => void; level?: 2 | 3 } = {},
): HTMLElement {
  const base = `releases-${++releaseLists}`;
  const groups = releasesByChannel(project);
  if (groups.length === 0) return h("p", { class: "hv-muted" }, "No releases listed.");
  return h(
    "div",
    { class: "hv-stack" },
    groups.map((group) =>
      h(
        "section",
        { class: "hv-section", "aria-labelledby": `${base}-${group.channel}` },
        h(level === 3 ? "h3" : "h2", { id: `${base}-${group.channel}`, class: "hv-section-title" }, group.channel),
        h(
          "ul",
          { class: "hv-rows", "aria-label": `${group.channel} versions` },
          group.releases.map((r) => {
            const notes: string[] = [];
            if (r.version === installed) notes.push("installed");
            if (r.version === group.current) notes.push(`the ${group.channel} channel's version`);
            if (r.state !== "active") notes.push(r.state);
            if (!r.installable) notes.push("can't be installed");
            return h(
              "li",
              null,
              h(
                "article",
                { class: "hv-row" },
                h(
                  "div",
                  { class: "hv-row-main" },
                  h("div", { class: "hv-row-head" }, h(level === 3 ? "h4" : "h3", { class: "hv-row-title hv-mono" }, r.version)),
                  h(
                    "dl",
                    { class: "hv-facts" },
                    r.publishedAt && fact("released", timestamp(r.publishedAt)),
                    notes.length > 0 && fact("status", notes.join(", ")),
                    r.reason && fact("why", r.reason),
                  ),
                  // Markdown from a publisher, shown as text: nothing in it runs or links.
                  r.notes && h("p", { class: "hv-notes" }, r.notes),
                  onInstall &&
                    r.installable &&
                    r.version !== installed &&
                    h("div", { class: "hv-row-foot" }, button({ onclick: () => onInstall(r.version) }, `Install ${r.version}`)),
                ),
              ),
            );
          }),
        ),
      ),
    ),
  );
}

/** Installed from somewhere other than HappyProto's own publisher: check who before going on. */
export const thirdPartyWarning = (url = false) =>
  notice(
    url
      ? "This plugin comes straight from a URL, not from the registry. Install it only if you trust where it's hosted."
      : "This plugin isn't published by HappyProto. Check its publisher before installing it.",
    true,
  );

/**
 * Who published a plugin: its handle, when the DID document claims one that
 * resolves back to the same DID, and the DID itself, with whether it's the
 * official registry publisher. Checked both ways by the instance, never by
 * the browser (review, Dec 2).
 */
export function publisherIdentity(api: AdminApi, did: string, official: boolean, signal: AbortSignal): HTMLElement {
  const handle = h("span", { class: "hv-muted" }, "checking…");
  void actorFor(api, did).then(
    (actor) => {
      if (signal.aborted) return;
      if (actor.handle) handle.replaceWith(h("span", null, `@${actor.handle}`));
      else handle.textContent = "no verified handle";
    },
    () => !signal.aborted && (handle.textContent = "no verified handle"),
  );
  return h("span", { class: "hv-inline" }, handle, h("span", { class: "hv-mono hv-break" }, did), official ? badge("official", "accent") : badge("third party", "danger"));
}

/** What each lexicon starts as: kept where the viewer may keep one, else removed where they may remove one, else unchosen. */
export const firstDisposal = (may: Record<LexiconDisposal, boolean>): LexiconDisposal | undefined => (may.keep ? "keep" : may.remove ? "remove" : undefined);

/** Keep or Remove for each lexicon a removed plugin installed, written into `choices` as they change. */
export function lexiconChoices(
  lexicons: string[],
  choices: Partial<Record<string, LexiconDisposal>>,
  may: Record<LexiconDisposal, boolean>,
  intro = "It installed these lexicons. Keep each one as your own, or remove it with the records indexed under it.",
): HTMLElement {
  const choice = (lexicon: string, disposal: LexiconDisposal, label: string) =>
    h(
      "label",
      null,
      h("input", { type: "radio", name: `remove-${lexicon}`, checked: choices[lexicon] === disposal, disabled: !may[disposal], onchange: () => (choices[lexicon] = disposal) }),
      label,
    );
  return h(
    "div",
    { class: "hv-stack" },
    h("p", null, intro),
    lexicons.map((lexicon) => h("fieldset", { class: "hv-fieldset" }, h("legend", { class: "hv-mono" }, lexicon), h("div", { class: "hv-radios" }, choice(lexicon, "keep", "Keep"), choice(lexicon, "remove", "Remove")))),
    !may.keep && h("p", { class: "hv-sub" }, "Keeping a lexicon needs the lexicons:create permission."),
    !may.remove && h("p", { class: "hv-sub" }, "Removing a lexicon with its records needs the lexicons:delete, records:delete, and records:delete-collection permissions."),
  );
}

/** A consent's checkbox. */
export function consentBox(label: string, checked: boolean, onChange: (on: boolean) => void): HTMLLabelElement {
  return h(
    "label",
    { class: "hv-check" },
    h("input", { type: "checkbox", checked, onchange: (event: Event) => onChange((event.currentTarget as HTMLInputElement).checked) }),
    label,
  );
}

/** What a new version or manifest adds or changes, with the hosts it reaches, and the consent to it. */
export function permissionChange({
  added,
  hosts,
  lexicons = [],
  allowedHosts,
  consent,
  onConsent,
}: {
  added: Capability[];
  hosts: HostChange | null;
  lexicons?: readonly ShippedLexicon[];
  allowedHosts: string[];
  consent: boolean;
  onConsent: (on: boolean) => void;
}): DocumentFragment {
  const fragment = document.createDocumentFragment();
  if (added.length > 0) {
    fragment.append(
      h(
        "section",
        { class: "hv-section", "aria-label": "New permissions" },
        h("h3", { class: "hv-section-title" }, "new permissions"),
        capabilityList({ declared: added, requiredByImports: [], undeclared: [] }, { allowedHosts }),
      ),
    );
  }
  if (hosts) {
    const row = (label: string, list: string[]) =>
      list.length > 0 &&
      h("li", { class: "hv-setting" }, h("span", { class: "hv-setting-text" }, h("span", { class: "hv-setting-label" }, label), h("span", { class: "hv-sub hv-mono hv-break" }, list.join(", "))));
    fragment.append(
      h(
        "section",
        { class: "hv-section", "aria-label": "Changed hosts" },
        h("h3", { class: "hv-section-title" }, "network:request hosts"),
        h("ul", { class: "hv-cap-list" }, row("Adds", hosts.added), row("Drops", hosts.removed)),
      ),
    );
  }
  const shipped = lexiconList(lexicons, { title: "new lexicons", level: 3 });
  if (shipped) fragment.append(shipped);
  fragment.append(consentBox(added.length > 0 || lexicons.length > 0 ? "Allow these permissions" : "Allow these hosts", consent, onConsent));
  return fragment;
}
