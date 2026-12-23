import type { XrpcProxy } from "../../data/types";
import { h, redraw, skeleton } from "../../dom/h";
import { failed, resource } from "../../dom/resource";
import { saveBar } from "../../dom/saveBar";
import { plural } from "../../format";
import type { CoreInstance } from "../../shell/instance";
import { viewing } from "../../shell/viewer";
import { listField } from "../../ui/listField";
import { itemsOf, rowsOf } from "../../ui/listRows";
import { proxyPatternProblem, proxyToSave } from "./rules";

/**
 * Which unknown XRPC methods the instance forwards, and where
 * (GET/PUT /admin/settings/xrpc-proxy): the mode, the routing, and the
 * patterns an allowlist or blocklist uses. Saving is a PUT, so it waits on
 * the release that allows one.
 */
export function proxyPanel(panel: HTMLElement, root: HTMLElement, instance: CoreInstance, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const within = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const stateSlot = within<HTMLElement>("[data-slot=state]");
  const form = within<HTMLElement>("[data-slot=form]");
  const dropped = within<HTMLElement>("[data-slot=dropped]");
  const editable = api.capabilities.patchRequests && viewing(instance).holds("settings:manage");
  const proxy = resource(() => api.getXrpcProxy(), draw, signal, { basePath, key: "xrpc-proxy" });

  let baseline: XrpcProxy | null = null;
  let filled = "";
  let busy = false;
  let saved = false;
  let error: string | undefined;

  const chosen = (name: string) => form.querySelector<HTMLInputElement>(`input[name=${name}]:checked`)?.value;
  const mode = () => chosen("proxy-mode") as XrpcProxy["mode"];
  const routing = () => chosen("proxy-routing") as XrpcProxy["routing"];
  const listed = () => mode() === "allowlist" || mode() === "blocklist";
  // HappyView checks only patterns being added; stored ones are kept as they are.
  const isNew = (pattern: string) => !baseline?.nsids.includes(pattern.trim());

  const patterns = listField({
    label: "patterns",
    help: [h("span", { class: "hv-mono" }, "com.example.*"), " matches every NSID under it. Paste a list to add several."],
    itemLabel: (i) => `Pattern ${i + 1}`,
    placeholder: "com.example.feed.*",
    problem: (value) => (isNew(value) ? proxyPatternProblem(value) : null),
    split: { newlines: true, commas: true, spaces: true },
    onChange: () => edited(),
  });
  patterns.element.disabled = !editable;
  within("[data-slot=patterns]").append(patterns.element);
  for (const set of form.querySelectorAll<HTMLFieldSetElement>("[data-slot=choices]")) set.disabled = !editable;
  within<HTMLElement>("[data-slot=old]").hidden = editable;

  const fill = (data: XrpcProxy) => {
    for (const radio of form.querySelectorAll<HTMLInputElement>("input[type=radio]"))
      radio.checked = radio.value === (radio.name === "proxy-mode" ? data.mode : data.routing);
    patterns.set(rowsOf(data.nsids));
  };
  const dirty = () => {
    if (!baseline) return false;
    return (
      mode() !== baseline.mode || routing() !== baseline.routing || (listed() && JSON.stringify(itemsOf(patterns.get())) !== JSON.stringify(baseline.nsids))
    );
  };

  const discard = () => {
    if (baseline) fill(baseline);
    edited();
  };
  const save = async () => {
    if (!baseline || busy) return;
    busy = true;
    saved = false;
    error = undefined;
    sync();
    try {
      const next = proxyToSave({ mode: mode(), nsids: itemsOf(patterns.get()), routing: routing() }, baseline);
      await api.setXrpcProxy(next);
      baseline = next;
      saved = true;
      proxy.reload();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : "The settings weren't saved.";
    } finally {
      busy = false;
      sync();
    }
  };
  const bar = editable
    ? saveBar(
        within("[data-slot=save-bar]"),
        { label: "Save proxy settings", dialog: root.querySelector<HTMLDialogElement>("#api-proxy-unsaved")!, onDiscard: discard, onSave: () => void save() },
        signal,
      )
    : null;

  function edited(): void {
    saved = false;
    error = undefined;
    sync();
  }
  form.addEventListener("input", (event) => (event.target as HTMLInputElement).type === "radio" && edited(), { signal });

  function sync(): void {
    if (!baseline) return;
    patterns.element.hidden = !listed();
    dropped.hidden = listed() || baseline.nsids.length === 0 || mode() === baseline.mode;
    dropped.textContent = `HappyView drops the ${plural(baseline.nsids.length, "stored pattern")} when it saves this mode.`;
    const problems = listed() ? itemsOf(patterns.get()).filter(isNew).map(proxyPatternProblem).filter(Boolean) : [];
    bar?.({ dirty: dirty(), saving: busy, saved, error, saveDisabled: problems.length > 0 });
  }

  function draw(): void {
    const state = proxy.get();
    redraw(
      stateSlot,
      state.status === "loading" ? skeleton("Loading the proxy…", 2) : state.status === "error" ? failed("the proxy", state, proxy.reload) : null,
    );
    form.hidden = state.status !== "ready";
    if (state.status !== "ready") return;
    const shape = JSON.stringify(state.data);
    if (shape !== filled) {
      filled = shape;
      baseline = state.data;
      fill(state.data);
    }
    sync();
  }
  draw();
}
