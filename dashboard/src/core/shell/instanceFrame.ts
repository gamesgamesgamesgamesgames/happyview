import { onPage } from "../dom/lifecycle";
import { hosted, type CoreInstance } from "./instance";
import { viewerOf } from "./viewer";

/**
 * Runs a core screen's `setup` on each page that has `selector`, once the
 * host has the instance and the viewer's permissions on it are known, and
 * again for another one. Until then the frame (InstanceFrame.astro) shows
 * the host's loading, failure, or empty state.
 */
export function onInstance(selector: string, setup: (root: HTMLElement, instance: CoreInstance, signal: AbortSignal) => void | (() => void)): void {
  onPage(() => {
    const root = document.querySelector<HTMLElement>(selector);
    const frame = root?.closest<HTMLElement>("[data-instance-frame]");
    if (!root || !frame) return;
    const show = (view: string) => {
      for (const part of frame.querySelectorAll<HTMLElement>("[data-frame-view]")) part.hidden = part.dataset.frameView !== view;
    };
    let key: string | undefined;
    let controller: AbortController | undefined;
    let cleanup: void | (() => void);
    let waiting: (() => void) | undefined;
    const stop = () => {
      waiting?.();
      controller?.abort();
      cleanup?.();
      waiting = undefined;
      controller = undefined;
      cleanup = undefined;
      key = undefined;
    };
    const retry = frame.querySelector<HTMLButtonElement>("[data-action=frame-retry]")!;
    retry.addEventListener("click", () => {
      const state = hosted.get();
      if (state.status === "failed") state.retry?.();
    });
    const update = () => {
      const state = hosted.get();
      if (state.status !== "ready") {
        stop();
        const view = frame.querySelector<HTMLElement>(`[data-frame-view=${state.status}]`)!;
        if (state.status === "loading") view.querySelector("p")!.textContent = state.label;
        else {
          view.querySelector(".hv-state-title")!.textContent = state.title;
          const body = view.querySelector<HTMLElement>(".hv-state-body p")!;
          body.textContent = state.status === "failed" ? state.message : (state.body ?? "");
          body.parentElement!.hidden = !body.textContent;
          if (state.status === "failed") retry.parentElement!.hidden = !state.retry;
        }
        return show(state.status);
      }
      if (state.instance.key === key) return show("ready");
      stop();
      const viewer = viewerOf(state.instance);
      if (!viewer.get().ready) {
        frame.querySelector<HTMLElement>("[data-frame-view=loading] p")!.textContent = "Loading…";
        show("loading");
        waiting = viewer.subscribe(update);
        return;
      }
      show("ready");
      key = state.instance.key;
      controller = new AbortController();
      cleanup = setup(root, state.instance, controller.signal);
    };
    const unsubscribe = hosted.subscribe(update);
    update();
    return () => {
      unsubscribe();
      stop();
    };
  });
}

/** The path below where core's screens are mounted. */
export const relativePath = (instance: CoreInstance) => window.location.pathname.slice(instance.basePath.length) || "/";
