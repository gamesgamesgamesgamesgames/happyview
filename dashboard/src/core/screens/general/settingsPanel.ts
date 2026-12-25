import { openDialog, type KeptPath } from "@happyview/design-system/behaviors";
import { confirming } from "../../dom/confirm";
import { switchRow } from "../../dom/controls";
import { overRetention, upgradeLink } from "../../dom/errors";
import { button, h, loading, redraw, skeleton } from "../../dom/h";
import { policy } from "../../dom/host";
import { failed, resource } from "../../dom/resource";
import { saveBar } from "../../dom/saveBar";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { viewing } from "../../shell/viewer";
import { toast } from "../../ui/toasts";
import { handoffSection } from "./handoffSection";
import { purgeSection } from "./purgeSection";
import { arrangeSettings, cappedRetention, connectionBudget, jsonList, keptFor, settingProblem, SOURCES, uploadedLogo } from "./settings";

type Row = ReturnType<typeof arrangeSettings>[number]["rows"][number];

const LOGO_MAX_BYTES = 5 * 1024 * 1024;
const switchOf = (row: Row) => row.switch ?? { on: "true", off: "false" };

/**
 * General › Instance Settings (GET /admin/settings): inputs in place, saved
 * together from the docked bar; Reset to default removes a stored value.
 * Saving is a PUT, so it waits on the release that allows one. Then who may
 * use the space hand-off tools, and deleting event log entries. A logo
 * uploads at once, apart from the rest. Concurrency that would need more
 * database connections than the database allows isn't saved.
 */
