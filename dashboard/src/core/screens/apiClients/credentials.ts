import { openDialog } from "@happyview/design-system/behaviors";
import type { AdminApi } from "../../data/api";
import type { ApiClient, ClientSecret, ConfidentialityCheck, OAuthKey } from "../../data/types";
import { badge, cloneFrom, stackedTable, timestamp } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { errorWords } from "../../dom/errors";
import { ariaDisabled, button, emptyState, fact, frag, h, loading, redraw, skeleton, type Child } from "../../dom/h";
import { failed, resource } from "../../dom/resource";
import { formatCount, plural } from "../../format";
import { toast } from "../../ui/toasts";
import { KEY_TONES, rotationNote, shortKid } from "../identity/signingKeys";
import { liveKeys, publishFields, SECRET_LABEL_MAX, secretsLeftNote, type ClientView } from "./clientRules";

type Check =
  { state: "idle" } | { state: "checking"; last?: ConfidentialityCheck } | { state: "failed"; error: unknown } | { state: "done"; check: ConfidentialityCheck };
type Open = { client: ApiClient; view: ClientView; run: AbortController; slot: HTMLElement };

const refusal = (error: unknown) => error !== null && h("p", { class: "hv-field-error", role: "alert" }, errorWords(error));

/** A secret just added: its value, shown this once. */
export function newSecret(copy: HTMLTemplateElement, label: string, value: string): HTMLElement {
  return h(
    "section",
    { class: "hv-section", "aria-labelledby": "new-secret-title" },
    h("h3", { id: "new-secret-title", class: "hv-section-title" }, `new secret · ${label}`),
    h("p", { class: "hv-secret" }, h("span", null, value), copyButton(copy, value, `Copy the ${label} secret`)),
    h("p", { class: "hv-sub" }, "Copy it now. It won't be shown again."),
  );
}

/**
 * An API client's secrets and signing keys, in its sheet. A view's state,
 * a new secret's value among it, goes when the view or its sheet closes.
 * `editable`: the viewer holds api-clients:edit.
 */
