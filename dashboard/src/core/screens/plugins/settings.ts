import { icon } from "@happyview/design-system/behaviors";
import type { AdminApi } from "../../data/api";
import type { InstalledPlugin } from "../../data/plugins";
import { badge } from "../../dom/bits";
import { ariaDisabled, button, h, loading, redraw, skeleton } from "../../dom/h";
import { failed, resource } from "../../dom/resource";
import { itemsOf, rowsOf } from "../../ui/listRows";
import { listField } from "../../ui/listField";
import { toast } from "../../ui/toasts";
import { MASK, secretsBody } from "./rules";

/** A secret's field: masked until shown, and never offered to a password manager. */
function secretField({ id, label, placeholder, helper, disabled, value, onInput }: { id: string; label: string; placeholder: string; helper?: string | null; disabled: boolean; value: string; onInput: (value: string, input: HTMLInputElement) => void }) {
  const field = h("div", { class: "hv-field hv-field--masked" });
  const input = h("input", {
    id,
    class: "hv-input",
    placeholder,
    disabled,
    autocomplete: "off",
    spellcheck: "false",
    "data-1p-ignore": "",
    "data-lpignore": "true",
    "data-bwignore": "",
    "data-form-type": "other",
    "aria-describedby": helper ? `${id}-helper` : undefined,
    "data-keep": id,
    oninput: () => onInput(input.value, input),
  });
  input.value = value;
  const toggle = h("button", { type: "button", class: "hv-icon-button hv-icon-button--ghost", "aria-pressed": "false", "data-keep": `${id}-show` });
  const show = (shown: boolean) => {
    field.classList.toggle("hv-field--masked", !shown);
    toggle.setAttribute("aria-pressed", String(shown));
    const name = shown ? `Hide ${label}` : `Show ${label}`;
    toggle.setAttribute("aria-label", name);
    toggle.dataset.tooltip = name;
    toggle.replaceChildren(icon({ grid: 24, name: shown ? "eye-off" : "eye" }));
  };
  toggle.addEventListener("click", () => show(toggle.getAttribute("aria-pressed") !== "true"));
  show(false);
  field.append(h("label", { for: id, class: "hv-field-label" }, label), input);
  if (helper) field.append(h("p", { id: `${id}-helper`, class: "hv-field-helper" }, helper));
  return h("div", { class: "hv-secret-field" }, field, toggle);
}

/**
 * A plugin's secrets and, when it declares network:request:defined, the
 * hosts it may reach. Secrets come back masked; a field that wasn't touched
 * sends the mask back, which keeps its stored value, and Clear sends "",
 * which removes it. The hosts are the instance's list (GET allowed-hosts),
 * not the manifest's. Both saves are PUTs.
 */
