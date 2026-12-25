import { openDialog } from "@happyview/design-system/behaviors";
import type { InstanceDomain } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, emptyState, fact, frag, h, redraw, skeleton } from "../../dom/h";
import { failed, resource, staleNotice } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { focusToolbar } from "../toolbar";

/**
 * The domains the instance serves (GET /admin/domains). Where a hosting
 * platform runs the instance, only it can change them, so they're read-only.
 */
export function domainsPanel(panel: HTMLElement, root: HTMLElement, { api, basePath, extensions }: CoreInstance, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const add = panel.querySelector<HTMLButtonElement>("[data-action=add-domain]")!;
  const managed = panel.querySelector<HTMLElement>("[data-slot=managed]")!;
  const slot = panel.querySelector<HTMLElement>("[data-slot=domains]")!;
  const adding = $<HTMLDialogElement>("#si-add-domain");
  const origin = $<HTMLInputElement>("#si-origin");
  const promoting = $<HTMLDialogElement>("#si-promote");
  const removing = $<HTMLDialogElement>("#si-remove-domain");
  const writable = api.capabilities.domainWrites;
  const domains = resource(() => api.listDomains(), draw, signal, {
    basePath,
    key: "domains",
  });
  let promoteFor: InstanceDomain | null = null;
  let removeFor: InstanceDomain | null = null;

  managed.hidden = writable;
  if (!writable && extensions?.managedDomains) managed.append(" ", frag(extensions.managedDomains()));

  add.addEventListener("click", () => openDialog(adding), { signal });
  confirming(
    adding,
    async () => {
      await api.addDomain(origin.value.trim());
      domains.reload();
    },
    {},
    signal,
  );

  confirming(
    promoting,
    async () => {
      if (!promoteFor) return;
      await api.setPrimaryDomain(promoteFor.id);
      domains.reload();
    },
    {},
    signal,
  );
  const askPromote = (domain: InstanceDomain) => {
    promoteFor = domain;
    const loaded = domains.get();
    const primary = loaded.status === "ready" ? loaded.data.find((d) => d.primary) : undefined;
    promoting.querySelector(".hv-dialog-title")!.textContent = `Make ${domain.url} primary?`;
    promoting.querySelector("[data-slot=text]")!.textContent = primary ? `${primary.url} stops being the primary domain.` : "It becomes the primary domain.";
    openDialog(promoting);
  };

  confirming(
    removing,
    async () => {
      if (!removeFor) return;
      await api.removeDomain(removeFor.id);
      domains.reload();
    },
    { after: focusToolbar },
    signal,
  );
  const askRemove = (domain: InstanceDomain) => {
    removeFor = domain;
    removing.querySelector(".hv-dialog-title")!.textContent = `Remove ${domain.url}?`;
    openDialog(removing);
  };

  const row = (domain: InstanceDomain) =>
    h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h("h2", { class: "hv-row-title hv-mono" }, domain.url),
            h("span", { class: "hv-inline" }, domain.primary && badge("primary", "success")),
          ),
          h("dl", { class: "hv-facts" }, fact("added at", stacked(domain.createdAt))),
          h(
            "div",
            { class: "hv-row-foot" },
            writable &&
              !domain.primary && [
                button(
                  {
                    "aria-label": `Make ${domain.url} primary`,
                    "data-keep": `promote ${domain.id}`,
                    onclick: () => askPromote(domain),
                  },
                  "Make primary",
                ),
                button(
                  {
                    variant: "danger",
                    "aria-label": `Remove ${domain.url}`,
                    "data-keep": `remove ${domain.id}`,
                    onclick: () => askRemove(domain),
                  },
                  "Remove",
                ),
              ],
          ),
        ),
      ),
    );

  function draw() {
    const loaded = domains.get();
    add.hidden = !writable || loaded.status === "error";
    if (loaded.status === "loading") return redraw(slot, skeleton("Loading domains…", 2));
    if (loaded.status === "error") return redraw(slot, failed("the domains", loaded, domains.reload));
    redraw(slot, [
      staleNotice(loaded, domains.reload),
      loaded.data.length === 0 ? emptyState("No domains yet") : h("ul", { class: "hv-rows", "aria-label": "Instance domains" }, loaded.data.map(row)),
    ]);
  }
  draw();
}
