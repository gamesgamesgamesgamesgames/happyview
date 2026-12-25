import { openDialog } from "@happyview/design-system/behaviors";
import type { ServiceEntry } from "../../data/types";
import { confirming } from "../../dom/confirm";
import { h, redraw, skeleton } from "../../dom/h";
import { failed, resource, type Resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { accessChanges } from "./rules";

type Access = "all" | "specific";

/**
 * A service entry's XRPC access (Trezy, Dec 3: the control HappyView's own
 * Service Identity page has): every XRPC the instance serves, or only the
 * lexicons chosen here. Returns the opener.
 */
export function accessSheet(root: HTMLElement, { api }: CoreInstance, saved: () => void, signal: AbortSignal): (entry: ServiceEntry) => void {
  const dialog = root.querySelector<HTMLDialogElement>("#si-access")!;
  const $ = <E extends Element>(selector: string) => dialog.querySelector<E>(selector)!;
  const radios = [...dialog.querySelectorAll<HTMLInputElement>("input[name=entry-access]")];
  const state = $<HTMLElement>("[data-slot=state]");
  const chooser = $<HTMLElement>("[data-slot=chooser]");
  const chosenCount = $<HTMLElement>("[data-slot=chosen]");
  const matches = $<HTMLElement>("[data-slot=matches]");
  const closes = $<HTMLElement>("[data-slot=closes]");
  const list = $<HTMLElement>("[data-slot=list]");
  const search = $<HTMLInputElement>("[data-hv-search] input");
  let entry: ServiceEntry | null = null;
  let access: Access = "all";
  let chosen = new Set<string>();
  let seeded = false;
  let run: AbortController | null = null;
  let bound: Resource<string[]> | null = null;
  let lexicons: Resource<{ nsid: string; type: string }[]> | null = null;

  const savedAccess = (): Access => (entry?.access === "specific" ? "specific" : "all");
  const loadedBound = () => {
    const loaded = bound?.get();
    return loaded?.status === "ready" ? loaded.data : null;
  };
  const changes = () => {
    const loaded = loadedBound();
    if (loaded) return accessChanges({ access: savedAccess(), bound: loaded }, { access, bound: chosen });
    // Every XRPC needs no list: a mode-only change saves even if the bindings didn't load.
    return access === "all" && savedAccess() !== "all" ? { access: "all" as const, add: [], remove: [] } : null;
  };
  const dirty = () => {
    const c = changes();
    return Boolean(c && (c.access || c.add.length || c.remove.length));
  };

  const names = () => {
    const all = lexicons?.get();
    const served =
      all?.status === "ready" ? all.data.filter((l) => l.type === "query" || l.type === "procedure" || l.type === "subscription").map((l) => l.nsid) : [];
    // Bound lexicons the instance no longer lists still show, so they can be taken off.
    const every = [...new Set([...served, ...(loadedBound() ?? [])])].sort();
    const q = search.value.trim().toLowerCase();
    return q ? every.filter((n) => n.toLowerCase().includes(q)) : every;
  };

  const retry = () => {
    bound?.reload();
    lexicons?.reload();
  };

  function draw() {
    for (const radio of radios) radio.checked = radio.id === `entry-access-${access}`;
    const b = bound?.get();
    const l = lexicons?.get();
    const specific = access === "specific";
    if (!specific || !b || !l) {
      chooser.hidden = true;
      redraw(state, null);
    } else if (b.status === "error" || l.status === "error") {
      chooser.hidden = true;
      const failure = b.status === "error" ? b : l.status === "error" ? l : null;
      redraw(state, failure && failed("the lexicons for this service", failure, retry));
    } else if (b.status !== "ready" || l.status !== "ready") {
      chooser.hidden = true;
      redraw(state, skeleton("Loading lexicons…", 3));
    } else {
      redraw(state, null);
      chooser.hidden = false;
      const shown = names();
      const q = search.value.trim();
      chosenCount.textContent = `${chosen.size} chosen`;
      matches.textContent = q ? `${shown.length} ${shown.length === 1 ? "match" : "matches"}` : "";
      closes.hidden = chosen.size !== 0;
      redraw(
        list,
        shown.length === 0
          ? h("p", { class: "hv-muted" }, q ? `No lexicon matches "${search.value}".` : "The instance serves no queries, procedures or subscriptions yet.")
          : h(
              "ul",
              { class: "hv-check-list" },
              shown.map((nsid) =>
                h(
                  "li",
                  null,
                  h(
                    "label",
                    { class: "hv-check" },
                    h("input", {
                      type: "checkbox",
                      checked: chosen.has(nsid),
                      "data-keep": `xrpc ${nsid}`,
                      oninput: (event: Event) => {
                        const next = new Set(chosen);
                        if ((event.target as HTMLInputElement).checked) next.add(nsid);
                        else next.delete(nsid);
                        chosen = next;
                        draw();
                      },
                    }),
                    h("span", { class: "hv-mono" }, nsid),
                  ),
                ),
              ),
            ),
      );
    }
  }

  for (const radio of radios) {
    radio.addEventListener(
      "input",
      () => {
        access = radio.id === "entry-access-specific" ? "specific" : "all";
        draw();
      },
      { signal },
    );
  }
  search.addEventListener("input", draw, { signal });
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      run?.abort();
      run = null;
      bound = lexicons = null;
      entry = null;
    },
    { signal },
  );

  confirming(
    dialog,
    async () => {
      const c = changes();
      if (!entry || !c) return;
      // The bindings land while the mode is still what it was, then the mode switches (review, Dec 3):
      // going to specific, callers aren't cut off by a half-written list.
      if (c.add.length || c.remove.length) await api.bindServiceEntryXrpcs(entry.id, c.add, c.remove);
      if (c.access) await api.setServiceEntryAccess(entry.id, c.access);
      saved();
    },
    { ready: dirty },
    signal,
  );

  return (next) => {
    entry = next;
    access = savedAccess();
    chosen = new Set();
    seeded = false;
    search.value = "";
    run?.abort();
    run = new AbortController();
    const own = run;
    signal.addEventListener("abort", () => own.abort(), { once: true });
    dialog.querySelector(".hv-dialog-title")!.textContent = `XRPC access for ${next.fragment}`;
    bound = resource(
      () => api.serviceEntryXrpcs(next.id),
      () => {
        const loaded = loadedBound();
        if (loaded && !seeded) {
          chosen = new Set(loaded);
          seeded = true;
        }
        draw();
        dialog.dispatchEvent(new Event("input"));
      },
      own.signal,
    );
    // Read only while the sheet's open (review, Dec 3).
    lexicons = resource(() => api.listLexicons(), draw, own.signal);
    draw();
    openDialog(dialog);
  };
}
