import type { HappyViewBrowserClient } from "@happyview/oauth-client-browser";
import { resolveHandle, type Resolution } from "../auth/resolveHandle";
import { keepReturn } from "../auth/returnTo";

const RESOLVE_DEBOUNCE_MS = 450;

/** A handle needs a dot to be worth resolving; this avoids a lookup per keystroke. */
const looksResolvable = (value: string) => value.length >= 4 && value.includes(".") && !value.endsWith(".");

type Status = { text: string; code?: string; tone: "muted" | "error" };

export function describe(resolution: Resolution, error: string | null, expired: boolean): Status {
  if (error) return { text: error, tone: "error" };
  switch (resolution.status) {
    case "resolving":
      return { text: "Looking up that handle…", tone: "muted" };
    case "resolved":
      return { text: "Found on ", code: resolution.pds, tone: "muted" };
    case "not-found":
      return { text: "No account found for that handle.", tone: "error" };
    case "unreachable":
      return { text: "Couldn’t reach that handle’s server. You can still continue.", tone: "error" };
    default:
      return { text: expired ? "Your session expired. Sign in again to continue." : "", tone: "muted" };
  }
}

/**
 * The sign-in form (SignInForm.astro): resolves the handle as it's typed,
 * which is advisory only, and starts the OAuth redirect on Continue.
 */
export function bindSignIn(form: HTMLFormElement, client: () => HappyViewBrowserClient, expired: () => boolean): () => void {
  const input = form.querySelector<HTMLInputElement>("input[name=handle]")!;
  const field = form.querySelector<HTMLElement>(".hv-gate-field")!;
  const status = form.querySelector<HTMLElement>(".hv-gate-status")!;
  const button = form.querySelector<HTMLButtonElement>("button[type=submit]")!;
  const label = button.querySelector<HTMLElement>("[data-label]")!;
  let resolution: Resolution = { status: "idle" };
  let error: string | null = null;
  let redirecting = false;
  let latest = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const render = () => {
    const { text, code, tone } = describe(resolution, error, expired());
    status.dataset.tone = tone;
    status.replaceChildren(text);
    if (code) {
      const pds = document.createElement("code");
      pds.textContent = code;
      status.append(pds, ".");
    }
    const invalid = resolution.status === "not-found" || Boolean(error);
    field.dataset.invalid = String(invalid);
    input.setAttribute("aria-invalid", String(invalid));
    input.disabled = redirecting;
    button.disabled = redirecting;
    label.textContent = redirecting ? "Taking you to your server…" : "Continue";
  };

  const typed = () => {
    error = null;
    clearTimeout(timer);
    const value = input.value.trim().replace(/^@/, "");
    if (!looksResolvable(value)) {
      resolution = { status: "idle" };
      render();
      return;
    }
    const ticket = ++latest;
    resolution = { status: "resolving" };
    render();
    timer = setTimeout(async () => {
      const result = await resolveHandle(client(), value);
      // A result that arrived after more typing is stale.
      if (ticket !== latest) return;
      resolution = result;
      render();
    }, RESOLVE_DEBOUNCE_MS);
  };

  const submit = async (event: SubmitEvent) => {
    event.preventDefault();
    const value = input.value.trim().replace(/^@/, "");
    if (redirecting) return;
    // Continue stays enabled, so it's visible in every theme; an empty field says what's missing (#88 re-review).
    if (!value) {
      error = "Enter your handle to continue.";
      render();
      return;
    }
    error = null;
    redirecting = true;
    render();
    try {
      // A full-page redirect, not a popup: this happens once per session and a popup only adds a blocker failure mode.
      keepReturn(`${window.location.pathname}${window.location.search}${window.location.hash}`);
      await client().signInRedirect(value);
    } catch (cause) {
      redirecting = false;
      error = cause instanceof Error ? cause.message : "Could not start sign-in. Check the handle and try again.";
      render();
    }
  };

  input.addEventListener("input", typed);
  form.addEventListener("submit", submit);
  render();
  return () => {
    clearTimeout(timer);
    latest++;
    input.removeEventListener("input", typed);
    form.removeEventListener("submit", submit);
  };
}
