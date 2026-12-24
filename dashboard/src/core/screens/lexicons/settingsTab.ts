import { openDialog } from "@happyview/design-system/behaviors";
import { nsidAuthority } from "../../data/nsid";
import { isLocked, type LexiconDetail, type ServiceAccess, type ServiceEntry } from "../../data/types";
import { badge, cloneFrom, settingRow, stackedTable } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { switchRow } from "../../dom/controls";
import { copyButton } from "../../dom/copy";
import { button, frag, h, loading, redraw, type Child } from "../../dom/h";
import { pending, resource } from "../../dom/resource";
import { formatTimestamp } from "../../format";
import type { CoreInstance } from "../../shell/instance";
import { viewing } from "../../shell/viewer";
import type { LexiconDrafts } from "./drafts";
import { muted, publishCell } from "./parts";
import { fixedReason } from "./rules";

const ACCESS: Record<ServiceAccess, string> = {
  all: "Routes every lexicon",
  specific: "Routes the lexicons bound to it",
  unknown: "Access unknown",
};

const section = (id: string, title: string, ...children: Child[]) =>
  h("section", { class: "hv-section", "aria-labelledby": id }, h("h2", { id, class: "hv-section-title" }, title), ...children);

/** A read-only settings row (Figma 90:15156): label left, value right, with a host's hint and a note under it. */
function settingFact(label: string, value: Child, sub?: string, hint?: Child): HTMLDivElement {
  const row = settingRow(label, [frag(value)], sub ? [sub] : undefined);
  if (hint) row.querySelector(".hv-setting-value > span")!.after(h("span", { class: "hv-sub" }, hint));
  return row;
}

function resolution(found: NonNullable<LexiconDetail["resolution"]>, copy: HTMLTemplateElement, recheck: HTMLButtonElement | null): Child {
  const covers = found.covers !== undefined && found.covers > 1 && h("span", { class: "hv-sub" }, `It covers all ${found.covers} lexicons under ${found.name.replace(/^_lexicon\./, "")} here.`);
  if (found.expected === null) return [h("span", null, "DNS record"), h("span", { class: "hv-sub" }, `${found.name} · ${found.found ?? "not set"}`), covers, recheck];
  const matches = found.found === found.expected;
  return [
    h(
      "span",
      { class: "hv-inline" },
      "DNS record",
      found.error
        ? badge("lookup failed", "danger")
        : matches
          ? badge("resolves", "success")
          : found.found
            ? badge("names another DID", "danger")
            : badge("missing", "warning"),
    ),
    h("span", { class: "hv-sub" }, found.name),
    !matches && h("span", { class: "hv-sub hv-inline" }, `set it to ${found.expected}`, copyButton(copy, found.expected, "Copy record value")),
    found.error && h("span", { class: "hv-sub hv-danger-text" }, found.error),
    covers,
    recheck,
  ];
}

/** The last publish, and the last attempt when it failed. */
function lastPublishCell(publication: LexiconDetail["publication"]): Child {
  const failed = publication?.lastError;
  return [
    publishCell(publication),
    failed &&
      h(
        "span",
        { class: "hv-sub hv-danger-text" },
        failed.at ? ["The last attempt, ", h("time", { datetime: failed.at }, formatTimestamp(failed.at)), `, failed: ${failed.message}`] : `The last attempt failed: ${failed.message}`,
      ),
  ];
}

/**
 * Publishing, or the lexicon's own settings (Figma 11:524 record, 157:16492
 * query/procedure): full-width rows in sections, each a label left and its
 * control or value right. Changes go in the page's draft, which one Save
 * sends, so they survive switching tabs.
 */