export function settingsPanel(panel: HTMLElement, { api, basePath, viewerDid }: CoreInstance, signal: AbortSignal): void {
  const $ = <E extends Element>(selector: string) => panel.querySelector<E>(selector)!;
  const stack = $<HTMLElement>("[data-slot=settings]");
  const groups = $<HTMLElement>("[data-slot=groups]");
  const resetting = $<HTMLDialogElement>("#setting-reset");
  const editable = api.capabilities.patchRequests;
  const here: KeptPath = `${basePath}${corePaths.general()}`;
  let draft: Record<string, string> = {};
  let saving = false;
  let saved = false;
  let error: string | null = null;
  let resetRow: Row | null = null;
  let logoBusy = false;
  let logoError: string | null = null;

  const settings = resource(() => api.listSettings(), () => draw(), signal);
  // Whether the instance runs a deployed project: only then can settings drift from local files.
  const project = resource(() => api.listProjectEdits().catch(() => null), () => sync(), signal);
  const budgets = resource(() => api.getCallerBudgets().catch(() => null), () => drawGroups(), signal);
  const pools = resource(() => api.getDbInfo().catch(() => null), () => sync(), signal);
  const connections = h("p", { class: "hv-sub", role: "status" });
  const logoFile = h("input", { type: "file", accept: "image/*", hidden: true, "aria-label": "Logo image" });

  const rows = () => {
    const state = settings.get();
    return state.status === "ready" ? arrangeSettings(state.data, policy()).flatMap((g) => g.rows) : [];
  };
  const current = (row: Row) => row.setting?.value ?? row.fallback ?? "";
  // A switch with no stored value reads as off: on then off again is no change.
  const same = (row: Row, value: string) => {
    const { on } = switchOf(row);
    return row.kind === "boolean" ? (value.trim() === on) === (current(row) === on) : value.trim() === current(row);
  };
  const changed = () => rows().filter((row) => draft[row.key] !== undefined && !same(row, draft[row.key]!));
  const problemOf = (row: Row, value: string) => settingProblem(row.key, row.kind, value, { bounds: row.bounds, httpsOnly: policy().httpsOnly, switch: row.switch });
  const concurrency = (key: string) => {
    const row = rows().find((r) => r.key === key);
    const value = row ? (draft[key] ?? current(row)).trim() : "";
    return /^\d+$/.test(value) ? Number(value) : Number(row?.byDefault ?? 0);
  };
  const budget = () => {
    const state = pools.get();
    if (state.status !== "ready") return null;
    return connectionBudget({ pds: concurrency("backfill_concurrent_pds"), dids: concurrency("backfill_concurrent_dids_per_pds"), resolution: concurrency("backfill_concurrent_resolution") }, state.data);
  };
  const overBudget = () => {
    const b = budget();
    if (!b || b.needed <= b.allowed || !changed().some((row) => row.key.startsWith("backfill_concurrent_"))) return null;
    return `These settings need about ${b.needed} database connections, ${b.backfill} of them for backfills, but the database allows ${b.allowed}. Lower the concurrency, or raise the database's max_connections.`;
  };
  const problems = () => [...changed().map((row) => problemOf(row, draft[row.key]!)), overBudget()].filter((p): p is string => Boolean(p));
  // Reset only where there's a stored value to take away, and it isn't the default already.
  const resettable = (row: Row) => row.setting?.source === "database" && draft[row.key] === undefined && row.setting.value !== (row.byDefault ?? row.fallback);

  const discard = () => {
    draft = {};
    error = null;
    drawGroups();
    sync();
  };
  const bar = saveBar(
    $("[data-slot=save-bar]"),
    {
      label: "Save settings",
      dialog: $<HTMLDialogElement>("#settings-unsaved"),
      keep: [here],
      keepsDraft: true,
      onDiscard: discard,
      onSave: () => void save(),
    },
    signal,
  );

  function sync(): void {
    const b = budget();
    connections.hidden = !b;
    if (b) connections.textContent = `Needs about ${b.needed} of the database's ${b.allowed} connections.`;
    const dirty = changed().length > 0;
    const p = project.get();
    const projectMode = p.status === "ready" && p.data !== null;
    bar({
      dirty,
      saving,
      saved,
      error: error ?? problems()[0],
      saveDisabled: problems().length > 0,
      // In project mode, local files may not match the saved settings until synced.
      savedText: projectMode ? "Saved. Your local project files may not match until you sync them." : undefined,
    });
  }

  const save = async () => {
    if (problems().length > 0) return;
    saving = true;
    error = null;
    sync();
    try {
      for (const row of changed()) await api.setSetting(row.key, draft[row.key]!.trim());
      draft = {};
      saved = true;
      settings.reload();
    } catch (cause) {
      error = cause instanceof Error ? cause.message : "Couldn't save.";
      settings.reload();
    } finally {
      saving = false;
      sync();
    }
  };
  const edit = (key: string, value: string) => {
    saved = false;
    draft = { ...draft, [key]: value };
  };

  const resetLink = (row: Row) =>
    h(
      "button",
      {
        type: "button",
        class: "hv-link-button hv-reset-link",
        "data-keep": `reset-${row.key}`,
        onclick: (event) => {
          resetRow = row;
          resetting.querySelector(".hv-dialog-title")!.textContent = `Reset ${row.label} to default?`;
          resetting.querySelector("[data-slot=reset-body]")!.textContent = `${row.label} goes back to its default.`;
          openDialog(resetting, event.currentTarget as HTMLElement);
        },
      },
      "Reset",
      h("span", { class: "hv-visually-hidden" }, ` ${row.label}`),
      " to default",
    );

  const valueOf = (value: string) => {
    const list = jsonList(value);
    if (!list) return value;
    if (list.length === 0) return h("span", { class: "hv-muted" }, "none");
    return h("ul", { class: "hv-value-list" }, list.map((item) => h("li", null, item)));
  };

  const budgetWarning = (row: Row) => {
    const state = budgets.get();
    if (row.key !== "xrpc_caller_budgets" || state.status !== "ready" || !state.data || state.data.trustedProxies) return null;
    return h("span", { class: "hv-field-error" }, "TRUSTED_PROXIES isn't set, so callers share one budget even with this on.");
  };

  const rowElement = (row: Row) => {
    const value = draft[row.key] ?? current(row);
    const canEdit = editable && row.setting?.source !== "platform" && jsonList(row.setting?.value ?? "") === null;
    const note = row.setting ? SOURCES[row.setting.source] : undefined;
    const sw = switchOf(row);
    if (canEdit && row.kind === "boolean") {
      return switchRow({
        label: row.label,
        description: row.help || note ? [row.help && `${row.help} `, note && h("span", { class: "hv-muted" }, note), budgetWarning(row)] : undefined,
        after: resettable(row) && resetLink(row),
        checked: value === sw.on,
        keep: `setting-${row.key}`,
        onChange: (on) => {
          edit(row.key, on ? sw.on : sw.off);
          drawGroups();
          sync();
        },
      });
    }
    const limit = api.knownPlanLimit("log_retention_days");
    const over = row.setting && overRetention(row.key, row.setting.value, limit);
    let control: HTMLElement;
    if (canEdit) {
      const input = h("input", {
        id: `setting-${row.key}`,
        class: row.kind === "number" ? "hv-input hv-input--compact" : "hv-input hv-input--setting",
        type: row.kind === "number" ? "number" : row.kind === "url" ? "url" : "text",
        inputmode: row.kind === "number" ? "numeric" : row.kind === "url" ? "url" : undefined,
        min: row.kind === "number" ? (row.bounds?.min ?? 0) : undefined,
        max: row.bounds?.max,
        autocomplete: "off",
        spellcheck: "false",
        placeholder: row.byDefault ? "default" : row.fallback,
        "aria-invalid": draft[row.key] !== undefined && problemOf(row, value) ? "true" : undefined,
        // "default" alone isn't the number: the help says what it is.
        "aria-describedby": row.help ? `setting-${row.key}-help` : undefined,
        "data-keep": `setting-${row.key}`,
      });
      input.value = value;
      const reset = resettable(row) ? resetLink(row) : null;
      input.addEventListener("input", () => {
        edit(row.key, input.value);
        if (problemOf(row, input.value)) input.setAttribute("aria-invalid", "true");
        else input.removeAttribute("aria-invalid");
        reset?.remove();
        sync();
      });
      control = h("span", { class: "hv-setting-value" }, input, note && h("span", { class: "hv-sub" }, note), reset);
    } else {
      control = h(
        "span",
        { class: "hv-setting-value" },
        h(
          "span",
          { class: "hv-mono" },
          row.setting ? (row.kind === "boolean" ? (row.setting.value === sw.on ? "on" : "off") : valueOf(row.setting.value)) : h("span", { class: "hv-muted" }, "default"),
        ),
        note && h("span", { class: "hv-sub" }, note),
        budgetWarning(row),
      );
    }
    return h(
      "div",
      { class: "hv-setting" },
      h(
        "div",
        { class: "hv-setting-text" },
        h("label", { for: canEdit ? `setting-${row.key}` : undefined, class: "hv-setting-label" }, row.label),
        row.help && h("p", { id: `setting-${row.key}-help`, class: "hv-sub" }, row.help),
      ),
      h(
        "span",
        { class: "hv-inline" },
        control,
        over && [
          row.key === "event_log_retention_days" && h("span", { class: "hv-sub" }, keptFor(cappedRetention(row.setting!.value, limit?.max), policy().plans)),
          limit?.action && upgradeLink(limit.action),
        ],
      ),
    );
  };

  const uploadLogo = async () => {
    const file = logoFile.files?.[0];
    logoFile.value = "";
    if (!file) return;
    logoError = file.size > LOGO_MAX_BYTES ? "Use an image of 5 MB or less." : null;
    if (logoError) return drawGroups();
    logoBusy = true;
    drawGroups();
    try {
      await api.uploadLogo(file);
      toast("Logo uploaded.");
      settings.reload();
    } catch (cause) {
      logoError = cause instanceof Error ? cause.message : "Couldn't upload the logo.";
    } finally {
      logoBusy = false;
      drawGroups();
    }
  };
  const removeLogo = async () => {
    logoBusy = true;
    logoError = null;
    drawGroups();
    try {
      await api.removeLogo();
      toast("Logo removed.");
      settings.reload();
    } catch (cause) {
      logoError = cause instanceof Error ? cause.message : "Couldn't remove the logo.";
    } finally {
      logoBusy = false;
      drawGroups();
    }
  };
  logoFile.addEventListener("change", () => void uploadLogo(), { signal });

  const logoRow = (logo: string | null) => {
    const choose = button({ "data-keep": "logo-upload", onclick: () => logoFile.click() }, logo ? "Replace logo" : "Upload logo");
    if (logoBusy) loading(choose, true);
    return h(
      "div",
      { class: "hv-setting" },
      h("div", { class: "hv-setting-text" }, h("span", { class: "hv-setting-label" }, "Logo"), h("p", { class: "hv-sub" }, "An image of up to 5 MB. It's shown in place of the logo URL.")),
      h(
        "span",
        { class: "hv-setting-value hv-stack" },
        logo ? h("img", { class: "hv-logo-preview", src: logo, alt: "The uploaded logo" }) : !editable && h("span", { class: "hv-muted" }, "none"),
        editable && h("span", { class: "hv-inline" }, choose, logo && button({ variant: "ghost", disabled: logoBusy, "data-keep": "logo-remove", onclick: () => void removeLogo() }, "Remove")),
        logoError && h("span", { class: "hv-field-error", role: "alert" }, logoError),
        logoFile,
      ),
    );
  };

  function drawGroups(): void {
    const state = settings.get();
    if (state.status !== "ready") return;
    redraw(
      groups,
      arrangeSettings(state.data, policy()).map(({ group, rows: groupRows }) =>
        h(
          "section",
          { class: "hv-section", "aria-labelledby": `settings-${group}` },
          h("h2", { id: `settings-${group}`, class: "hv-section-title" }, group),
          groupRows.map((row) => [rowElement(row), row.key === "logo_uri" && logoRow(uploadedLogo(state.data))]),
          group === "backfill" && connections,
        ),
      ),
    );
  }

  const handoff = handoffSection($("[data-slot=handoff]"), api, $<HTMLDialogElement>("#handoff-confirm"), () => settings.reload(), signal);
  redraw($("[data-slot=purge]"), purgeSection(api, basePath, $<HTMLDialogElement>("#purge-confirm"), signal));

  function draw(): void {
    const state = settings.get();
    stack.hidden = state.status !== "ready";
    redraw($("[data-slot=state]"), state.status === "loading" ? skeleton("Loading settings…", 6) : state.status === "error" && failed("the settings", state, settings.reload));
    if (state.status !== "ready") return;
    $<HTMLElement>("[data-slot=old-release]").hidden = editable;
    drawGroups();
    handoff(state.data, viewing({ api, viewerDid }));
    sync();
  }

  confirming(
    resetting,
    async () => {
      if (!resetRow) return;
      await api.deleteSetting(resetRow.key);
      settings.reload();
    },
    // Its Reset goes once it's the default: focus waits on the setting itself.
    { after: () => (resetRow ? panel.querySelector<HTMLElement>(`[data-keep="setting-${CSS.escape(resetRow.key)}"]`) : null) },
    signal,
  );
  draw();
}
