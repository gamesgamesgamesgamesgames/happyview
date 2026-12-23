import { confirmAccount } from "../data/actors";
import type { AdminApi } from "../data/api";
import { h } from "../dom/h";

export type AccountCheck =
  | { state: "empty" }
  /** Not a handle or DID yet: nothing to say while it's typed. */
  | { state: "typing" }
  | { state: "checking" }
  | { state: "confirmed"; did: string }
  | { state: "failed"; error: string; retry: () => void };

export type AccountChecker = { check(value: string): void; state(): AccountCheck };

/**
 * A handle or DID typed into a field, checked by the instance as it's typed:
 * a handle counts only when its DID names it back. What the check found is
 * said in `line`, which stays mounted so it's announced.
 */
export function accountChecker(api: Pick<AdminApi, "resolveIdentity">, line: HTMLElement, changed: () => void, signal: AbortSignal): AccountChecker {
  let state: AccountCheck = { state: "empty" };
  let timer: ReturnType<typeof setTimeout> | undefined;
  let asking = 0;
  let typed = "";

  const set = (next: AccountCheck) => {
    state = next;
    line.className = state.state === "empty" || state.state === "typing" ? "hv-visually-hidden" : "hv-notice";
    line.replaceChildren(
      ...(state.state === "checking"
        ? ["Checking…"]
        : state.state === "confirmed"
          ? ["Confirmed: ", h("span", { class: "hv-mono hv-break" }, state.did), "."]
          : state.state === "failed"
            ? [state.error, " ", h("button", { type: "button", class: "hv-link-button", onclick: state.retry }, "Check again")]
            : []),
    );
    changed();
  };

  const check = (value: string) => {
    clearTimeout(timer);
    const mine = ++asking;
    typed = value.trim();
    if (!typed) return set({ state: "empty" });
    if (!typed.startsWith("did:") && !typed.includes(".")) return set({ state: "typing" });
    set({ state: "checking" });
    const asked = typed;
    timer = setTimeout(() => {
      confirmAccount(api, asked).then(
        (did) => mine === asking && !signal.aborted && set({ state: "confirmed", did }),
        (cause: unknown) =>
          mine === asking &&
          !signal.aborted &&
          set({ state: "failed", error: cause instanceof Error ? cause.message : "That account didn't resolve.", retry: () => check(asked) }),
      );
    }, 400);
  };

  signal.addEventListener("abort", () => clearTimeout(timer));
  set({ state: "empty" });
  return { check, state: () => state };
}
