import { FEATURES_CHANGED } from "../../data/api";
import { switchRow } from "../../dom/controls";
import { errorWords } from "../../dom/errors";
import { emptyState, h, redraw, skeleton } from "../../dom/h";
import { failed, resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";

/**
 * General › Additional Features (GET /admin/feature-flags), switched with
 * PUT /admin/feature-flags/{key}, or as their settings on older releases. A
 * flag the hosting platform fixes is read-only where the release says so
 * (`locked`), and refused (409) where it doesn't. A flip in flight shows its
 * new position, loading, until the reread list says the same, or the reread
 * fails, or 15 seconds pass.
 */
export function flagsPanel(panel: HTMLElement, { api }: CoreInstance, signal: AbortSignal): void {
  let pending: { key: string; on: boolean; failedBefore?: number; timer: ReturnType<typeof setTimeout> } | null = null;
  let failure: unknown = null;
  const flags = resource(() => api.listFeatureFlags(), () => (settle(), draw()), signal);
  signal.addEventListener("abort", () => pending && clearTimeout(pending.timer));

  const reread = () => {
    const state = flags.get();
    return state.status === "loading" ? undefined : state.failures;
  };
  const letGo = () => {
    if (pending) clearTimeout(pending.timer);
    pending = null;
  };
  function settle(): void {
    if (!pending) return;
    const state = flags.get();
    const agrees = state.status === "ready" && state.data.some((f) => f.key === pending!.key && f.enabled === pending!.on);
    const count = reread();
    if (agrees || (count !== undefined && pending.failedBefore !== undefined && count !== pending.failedBefore)) letGo();
  }

  const flip = async (key: string, on: boolean) => {
    if (pending) return;
    pending = { key, on, failedBefore: reread(), timer: setTimeout(() => (letGo(), draw()), 15_000) };
    failure = null;
    draw();
    try {
      await api.setFeatureFlag(key, on);
      flags.reload();
      // What the sidebar hides (Spaces without its inspector) follows at once.
      await api.getFeatures({ fresh: true });
      window.dispatchEvent(new Event(FEATURES_CHANGED));
    } catch (cause) {
      letGo();
      failure = cause ?? new Error("That didn't work. Try again.");
      draw();
    }
  };

  function draw(): void {
    const state = flags.get();
    if (state.status === "loading") return redraw(panel, skeleton("Loading additional features…", 2));
    if (state.status === "error") return redraw(panel, failed("additional features", state, flags.reload));
    if (state.data.length === 0) return redraw(panel, emptyState("No additional features"));
    redraw(
      panel,
      h(
        "section",
        { class: "hv-section", "aria-labelledby": "flags-heading" },
        h("h2", { id: "flags-heading", class: "hv-section-title" }, "flags"),
        state.data.map((flag) =>
          switchRow({
            label: flag.name,
            description: [flag.description, " ", h("span", { class: "hv-mono" }, flag.key), flag.locked && " · Set by your host."],
            checked: pending?.key === flag.key ? pending.on : flag.enabled,
            loading: pending?.key === flag.key,
            disabled: flag.locked === true || (pending !== null && pending.key !== flag.key),
            keep: `flag-${flag.key}`,
            onChange: (on) => void flip(flag.key, on),
          }),
        ),
        failure !== null && h("p", { class: "hv-field-error", role: "alert" }, errorWords(failure)),
      ),
    );
  }
  draw();
}
