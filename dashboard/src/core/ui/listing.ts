import { setListState, type ListState } from "@happyview/design-system/behaviors";

/**
 * The DS ListControls and ListFilters for the list `id` under `root`:
 * `changed` hears every change; `set` puts a state in, as Clear filters does
 * from elsewhere.
 */
export function listing(root: HTMLElement, id: string, initial: ListState, changed: (state: ListState) => void, signal: AbortSignal): { get: () => ListState; set: (next: ListState) => void } {
  let state = initial;
  root.addEventListener(
    "hv-list-change",
    (event) => {
      if (event.detail.list !== id) return;
      state = event.detail.state;
      changed(state);
    },
    { signal },
  );
  setListState(id, state, root.ownerDocument);
  return {
    get: () => state,
    set: (next) => {
      state = next;
      setListState(id, next, root.ownerDocument);
    },
  };
}
