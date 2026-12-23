/**
 * The gate's screens are on every page, hidden. One is shown per sign-in
 * state, and `null` hides them all for the app, which shows itself once
 * <html> says the viewer is in (core.css).
 */
export function showGate(state: string | null, page: Document = document): void {
  for (const screen of page.querySelectorAll<HTMLElement>("[data-gate-state]")) screen.hidden = screen.dataset.gateState !== state;
  page.documentElement.setAttribute("data-session", state ?? "signed-in");
}

/** Sets the text of every `[data-slot]` named in `values` under `root`. */
export function fillText(root: ParentNode, values: Record<string, string>): void {
  for (const [name, text] of Object.entries(values)) {
    for (const slot of root.querySelectorAll<HTMLElement>(`[data-slot="${name}"]`)) slot.textContent = text;
  }
}

/** Runs `actions[name]` for a click on any `[data-action="name"]` under `root`. Returns the cleanup. */
export function onActions(root: ParentNode, actions: Record<string, () => void>): () => void {
  const click = (event: Event) => {
    const button = (event.target as Element | null)?.closest<HTMLElement>("[data-action]");
    const action = button && actions[button.dataset.action!];
    if (!action) return;
    event.preventDefault();
    action();
  };
  root.addEventListener("click", click);
  return () => root.removeEventListener("click", click);
}