export function credentials(root: HTMLElement, api: AdminApi, signal: AbortSignal) {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const icons = { plus: $<HTMLTemplateElement>("template[data-icon=plus]"), key: $<HTMLTemplateElement>("template[data-icon=key]") };
  const revokingSecret = $<HTMLDialogElement>("#api-secret-revoke");
  const rotating = $<HTMLDialogElement>("#api-signing-rotate");
  const now = $<HTMLInputElement>("#api-signing-now");
  const revokingKey = $<HTMLDialogElement>("#api-signing-revoke");
  const removing = $<HTMLDialogElement>("#api-signing-remove");
  let open: Open | null = null;
  let secretFor: { client: ApiClient; secret: ClientSecret; reload: () => void } | null = null;
  let keysFor: { client: ApiClient; keys: OAuthKey[]; reload: () => void } | null = null;
  let keyFor: OAuthKey | null = null;

  const withIcon = (press: HTMLButtonElement, template: HTMLTemplateElement) => {
    press.querySelector(".hv-button-body")!.prepend(cloneFrom(template));
    return press;
  };

  function secrets(client: ApiClient, editable: boolean, slot: HTMLElement, run: AbortSignal): void {
    const list = resource(() => api.listClientSecrets(client.id), draw, run);
    let added: { label: string; value: string } | null = null;
    let adding = false;
    let failure: unknown = null;
    const label = h("input", {
      id: "client-secret-label",
      class: "hv-input",
      placeholder: "Where it's used, like staging",
      autocomplete: "off",
      maxlength: SECRET_LABEL_MAX,
      "data-keep": "client-secret-label",
    });
    const add = withIcon(button({ type: "submit", variant: "primary" }, "Add"), icons.plus);
    const sync = () => {
      loading(add, adding);
      if (!adding) ariaDisabled(add, !label.value.trim());
    };
    label.addEventListener("input", sync, { signal: run });
    const submit = async () => {
      if (adding || !label.value.trim()) return;
      adding = true;
      failure = null;
      draw();
      try {
        const made = await api.addClientSecret(client.id, label.value.trim());
        added = { label: made.secret.label, value: made.value };
        label.value = "";
        list.reload();
      } catch (cause) {
        failure = cause;
      } finally {
        adding = false;
        draw();
      }
    };
    const form = h(
      "form",
      {
        class: "hv-secret-row",
        onsubmit: (event) => {
          event.preventDefault();
          void submit();
        },
      },
      h(
        "div",
        { class: "hv-secret-field" },
        h("div", { class: "hv-field" }, h("label", { for: "client-secret-label", class: "hv-field-label" }, "Add a secret"), label),
        add,
      ),
    );
    const fresh = h("div", { class: "hv-slot" });
    const refused = h("div", { class: "hv-slot" });
    const table = h("div", { class: "hv-slot" });
    redraw(
      slot,
      h(
        "div",
        { class: "hv-stack" },
        h("p", { class: "hv-sub" }, "Give each place the app runs its own secret. To rotate one, add a new secret, switch to it, then revoke the old one."),
        fresh,
        editable && form,
        refused,
        table,
      ),
    );

    function draw(): void {
      if (run.aborted) return;
      sync();
      redraw(fresh, added && newSecret(copy, added.label, added.value));
      redraw(refused, refusal(failure));
      const state = list.get();
      if (state.status === "loading") return redraw(table, skeleton("Loading secrets…", 2));
      if (state.status === "error") return redraw(table, failed("the secrets", state, list.reload));
      if (state.data.length === 0) return redraw(table, emptyState("No secrets"));
      const active = state.data.filter((s) => s.revokedAt === null).length;
      redraw(
        table,
        h(
          "div",
          { class: "hv-table-wrap" },
          stackedTable(h(
            "table",
            { class: "hv-table" },
            h("caption", { class: "hv-visually-hidden" }, `${client.name}'s secrets`),
            h(
              "thead",
              null,
              h(
                "tr",
                null,
                ["label", "created", "last used", "status"].map((c) => h("th", { scope: "col" }, c)),
                h("th", { scope: "col" }, h("span", { class: "hv-visually-hidden" }, "actions")),
              ),
            ),
            h(
              "tbody",
              null,
              state.data.map((secret) =>
                h(
                  "tr",
                  { "data-muted": secret.revokedAt ? "true" : undefined },
                  h("th", { scope: "row" }, secret.label),
                  h("td", null, timestamp(secret.createdAt)),
                  h("td", null, secret.lastUsedAt ? timestamp(secret.lastUsedAt, true) : h("span", { class: "hv-muted" }, "never")),
                  h("td", null, badge(secret.revokedAt ? "revoked" : "active", secret.revokedAt ? "neutral" : "success")),
                  h(
                    "td",
                    { class: "hv-cell-actions" },
                    !secret.revokedAt &&
                      editable &&
                      button(
                        {
                          size: "sm",
                          variant: "danger",
                          "aria-label": `Revoke ${secret.label}`,
                          "data-keep": `secret-revoke-${secret.id}`,
                          onclick: (event) => {
                            secretFor = { client, secret, reload: list.reload };
                            revokingSecret.querySelector(".hv-dialog-title")!.textContent = `Revoke ${secret.label}?`;
                            revokingSecret.querySelector("[data-slot=text]")!.textContent = `Anything still sending it is refused from its next request. ${
                              active <= 1
                                ? `It's the only working secret, so ${client.name} can't authenticate with a secret until you add another.`
                                : "The other secrets keep working."
                            }`;
                            openDialog(revokingSecret, event.currentTarget as HTMLElement);
                          },
                        },
                        "Revoke",
                      ),
                  ),
                ),
              ),
            ),
          )),
        ),
      );
    }
    draw();
  }

  function signing(client: ApiClient, editable: boolean, slot: HTMLElement, run: AbortSignal): void {
    const keys = resource(() => api.listClientSigningKeys(client.id), draw, run);
    let generating = false;
    let failure: unknown = null;
    let check: Check = { state: "idle" };
    let checkedFor: string | undefined;
    let round = 0;

    // HappyView caches what it reads for a minute, so opening this doesn't hit the app's site each time.
    const recheck = async () => {
      const mine = ++round;
      check = { state: "checking", last: check.state === "done" ? check.check : undefined };
      draw();
      try {
        const result = await api.checkClientConfidentiality(client.id);
        if (mine === round) check = { state: "done", check: result };
      } catch (error) {
        if (mine === round) check = { state: "failed", error };
      }
      draw();
    };
    const generate = async () => {
      generating = true;
      failure = null;
      draw();
      try {
        await api.generateClientSigningKey(client.id);
        keys.reload();
      } catch (cause) {
        failure = cause;
      } finally {
        generating = false;
        draw();
      }
    };

    const checkResult = () => {
      if (check.state === "failed") return h("p", { class: "hv-danger-text", role: "alert" }, errorWords(check.error));
      const shown = check.state === "done" ? check.check : check.state === "checking" ? check.last : undefined;
      if (!shown) return h("p", { class: "hv-sub" }, check.state === "checking" ? "Checking…" : "Not checked yet.");
      return h(
        "div",
        { class: "hv-section", "aria-live": "polite" },
        h(
          "span",
          { class: "hv-inline" },
          badge(shown.confidential ? "confidential" : "not confidential", shown.confidential ? "success" : "warning"),
          h("span", { class: "hv-sub" }, "checked ", timestamp(shown.checkedAt, true)),
        ),
        h("p", { class: "hv-prewrap" }, shown.reason),
      );
    };

    function draw(): void {
      if (run.aborted) return;
      const state = keys.get();
      if (state.status === "loading") return redraw(slot, skeleton("Loading signing keys…", 3));
      if (state.status === "error") return redraw(slot, failed("the signing keys", state, keys.reload));
      const { keys: list, jwksUri } = state.data;
      const current = list.find((k) => k.status === "current");
      if (current?.kid !== checkedFor) {
        checkedFor = current?.kid;
        round++;
        check = { state: "idle" };
        if (current && editable) {
          void recheck();
          return;
        }
      }
      const head = (id: string, title: string, ...end: Child[]) =>
        h("div", { class: "hv-section-head" }, h("h3", { id, class: "hv-section-title" }, title), ...end);
      let body: Child;
      if (!current) {
        const generateButton =
          editable &&
          withIcon(button({ variant: "primary", "data-keep": "signing-generate", onclick: () => !generating && void generate() }, "Generate key"), icons.key);
        if (generateButton) loading(generateButton, generating);
        body = h(
          "div",
          { class: "hv-state hv-state--empty" },
          h("h2", { class: "hv-state-title" }, "No signing key"),
          generateButton && h("div", { class: "hv-state-action" }, generateButton),
        );
      } else {
        const again =
          editable && button({ size: "sm", "data-keep": "signing-check", onclick: () => check.state !== "checking" && void recheck() }, "Check again");
        if (again) loading(again, check.state === "checking");
        body = [
          h("section", { class: "hv-section", "aria-labelledby": "client-auth-status" }, head("client-auth-status", "status", again), checkResult()),
          h(
            "dl",
            { class: "hv-facts" },
            fact("key id", h("span", { class: "hv-mono" }, current.kid), true),
            fact("jwks_uri", h("span", { class: "hv-inline" }, h("span", { class: "hv-mono" }, jwksUri), copyButton(copy, jwksUri, "Copy the jwks_uri")), true),
          ),
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "client-auth-fields" },
            head("client-auth-fields", "fields to publish", copyButton(copy, publishFields(jwksUri), "Copy the fields to publish")),
            codeView(publishFields(jwksUri), "client metadata"),
            h("p", { class: "hv-sub" }, "Add these to the document at ", h("span", { class: "hv-mono" }, client.clientIdUrl), "."),
          ),
          h(
            "section",
            { class: "hv-section", "aria-labelledby": "client-auth-keys" },
            head(
              "client-auth-keys",
              "keys",
              editable &&
                h(
                  "span",
                  { class: "hv-inline" },
                  withIcon(
                    button(
                      {
                        size: "sm",
                        "data-keep": "signing-rotate",
                        onclick: (event) => {
                          keysFor = { client, keys: list, reload: keys.reload };
                          now.checked = false;
                          describeRotation();
                          openDialog(rotating, event.currentTarget as HTMLElement);
                        },
                      },
                      "Rotate key",
                    ),
                    icons.key,
                  ),
                  button(
                    {
                      size: "sm",
                      variant: "danger",
                      "data-keep": "signing-remove",
                      onclick: (event) => {
                        keysFor = { client, keys: list, reload: keys.reload };
                        describeRemoval();
                        openDialog(removing, event.currentTarget as HTMLElement);
                      },
                    },
                    "Remove keys",
                  ),
                ),
            ),
            h("p", { class: "hv-sub" }, "For a leaked key, rotate with Switch now, then revoke the retiring key. Revoking ends every session pinned to it."),
            h(
              "div",
              { class: "hv-table-wrap" },
              stackedTable(h(
                "table",
                { class: "hv-table" },
                h("caption", { class: "hv-visually-hidden" }, `${client.name}'s signing keys`),
                h(
                  "thead",
                  null,
                  h(
                    "tr",
                    null,
                    ["key id", "status", "created", "sessions"].map((c) => h("th", { scope: "col" }, c)),
                    h("th", { scope: "col" }, h("span", { class: "hv-visually-hidden" }, "actions")),
                  ),
                ),
                h(
                  "tbody",
                  null,
                  list.map((key) =>
                    h(
                      "tr",
                      { "data-muted": key.status === "revoked" ? "true" : undefined },
                      h("th", { scope: "row", class: "hv-mono", title: key.kid }, shortKid(key.kid)),
                      h(
                        "td",
                        null,
                        h(
                          "span",
                          { class: "hv-inline" },
                          badge(key.status, KEY_TONES[key.status]),
                          key.status === "pending" && key.activatesAt && h("span", { class: "hv-sub" }, "takes over ", timestamp(key.activatesAt)),
                        ),
                      ),
                      h("td", null, timestamp(key.createdAt)),
                      h("td", { class: "hv-num" }, formatCount(key.sessionCount), key.status === "revoked" && h("span", { class: "hv-sub" }, " ended")),
                      h(
                        "td",
                        { class: "hv-cell-actions" },
                        editable &&
                          (key.status === "pending" || key.status === "retiring") &&
                          button(
                            {
                              size: "sm",
                              variant: "danger",
                              "aria-label": `Revoke key ${shortKid(key.kid)}`,
                              "data-keep": `signing-revoke-${key.kid}`,
                              onclick: (event) => {
                                keysFor = { client, keys: list, reload: keys.reload };
                                keyFor = key;
                                revokingKey.querySelector(".hv-dialog-title")!.textContent = `Revoke key ${shortKid(key.kid)}?`;
                                revokingKey.querySelector("[data-slot=text]")!.textContent = `It's unpublished now. ${
                                  key.sessionCount > 0
                                    ? `The ${plural(key.sessionCount, "session")} pinned to it end, and those people have to sign in again.`
                                    : "No sessions use it."
                                } This can't be undone.`;
                                openDialog(revokingKey, event.currentTarget as HTMLElement);
                              },
                            },
                            "Revoke",
                          ),
                      ),
                    ),
                  ),
                ),
              )),
            ),
          ),
        ];
      }
      redraw(
        slot,
        h(
          "div",
          { class: "hv-stack" },
          h(
            "p",
            { class: "hv-sub" },
            "With a signing key HappyView holds, this app signs in to people's PDSes as a confidential client rather than a public one.",
          ),
          refusal(failure),
          body,
        ),
      );
    }
    draw();
  }

  const pendingKey = () => keysFor?.keys.find((k) => k.status === "pending");
  function describeRotation(): void {
    const pending = pendingKey();
    const immediate = now.checked;
    rotating.querySelector(".hv-dialog-title")!.textContent = pending ? `Switch to pending key ${shortKid(pending.kid)}?` : "Rotate the signing key?";
    rotating.querySelector("[data-slot=text]")!.textContent = immediate
      ? `${pending ? "The pending key" : "A new key"} signs from now on. The current key moves to retiring and keeps its sessions until you revoke it.`
      : pending
        ? `It already takes over at ${pending.activatesAt ? new Date(pending.activatesAt).toLocaleTimeString() : "its set time"}, so there's nothing to rotate. Switch now only for a leaked key.`
        : "The new key takes over new sign-ins in about 75 minutes, once servers have seen it. Nobody is signed out.";
    rotating.querySelector<HTMLElement>("[data-slot=warning]")!.hidden = !immediate;
    const confirm = rotating.querySelector<HTMLButtonElement>("[data-confirm]")!;
    confirm.classList.toggle("hv-button--danger", immediate);
    confirm.classList.toggle("hv-button--primary", !immediate);
    confirm.querySelector(".hv-button-body > span:last-child")!.textContent = immediate ? "Switch now" : "Rotate key";
  }
  function describeRemoval(): void {
    if (!keysFor) return;
    const { client, keys } = keysFor;
    const live = liveKeys(keys);
    const sessions = live.reduce((sum, k) => sum + k.sessionCount, 0);
    redraw(
      removing.querySelector("[data-slot=text]")!,
      frag(
        h(
          "p",
          null,
          live.length === 1 ? "Its only key is unpublished now" : `All ${formatCount(live.length)} of its keys, the current one too, are unpublished now`,
          `, and ${client.name} stops being a confidential client. `,
          sessions > 0 ? `The ${plural(sessions, "session")} pinned to them end.` : "No sessions use them.",
        ),
        h(
          "p",
          { class: "hv-danger-text" },
          "While ",
          h("span", { class: "hv-mono" }, client.clientIdUrl),
          " still lists token_endpoint_auth_method, token_endpoint_auth_signing_alg and jwks_uri, servers find no keys and refuse the app outright. It's broken, not downgraded, until those fields go.",
        ),
        h("p", null, "This can't be undone. A key generated later is a new key."),
      ),
    );
  }

  now.addEventListener("input", describeRotation, { signal });
  rotating.addEventListener(
    "hv-dialog-close",
    () => {
      now.checked = false;
      describeRotation();
    },
    { signal },
  );
  rotating.setAttribute("aria-describedby", "api-signing-rotate-text");
  confirming(
    rotating,
    async () => {
      if (!keysFor) return;
      const result = await api.rotateClientSigningKey(keysFor.client.id, now.checked ? "immediate" : "staged");
      toast(rotationNote(result, keysFor.keys.find((k) => k.status === "current")?.kid));
      keysFor.reload();
    },
    { ready: () => !(pendingKey() && !now.checked) },
    signal,
  );
  confirming(
    revokingKey,
    async () => {
      if (!keysFor || !keyFor) return;
      const { sessionsDestroyed } = await api.revokeClientSigningKey(keysFor.client.id, keyFor.kid);
      toast(`Ended ${plural(sessionsDestroyed, "session")}.`);
      keysFor.reload();
    },
    {},
    signal,
  );
  confirming(
    removing,
    async () => {
      if (!keysFor) return;
      const { removed } = await api.removeClientSigningKeys(keysFor.client.id);
      toast(`Removed ${plural(removed, "key")}. Take the three fields out of ${keysFor.client.clientIdUrl}, or the app can't sign in.`);
      keysFor.reload();
    },
    {},
    signal,
  );
  confirming(
    revokingSecret,
    async () => {
      if (!secretFor) return;
      const result = await api.revokeClientSecret(secretFor.client.id, secretFor.secret.id);
      toast(`Revoked ${secretFor.secret.label}. ${secretsLeftNote(secretFor.client.name, result.activeSecrets)}`);
      secretFor.reload();
    },
    {},
    signal,
  );

  const stop = () => {
    open?.run.abort();
    open?.slot.replaceChildren();
    open = null;
  };
  signal.addEventListener("abort", stop);

  return {
    /** Shows `view` of `client` in `slot`, keeping a view already showing there. Stopping empties the slot. */
    show(client: ApiClient, view: Exclude<ClientView, "details">, editable: boolean, slot: HTMLElement): void {
      if (open && open.client.id === client.id && open.view === view && slot.firstElementChild) return;
      stop();
      const run = new AbortController();
      open = { client, view, run, slot };
      (view === "secrets" ? secrets : signing)(client, editable, slot, run.signal);
    },
    stop,
  };
}