export function settingsTab(
  panel: HTMLElement,
  root: HTMLElement,
  instance: CoreInstance,
  drafts: LexiconDrafts,
  lexicon: () => LexiconDetail,
  part: "publishing" | "lexicon",
  signal: AbortSignal,
): void {
  const { api, extensions } = instance;
  const viewer = viewing(instance);
  const first = lexicon();
  const copy = root.querySelector<HTMLTemplateElement>("template[data-copy]")!;
  const isXrpc = first.type === "query" || first.type === "procedure";
  const publishes = part === "publishing" && first.source !== "network";
  const own = part === "lexicon";
  // Indexing changes for every lexicon, network ones too, unless the instance locks it; token cost and rate limiting ride on an upload.
  const fixed = first.source === "network" || isLocked(first);
  const changes = viewer.holds("lexicons:create");
  const { settings } = drafts;

  const auto = h("div", { class: "hv-slot" });
  const destination = h("div", { class: "hv-slot" });
  const lastPublish = h("span", { class: "hv-setting-value" });
  const resolved = h("span", { class: "hv-setting-value" });
  let checked: LexiconDetail["resolution"];
  let checking = false;
  const recheck = () => {
    const press = button(
      {
        size: "sm",
        variant: "ghost",
        "data-keep": "lexicon-dns-recheck",
        onclick: async () => {
          checking = true;
          sync();
          try {
            checked = await api.checkLexiconDns(first.nsid);
          } catch (cause) {
            checked = { ...(checked ?? lexicon().resolution ?? { name: `_lexicon.${nsidAuthority(first.nsid)}`, expected: null, found: null }), error: cause instanceof Error ? cause.message : "The lookup failed." };
          } finally {
            checking = false;
            sync();
          }
        },
      },
      "Check again",
    );
    if (checking) loading(press, true);
    return press;
  };
  const indexing = h("div", { class: "hv-slot" });
  const limiting = h("div", { class: "hv-slot" });
  const tokenError = h("p", { id: "lexicon-token-error", class: "hv-field-error" });
  const token = h("input", {
    id: "lexicon-token",
    class: "hv-input hv-input--compact",
    inputmode: "numeric",
    placeholder: "default",
    oninput: () => settings.edit((d) => ({ ...d, tokenCost: token.value })),
  });

  panel.replaceChildren(
    frag(
      own && fixed && (first.type === "record" || isXrpc) && h("p", { class: "hv-editor-readonly" }, fixedReason(first)),
      own && !fixed && !changes && h("p", { class: "hv-editor-readonly" }, "Changing these needs the lexicons:create permission."),
      own && first.source === "project" && !isLocked(first) && first.path && h("p", { class: "hv-sub" }, "Saved into ", h("span", { class: "hv-mono" }, first.path), "."),
      publishes &&
        section(
          "publishing-heading",
          "publishing",
          auto,
          destination,
          h("div", { class: "hv-setting hv-setting--top" }, h("span", { class: "hv-setting-label hv-mono" }, "Last publish"), lastPublish),
          h("div", { class: "hv-setting hv-setting--top" }, h("span", { class: "hv-setting-label hv-mono" }, "Resolution"), resolved),
        ),
      own && first.type === "record" && section("indexing-heading", "indexing", indexing),
      own &&
        isXrpc &&
        section(
          "rate-heading",
          "rate limiting",
          limiting,
          h(
            "div",
            { class: "hv-setting" },
            h(
              "div",
              { class: "hv-setting-text" },
              h("label", { for: "lexicon-token", class: "hv-setting-label" }, "Token cost"),
              h("p", { id: "lexicon-token-helper", class: "hv-sub" }, `Default: ${first.settings.defaultTokenCost}. Set to 0 for unlimited requests.`),
              tokenError,
            ),
            token,
          ),
        ),
      // Its services are the instance's settings: reading them needs settings:manage.
      own && isXrpc && viewer.holds("settings:manage") && services(root, api, first.nsid, signal),
    ),
  );

  const sync = () => {
    const now = lexicon();
    const draft = settings.draft();
    if (publishes) {
      redraw(
        auto,
        draft.autoPublish === null
          ? settingFact("Automatic publishing", "No publishing rule matches this lexicon")
          : api.capabilities.ruleEdits && viewer.holds("lexicons:publish")
            ? switchRow({
                label: "Publish automatically",
                description: now.publication?.rulePattern ? `Applies to every lexicon under ${now.publication.rulePattern}` : undefined,
                checked: draft.autoPublish,
                keep: "lexicon-auto-publish",
                onChange: (autoPublish) => settings.edit((d) => ({ ...d, autoPublish })),
              })
            : settingFact(
                "Automatic publishing",
                now.settings.autoPublish ? "On" : "Off",
                api.capabilities.ruleEdits ? "Changing this needs the lexicons:publish permission" : "Changing this needs a newer HappyView release",
              ),
      );
      const to = now.publication?.destination;
      const moved = now.publication?.status === "moved" && now.publication.publishedTo;
      const unavailable = now.publication?.status === "target_unavailable" && now.publication.unavailableReason;
      redraw(
        destination,
        settingFact(
          "Destination",
          to ? (to.handle ? `@${to.handle}` : to.did) : now.publication?.status === "target_unavailable" ? "Unavailable" : "None",
          now.publication?.rulePattern ? `Handled by the ${now.publication.rulePattern} rule` : undefined,
          moved ? `Its record is still in ${moved}. Republish to move it.` : unavailable || extensions?.destinationHint?.(now),
        ),
      );
      redraw(lastPublish, lastPublishCell(now.publication));
      const found = checked ?? now.resolution;
      redraw(resolved, found ? resolution(found, copy, recheck()) : [muted("Not checked"), recheck()]);
    }
    if (own && now.type === "record") {
      redraw(
        indexing,
        switchRow({
          label: "Index records from the network",
          description: draft.indexed === false && now.settings.indexed !== false ? "New records stop arriving. Records already indexed stay." : undefined,
          checked: draft.indexed ?? true,
          disabled: isLocked(now) || !changes,
          keep: "lexicon-indexed",
          onChange: (indexed) => settings.edit((d) => ({ ...d, indexed })),
        }),
      );
    }
    if (own && isXrpc) {
      redraw(
        limiting,
        api.capabilities.rateLimitToggle
          ? switchRow({
              label: "Enable rate limiting",
              checked: draft.rateLimited ?? true,
              disabled: fixed || !changes,
              keep: "lexicon-rate-limited",
              onChange: (rateLimited) => settings.edit((d) => ({ ...d, rateLimited })),
            })
          : settingFact("Enable rate limiting", "On", "Changing this needs a newer HappyView release"),
      );
      const invalid = settings.invalid();
      tokenError.textContent = invalid ?? "";
      tokenError.hidden = !invalid;
      if (token.value !== draft.tokenCost) token.value = draft.tokenCost;
      token.disabled = fixed || !changes || draft.rateLimited === false;
      if (invalid) token.setAttribute("aria-invalid", "true");
      else token.removeAttribute("aria-invalid");
      token.setAttribute("aria-describedby", invalid ? "lexicon-token-error lexicon-token-helper" : "lexicon-token-helper");
    }
  };
  drafts.listen(sync, signal);
  sync();
}

