import { admission } from "../app/admission";
import { getClient, session } from "../app/auth";
import { boot, setup } from "../app/boot";
import { disconnect, instance } from "../app/instance";
import { at } from "../root";
import { navigate } from "../router";
import { clearKept } from "../../core/dom/resource";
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
    fillText(document, {
      problem: setup.get().problem ?? "",
      detail: state.status === "failed" ? state.detail : "",
      did: now.status === "refused" ? (now.did ?? "this account") : "",
    });
    const to = elsewhere();
    if (to && !sent) {
      sent = true;
      navigate(to, { replace: true, force: true });
    }
  };
  const stops = [session.state.subscribe(render), instance.subscribe(render), setup.subscribe(render), admission.subscribe(render)];
  const form = document.querySelector<HTMLFormElement>("[data-sign-in]");
  if (form) {
    stops.push(
      bindSignIn(form, getClient, () => {
        const state = session.state.get();
        return state.status === "signed-out" && state.reason === "expired";
      }),
    );
  }
  stops.push(onActions(document, { "start-again": () => window.location.assign(at("/")), "sign-out": signOut }));
  render();
  return () => {
    for (const stop of stops) stop();
  };
});