export function pluginSettings(slot: HTMLElement, api: AdminApi, plugin: InstalledPlugin, changes: boolean, onSaved: () => void, signal: AbortSignal): void {
  const editable = api.capabilities.patchRequests && changes;
  const declaresHosts = plugin.capabilities.declared.some((c) => c.name === "network:request:defined");
  if (plugin.requiredSecrets.length === 0 && !declaresHosts) return redraw(slot, h("p", { class: "hv-muted" }, "Nothing to set."));
  const secrets = resource(() => (plugin.requiredSecrets.length ? api.getPluginSecrets(plugin.id) : Promise.resolve({} as Record<string, string>)), draw, signal);
  const stored = resource(() => (declaresHosts ? api.getPluginAllowedHosts(plugin.id) : Promise.resolve([] as string[])), draw, signal);
  // Only what the operator changed: everything else goes back as it came.
  let edits: Record<string, string> = {};
  // The rows as typed, kept whole so clearing one doesn't shift the next into it (#88 re-review); items only on save.
  let hosts: string[] | null = null;
  let busy: "secrets" | "hosts" | null = null;

  const secretsSlot = h("div", { class: "hv-slot" });
  const hostsSlot = h("div", { class: "hv-slot" });
  const saveSecrets = button({ variant: "primary" }, "Save secrets");
  const saveHosts = button({ variant: "primary" }, "Save hosts");
  const hostList = listField({
    label: "hosts",
    help: "A leading *. allows subdomains. Paste a list to add several.",
    itemLabel: (i) => `Host ${i + 1}`,
    placeholder: "api.example.com",
    split: { newlines: true, commas: true, spaces: true },
    onChange: (rows) => {
      hosts = rows;
      sync();
    },
  });
  hostList.element.disabled = !editable;

  const save = async (what: "secrets" | "hosts", work: () => Promise<void>, done: () => void) => {
    busy = what;
    sync();
    try {
      await work();
      if (signal.aborted) return;
      toast("Saved.");
      done();
      onSaved();
    } catch (cause) {
      if (!signal.aborted) toast(cause instanceof Error ? cause.message : "It wasn't saved.", "error");
    } finally {
      busy = null;
      if (!signal.aborted) sync();
    }
  };

  saveSecrets.addEventListener(
    "click",
    () => {
      const read = secrets.get();
      if (saveSecrets.getAttribute("aria-disabled") === "true" || read.status !== "ready") return;
      // An untouched field sends back what came (the mask keeps a stored value).
      void save(
        "secrets",
        () => api.setPluginSecrets(plugin.id, secretsBody(plugin.requiredSecrets, read.data, edits)),
        () => {
          edits = {};
          secrets.reload();
        },
      );
    },
    { signal },
  );
  saveHosts.addEventListener(
    "click",
    () => {
      if (saveHosts.getAttribute("aria-disabled") === "true") return;
      void save(
        "hosts",
        () => api.setPluginAllowedHosts(plugin.id, itemsOf(hosts ?? [])),
        () => {
          hosts = null;
          stored.reload();
        },
      );
    },
    { signal },
  );

  function sync(): void {
    loading(saveSecrets, busy === "secrets");
    ariaDisabled(saveSecrets, busy !== null || Object.keys(edits).length === 0);
    const read = stored.get();
    loading(saveHosts, busy === "hosts");
    // Nothing to save once an edit is undone (#88 re-review).
    ariaDisabled(saveHosts, busy !== null || hosts === null || (read.status === "ready" && itemsOf(hosts).join("\n") === read.data.join("\n")));
  }

  function drawSecrets(): void {
    const read = secrets.get();
    if (read.status === "loading") return redraw(secretsSlot, skeleton("Loading secrets…", 1));
    if (read.status === "error") return redraw(secretsSlot, failed("the secrets", read, secrets.reload));
    redraw(
      secretsSlot,
      h(
        "div",
        { class: "hv-form" },
        plugin.requiredSecrets.map((s) => {
          const kept = read.data[s.key] === MASK && !(s.key in edits);
          return h(
            "div",
            { class: "hv-inline hv-secret-row" },
            secretField({
              id: `plugin-secret-${s.key}`,
              label: s.name,
              placeholder: kept ? "Set; type to replace" : s.key,
              helper: s.description,
              disabled: !editable,
              value: edits[s.key] ?? "",
              onInput: (value, input) => {
                edits = { ...edits, [s.key]: value };
                input.placeholder = s.key;
                sync();
              },
            }),
            editable &&
              read.data[s.key] === MASK &&
              button(
                {
                  variant: "ghost",
                  "aria-label": `Clear ${s.name}`,
                  "data-keep": `plugin-secret-${s.key}-clear`,
                  onclick: () => {
                    edits = { ...edits, [s.key]: "" };
                    drawSecrets();
                    sync();
                  },
                },
                "Clear",
              ),
          );
        }),
        editable && h("div", { class: "hv-section-actions" }, saveSecrets),
      ),
    );
  }

  function drawHosts(): void {
    const read = stored.get();
    if (read.status === "loading") return redraw(hostsSlot, skeleton("Loading hosts…", 1));
    if (read.status === "error") return redraw(hostsSlot, failed("the allowed hosts", read, stored.reload));
    if (hosts === null) hostList.set(rowsOf(read.data));
    // Trezy (Dec 2): a list input, pasting a list adds each (#88 review).
    redraw(hostsSlot, h("div", { class: "hv-form" }, hostList.element, editable && h("div", { class: "hv-section-actions" }, saveHosts)));
  }

  function draw(): void {
    if (signal.aborted) return;
    if (plugin.requiredSecrets.length) drawSecrets();
    if (declaresHosts) drawHosts();
    sync();
  }

  redraw(
    slot,
    h(
      "div",
      { class: "hv-stack" },
      !editable && h("p", { class: "hv-notice", role: "note" }, "Changing these needs a newer HappyView release."),
      plugin.requiredSecrets.length > 0 &&
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "secrets-heading" },
          h("h2", { id: "secrets-heading", class: "hv-section-title" }, "secrets ", !plugin.secretsConfigured && badge("not configured", "danger")),
          secretsSlot,
        ),
      declaresHosts && h("section", { class: "hv-section", "aria-labelledby": "hosts-heading" }, h("h2", { id: "hosts-heading", class: "hv-section-title" }, "allowed hosts"), hostsSlot),
    ),
  );
  draw();
}