/**
 * The DID-document services this endpoint is reachable through. Removing
 * one unbinds the lexicon from it, as the admin API does; the service
 * itself stays in the DID document, which the dialog says.
 */
function services(root: HTMLElement, api: CoreInstance["api"], nsid: string, signal: AbortSignal): HTMLElement {
  const trash = root.querySelector<HTMLTemplateElement>("template[data-icon=trash]")!;
  const removing = root.querySelector<HTMLDialogElement>("#lexicon-service-remove")!;
  const heading = h("h2", { id: "services-heading", class: "hv-section-title", tabindex: "-1" }, "services");
  const slot = h("div", { class: "hv-slot" });
  let chosen: ServiceEntry | null = null;
  const list = resource(() => api.listLexiconServices(nsid), draw, signal);
  removing.querySelector("[data-slot=nsid]")!.textContent = nsid;
  confirming(
    removing,
    async () => {
      if (!chosen) return;
      await api.removeLexiconFromService(nsid, chosen.id);
      list.reload();
    },
    { after: () => heading },
    signal,
  );

  const row = (service: ServiceEntry) => {
    const access = ACCESS[service.access] ?? ACCESS.unknown;
    const label = `Remove ${service.fragment} from this lexicon`;
    return h(
      "tr",
      null,
      h("th", { scope: "row", class: "hv-mono" }, service.fragment),
      h("td", null, service.type),
      h(
        "td",
        null,
        h("span", { title: access }, badge(service.access === "all" ? "All" : service.access === "specific" ? "Specific" : "Unknown")),
        h("span", { class: "hv-visually-hidden" }, `: ${access}`),
      ),
      h(
        "td",
        { class: "hv-actions-cell" },
        // A service that routes every lexicon has no binding to remove.
        service.access === "specific" &&
          h(
            "button",
            {
              type: "button",
              class: "hv-icon-button hv-icon-button--danger",
              "aria-label": label,
              "data-tooltip": label,
              "data-keep": `service-remove-${service.id}`,
              onclick: (event) => {
                chosen = service;
                removing.querySelector(".hv-dialog-title")!.textContent = `Remove ${service.fragment} from this lexicon?`;
                removing.querySelector("[data-slot=fragment]")!.textContent = service.fragment;
                openDialog(removing, event.currentTarget as HTMLElement);
              },
            },
            cloneFrom(trash),
          ),
      ),
    );
  };

  function draw(): void {
    const loaded = list.get();
    redraw(
      slot,
      pending(loaded, "services", list.reload, 2) ??
        (loaded.status === "ready" &&
          (loaded.data.length === 0
            ? h("p", { class: "hv-editor-readonly" }, "Not routed through any service in the DID document.")
            : h(
                "div",
                { class: "hv-table-wrap" },
                stackedTable(h(
                  "table",
                  { class: "hv-table" },
                  h(
                    "thead",
                    null,
                    h(
                      "tr",
                      null,
                      h("th", { scope: "col" }, "fragment id"),
                      h("th", { scope: "col" }, "type"),
                      h("th", { scope: "col" }, "xrpc access"),
                      h("th", { scope: "col" }, h("span", { class: "hv-visually-hidden" }, "Actions")),
                    ),
                  ),
                  h("tbody", null, loaded.data.map(row)),
                )),
              ))),
    );
  }
  draw();
  return h("section", { class: "hv-section", "aria-labelledby": "services-heading" }, heading, slot);
}
