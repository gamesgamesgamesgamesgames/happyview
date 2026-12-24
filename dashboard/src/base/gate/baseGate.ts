import { admission } from "../app/admission";
import { getClient, session } from "../app/auth";
import { boot, setup } from "../app/boot";
import { drawBrand } from "../app/brand";
import { disconnect, instance } from "../app/instance";
import { reach, reachNow } from "../reach";
import { at } from "../root";
import { navigate } from "../router";
import { clearKept } from "../../core/dom/resource";
import { loading } from "../../core/dom/h";
import { onPage } from "../../core/dom/lifecycle";
import { fillText, onActions, showGate } from "./gate";
import { bindSignIn } from "./signIn";

boot();

const SETUP = at("/setup");

/** Where an admitted viewer belongs instead of here: /setup until it's finished. */
function elsewhere(): string | null {
  const now = admission.get();
  if (now.status !== "in") return null;
  const onSetup = window.location.pathname === SETUP;
  if (now.setupComplete === false && !onSetup) return SETUP;
  return null;
}

/** Which of the gate's screens shows, or null once the viewer is in. */
function current(): string | null {
  if (instance.get()) {
    const now = admission.get();
    if (now.status === "checking" || elsewhere()) return "restoring";
    return now.status === "refused" ? "not-a-user" : null;
  }
  const { ready, problem } = setup.get();
  if (problem) return "problem";
  const reached = reach.get();
  if (reached.status === "unreached") return reached.failure.kind;
  if (!ready) return "loading";
  const state = session.state.get();
  return state.status === "signed-in" ? "restoring" : state.status;
}

const signOut = () => {
  const state = session.state.get();
  clearKept();
  disconnect();
  if (state.status === "signed-in") void session.signOut(state.session);
};

onPage(() => {
  let sent = false;
  const render = () => {
    showGate(current());
    const state = session.state.get();
    const now = admission.get();
    const reached = reach.get();
    const failure = reached.status === "unreached" ? reached.failure : null;
    fillText(document, {
      problem: setup.get().problem ?? "",
      detail: state.status === "failed" ? state.detail : "",
      did: now.status === "refused" ? (now.did ?? "this account") : "",
      host: failure?.kind === "unknown-host" ? failure.host : "",
      "unreachable-detail": failure?.kind === "unreachable" ? failure.detail : "",
    });
    for (const fix of document.querySelectorAll<HTMLElement>("[data-host-fix]")) fix.hidden = (fix.dataset.hostFix === "localhost") !== (failure?.kind === "unknown-host" && failure.localhost);
    const retrying = reached.status === "unreached" && reached.retrying;
    for (const retry of document.querySelectorAll<HTMLButtonElement>("[data-action=retry]")) loading(retry, retrying);
    drawBrand();
    const to = elsewhere();
    if (to && !sent) {
      sent = true;
      navigate(to, { replace: true, force: true });
    }
  };
  const stops = [session.state.subscribe(render), instance.subscribe(render), setup.subscribe(render), admission.subscribe(render), reach.subscribe(render)];
  const form = document.querySelector<HTMLFormElement>("[data-sign-in]");
  if (form) {
    stops.push(
      bindSignIn(form, getClient, () => {
        const state = session.state.get();
        return state.status === "signed-out" && state.reason === "expired";
      }),
    );
  }
  stops.push(onActions(document, { "start-again": () => window.location.assign(at("/")), "sign-out": signOut, retry: reachNow }));
  render();
  return () => {
    for (const stop of stops) stop();
  };
});
