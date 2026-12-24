import { openDialog } from "@happyview/design-system/behaviors";
import { AdminApiError } from "../../data/api";
import type { LinkedRepo } from "../../data/types";
import { badge, stacked, timestamp } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { ariaDisabled, button, emptyState, fact, frag, h, loading, redraw, skeleton } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { loadMore, pagedList } from "../../dom/paged";
import { failed, pending, resource } from "../../dom/resource";
import { onInstance } from "../../shell/instanceFrame";
import { accountChecker } from "../../ui/accountCheck";
import { listing } from "../../ui/listing";
import { applyList } from "@happyview/design-system/behaviors";
import { actorTypeahead } from "../../ui/typeahead";
import { formatCount } from "../../format";
import { focusToolbar } from "../toolbar";
import { scopeBuilder } from "./scopeBuilder";
import { grantName, INVITE_LIFETIMES, matchesRepo, REPO_FILTERS, REPO_SORTS, repoQuery, safeAuthorizeUrl, STATUS_LABELS, STATUS_TONES } from "./grants";

/**
 * Integrations › Linked Repos (GET /admin/linked-repos): grants to write to
 * other people's repos, which scripts use. A grant names an account (then
 * Authorize signs it in) or is open (then an invite assigns it). An invite's
 * link is shown once: only its hash is kept. A card opens its grant, with
 * its invites, in a sheet, and each card counts its open invite links.
 * Scopes can't change after a grant is made, so there's no edit.
 */
onInstance("[data-screen=linked-repos]", (root, { api, basePath }, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const add = $<HTMLButtonElement>("[data-action=add]");
  const toolbar = $<HTMLElement>("[data-slot=toolbar]");
  const panel = $<HTMLElement>("#repo-filters");
  const failure = $<HTMLElement>("[data-slot=failure]");
  const slot = $<HTMLElement>("[data-slot=list]");
  const moreSlot = $<HTMLElement>("[data-slot=more]");
  const sheet = $<HTMLDialogElement>("#repo-sheet");
  const adding = $<HTMLDialogElement>("#repo-add");
  const inviting = $<HTMLDialogElement>("#repo-invite");
  const minted = $<HTMLDialogElement>("#repo-minted");
  const deleting = $<HTMLDialogElement>("#repo-delete");
  const revoking = $<HTMLDialogElement>("#repo-revoke");
  const copy = $<HTMLTemplateElement>("template[data-copy]");
  const search = $<HTMLInputElement>("[data-hv-search] input");
  const reason = $<HTMLInputElement>("#repo-reason");
  const authorizeNow = adding.querySelector<HTMLButtonElement>("[data-action=authorize-now]")!;
  const scopes = scopeBuilder(adding.querySelector("[data-slot=scopes]")!, () => adding.dispatchEvent(new Event("input")));

  let query = "";
  let busy: string | null = null;
  let showingId: string | null = null;
  let inviteFor: LinkedRepo | null = null;
  let deleteFor: LinkedRepo | null = null;
  /** The grant this add dialog already made, so a failed sign-in or invite is retried without making another. */
  let made: LinkedRepo | null = null;
  let signingIn = false;
  let lifetime = INVITE_LIFETIMES[1]!.value;
  /** Bumped per grant when an invite is minted, so its open invites list reads again. */
  const generations = new Map<string, number>();
  let invites: { id: string; generation: number; run: AbortController; list: ReturnType<typeof resource<Awaited<ReturnType<typeof api.listLinkedRepoInvites>>>> } | null = null;
  let revokeId: string | null = null;
  /** Each grant's open invite links, read once per card it's shown on; null while it's read. */
  const inviteCounts = new Map<string, number | null>();

  const countInvites = (repos: LinkedRepo[]) => {
    for (const repo of repos) {
      if (inviteCounts.has(repo.id)) continue;
      inviteCounts.set(repo.id, null);
      api.listLinkedRepoInvites(repo.id).then(
        (list) => {
          if (signal.aborted) return;
          inviteCounts.set(repo.id, list.length);
          draw();
        },
        () => !signal.aborted && inviteCounts.delete(repo.id),
      );
    }
  };

  const controls = listing(
    root,
    "repo",
    { sort: "created", descending: true, filters: {} },
    (state) => {
      paging.ask(repoQuery(query, state));
      draw();
    },
    signal,
  );
  const paging = pagedList((q) => api.pageLinkedRepos(q), repoQuery("", controls.get()), () => draw(), signal, { basePath, key: "linked-repos" });

  search.addEventListener(
    "input",
    () => {
      query = search.value;
      paging.ask(repoQuery(query, controls.get()));
      draw();
    },
    { signal },
  );

  const say = (message: string | null) => {
    failure.textContent = message ?? "";
    failure.hidden = !message;
  };

  /** Sends a tab opened during the click (so it counts as the click's own) to the account's sign-in. */
  const signIn = async (id: string, tab: Window | null) => {
    try {
      const url = safeAuthorizeUrl(await api.authorizeLinkedRepo(id));
      if (tab) {
        tab.opener = null;
        tab.location.href = url;
      } else window.location.assign(url);
    } catch (cause) {
      tab?.close();
      throw cause;
    }
  };

  const authorize = async (repo: LinkedRepo) => {
    busy = repo.id;
    say(null);
    draw();
    try {
      await signIn(repo.id, window.open("", "_blank"));
    } catch (cause) {
      say(cause instanceof Error ? cause.message : "Authorization didn't start. Try again.");
    } finally {
      busy = null;
      draw();
    }
  };

  const actions = (repo: LinkedRepo, where: string) => {
    const name = grantName(repo);
    const named = Boolean(repo.did || repo.handle);
    const authorizing = busy === repo.id;
    const authorizeButton = button(
      { "aria-label": `Authorize ${name}`, "data-keep": `${where}-authorize-${repo.id}`, "data-needs": "linked-repos:create", onclick: () => !authorizing && void authorize(repo) },
      "Authorize",
    );
    loading(authorizeButton, authorizing);
    return [
      named && repo.status !== "active" && authorizeButton,
      button(
        {
          "aria-label": `Send an invite for ${name}`,
          "data-keep": `${where}-invite-${repo.id}`,
          "data-needs": "linked-repos:create",
          onclick: (event) => {
            inviteFor = repo;
            inviting.querySelector(".hv-dialog-title")!.textContent = `Send an invite for ${name}`;
            lifetime = INVITE_LIFETIMES[1]!.value;
            drawLifetime();
            openDialog(inviting, event.currentTarget as HTMLElement);
          },
        },
        "Invite",
      ),
      button(
        {
          variant: "danger",
          "aria-label": `Delete the grant for ${name}`,
          "data-keep": `${where}-delete-${repo.id}`,
          "data-needs": "linked-repos:delete",
          onclick: (event) => {
            deleteFor = repo;
            deleting.querySelector(".hv-dialog-title")!.textContent = `Delete the grant for ${name}?`;
            openDialog(deleting, event.currentTarget as HTMLElement);
          },
        },
        "Delete",
      ),
    ];
  };

  const row = (repo: LinkedRepo) => {
    const named = Boolean(repo.did || repo.handle);
    return h(
      "li",
      null,
      h(
        "article",
        { class: "hv-row" },
        h(
          "div",
          { class: "hv-row-main" },
          h(
            "div",
            { class: "hv-row-head" },
            h(
              "h2",
              { class: "hv-row-title" },
              h(
                "button",
                {
                  type: "button",
                  class: "hv-row-button",
                  "data-keep": `open-${repo.id}`,
                  onclick: (event) => {
                    showingId = repo.id;
                    drawSheet();
                    openDialog(sheet, event.currentTarget as HTMLElement);
                  },
                },
                named ? h("span", { class: "hv-mono" }, repo.handle ?? repo.did) : "Open grant",
              ),
              repo.handle && repo.did && h("span", { class: "hv-row-kicker hv-mono" }, repo.did),
            ),
            h("span", { class: "hv-inline" }, badge(STATUS_LABELS[repo.status] ?? repo.status, STATUS_TONES[repo.status] ?? "neutral")),
          ),
          h(
            "dl",
            { class: "hv-facts" },
            repo.reason && fact("reason", repo.reason, true),
            fact("scopes", h("span", { class: "hv-mono" }, repo.scopes), true),
            fact("last refreshed", repo.lastRefreshedAt ? timestamp(repo.lastRefreshedAt) : h("span", { class: "hv-muted" }, "never")),
            repo.lastError && fact("last error", h("span", null, repo.lastError), true),
            Boolean(inviteCounts.get(repo.id)) && fact("open invite links", h("span", { class: "hv-num" }, formatCount(inviteCounts.get(repo.id)!))),
          ),
          h("div", { class: "hv-row-foot" }, actions(repo, "row")),
        ),
      ),
    );
  };

  const clearAll = () => {
    query = "";
    search.value = "";
    search.dispatchEvent(new Event("input", { bubbles: true }));
    controls.set({ ...controls.get(), filters: {} });
    paging.ask(repoQuery("", controls.get()));
    draw();
  };

  const loaded = () => {
    const state = paging.get();
    return state.status === "ready" ? state.data : [];
  };
  const showing = () => loaded().find((r) => r.id === showingId) ?? null;

  function draw(): void {
    const state = paging.get();
    add.hidden = state.status === "error";
    toolbar.hidden = paging.empty() || state.status !== "ready";
    for (const range of panel.querySelectorAll<HTMLElement>("fieldset")) range.hidden = paging.paged();
    const shown = paging.paged()
      ? loaded()
      : applyList(
          loaded().filter((r) => matchesRepo(r, query)),
          controls.get(),
          REPO_SORTS,
          REPO_FILTERS,
          (a, b) => b.createdAt.localeCompare(a.createdAt),
        );
    redraw(
      slot,
      state.status === "loading"
        ? skeleton("Loading grants…", 3)
        : (pending(state, "linked repos", paging.reload, 3) ??
            (paging.empty()
              ? emptyState("No linked repos yet", h("p", null, "A grant lets this instance's scripts write to someone else's repo, with their sign-in."))
              : shown.length === 0
                ? h(
                    "div",
                    { class: "hv-state hv-state--empty" },
                    h("h2", { class: "hv-state-title" }, "No linked repos match"),
                    h("div", { class: "hv-state-action" }, button({ onclick: clearAll }, "Clear filters")),
                  )
                : h("ul", { class: "hv-rows", "data-wide": "grid", "aria-label": "Linked repos" }, shown.map(row)))),
    );
    redraw(moreSlot, loadMore(paging, "repo-more"));
    if (state.status === "ready") countInvites(shown);
    if (sheet.open) drawSheet();
  }

  const titles = sheet.querySelector<HTMLElement>(".hv-sheet-titles")!;
  const subtitle = titles.appendChild(h("p", { class: "hv-sub", hidden: true }));

  function drawSheet(): void {
    const repo = showing();
    const named = Boolean(repo?.did || repo?.handle);
    sheet.querySelector(".hv-dialog-title")!.textContent = repo ? (named ? (repo.handle ?? repo.did ?? "") : "Open grant") : "Linked repo";
    subtitle.textContent = repo?.handle && repo.did ? repo.did : "";
    subtitle.hidden = !subtitle.textContent;
    redraw($("#repo-sheet [data-slot=actions]"), repo && actions(repo, "sheet"));
    if (!repo) {
      redraw($("#repo-sheet [data-slot=body]"), null);
      return;
    }
    const facts = h(
      "dl",
      { class: "hv-facts hv-facts--two" },
      fact("status", badge(STATUS_LABELS[repo.status] ?? repo.status, STATUS_TONES[repo.status] ?? "neutral")),
      fact("scopes", h("span", { class: "hv-mono" }, repo.scopes), true),
      repo.reason && fact("reason", repo.reason, true),
      repo.lastError && fact("last error", h("span", null, repo.lastError), true),
      fact("created at", stacked(repo.createdAt)),
      fact("authorized at", repo.authorizedAt ? stacked(repo.authorizedAt) : h("span", { class: "hv-muted" }, "not yet")),
      repo.lastRefreshedAt && fact("refreshed", timestamp(repo.lastRefreshedAt, true)),
    );
    const body = $<HTMLElement>("#repo-sheet [data-slot=body]");
    const stack = body.querySelector<HTMLElement>(":scope > .hv-stack");
    if (stack?.dataset.repo === repo.id) {
      stack.firstElementChild!.replaceWith(facts);
      drawInvites(repo);
      return;
    }
    stopInvites();
    const details = h(
      "details",
      { class: "hv-disclosure" },
      h("summary", null, "Invites"),
      h("div", { class: "hv-slot", "data-slot": "invites" }),
    );
    details.addEventListener("toggle", () => (details.open ? drawInvites(repo) : stopInvites()), { signal });
    redraw(body, h("div", { class: "hv-stack", "data-repo": repo.id }, facts, details));
  }

  function stopInvites(): void {
    invites?.run.abort();
    invites = null;
  }

  function drawInvites(repo: LinkedRepo): void {
    const details = sheet.querySelector<HTMLDetailsElement>("details.hv-disclosure");
    if (!details?.open) return;
    const generation = generations.get(repo.id) ?? 0;
    if (!invites || invites.id !== repo.id || invites.generation !== generation) {
      stopInvites();
      const run = new AbortController();
      signal.addEventListener("abort", () => run.abort(), { signal: run.signal });
      invites = { id: repo.id, generation, run, list: resource(() => api.listLinkedRepoInvites(repo.id), () => drawInvites(repo), run.signal) };
    }
    const state = invites.list.get();
    const target = details.querySelector<HTMLElement>("[data-slot=invites]")!;
    if (state.status === "ready" && inviteCounts.get(repo.id) !== state.data.length) {
      inviteCounts.set(repo.id, state.data.length);
      draw();
    }
    if (state.status === "loading") return redraw(target, skeleton("Loading invites…", 1));
    if (state.status === "error") return redraw(target, failed("invites", state, invites.list.reload));
    redraw(
      target,
      state.data.length === 0
        ? h("p", { class: "hv-muted" }, "None outstanding.")
        : h(
            "ul",
            { class: "hv-invites", "aria-label": `Invites for ${grantName(repo)}` },
            state.data.map((invite) =>
              h(
                "li",
                { class: "hv-setting" },
                h("span", { class: "hv-setting-label hv-mono", title: invite.id }, `${invite.id.slice(0, 12)}…`),
                h(
                  "span",
                  { class: "hv-inline" },
                  h("span", { class: "hv-sub" }, "expires ", timestamp(invite.expiresAt, true)),
                  button(
                    {
                      variant: "danger",
                      "aria-label": `Revoke invite ${invite.id.slice(0, 12)}`,
                      "data-keep": `revoke-${invite.id}`,
                      "data-needs": "linked-repos:create",
                      onclick: (event) => {
                        revokeId = invite.id;
                        openDialog(revoking, event.currentTarget as HTMLElement);
                      },
                    },
                    "Revoke",
                  ),
                ),
              ),
            ),
          ),
    );
  }

  const drawLifetime = () =>
    redraw(
      inviting.querySelector("[data-slot=lifetime]")!,
      choiceMenu({
        id: "repo-lifetime",
        labelledby: "repo-lifetime-label",
        value: lifetime,
        options: INVITE_LIFETIMES,
        onSelect: (value) => (lifetime = value),
      }),
    );

  sheet.addEventListener(
    "hv-dialog-close",
    () => {
      showingId = null;
      stopInvites();
    },
    { signal },
  );

  const check = accountChecker(api, adding.querySelector("[data-slot=check]")!, () => adding.dispatchEvent(new Event("input")), signal);
  const typeahead = actorTypeahead(adding.querySelector("[data-typeahead]")!, { onInput: (value) => check.check(value) }, signal);
  const settled = () => check.state().state === "empty" || check.state().state === "confirmed";
  const ready = () => settled() && (made !== null || scopes.problem() === null);

  const syncAdding = () => {
    authorizeNow.hidden = made ? !made.did && !made.handle : check.state().state !== "confirmed";
    ariaDisabled(authorizeNow, !ready());
  };
  adding.addEventListener("input", syncAdding, { signal });
  add.addEventListener(
    "click",
    () => {
      scopes.reset();
      syncAdding();
      openDialog(adding, add);
    },
    { signal },
  );
  adding.addEventListener(
    "hv-dialog-close",
    () => {
      typeahead.set("");
      check.check("");
      if (made) paging.reload();
      made = null;
      signingIn = false;
    },
    { signal },
  );
  const grant = async () => {
    if (made) return made;
    const problem = scopes.problem();
    if (problem) throw new Error(problem);
    const found = check.state();
    if (found.state !== "empty" && found.state !== "confirmed") throw new Error("Wait for the account to be checked.");
    made = await api.createLinkedRepo({ handle: found.state === "confirmed" ? found.did : undefined, reason: reason.value.trim() || undefined, scopes: scopes.scopes() });
    return made;
  };
  const confirmAdd = adding.querySelector<HTMLButtonElement>("[data-confirm]")!;
  authorizeNow.addEventListener(
    "click",
    () => {
      signingIn = true;
      confirmAdd.click();
    },
    { signal },
  );
  confirming(
    adding,
    async () => {
      const now = signingIn;
      signingIn = false;
      const tab = now ? window.open("", "_blank") : null;
      loading(authorizeNow, now);
      try {
        const repo = await grant();
        if (now) {
          await signIn(repo.id, tab);
          return;
        }
        const invite = await api.mintLinkedRepoInvite(repo.id, Number(INVITE_LIFETIMES[1]!.value));
        showInvite(repo, invite);
      } catch (cause) {
        tab?.close();
        syncAdding();
        throw made ? new Error(`The grant was made, but ${cause instanceof Error ? cause.message : "the next step failed."} Try again to finish.`) : cause;
      } finally {
        loading(authorizeNow, false);
      }
    },
    { ready },
    signal,
  );

  /** The minted link, shown once the dialog that asked for it has closed. */
  function showInvite(repo: LinkedRepo, invite: { url: string; expiresAt: string }, from: HTMLDialogElement = adding) {
    generations.set(repo.id, (generations.get(repo.id) ?? 0) + 1);
    inviteCounts.delete(repo.id);
    draw();
    minted.querySelector(".hv-dialog-title")!.textContent = `The invite for ${grantName(repo)}`;
    redraw(
      minted.querySelector("[data-slot=invite]")!,
      frag(h("p", { class: "hv-secret" }, h("span", null, invite.url), copyButton(copy, invite.url, "Copy the invite link")), h("p", { class: "hv-sub" }, "Expires ", timestamp(invite.expiresAt))),
    );
    from.addEventListener("hv-dialog-close", () => openDialog(minted), { once: true, signal });
  }

  confirming(
    inviting,
    async () => {
      if (!inviteFor) return;
      showInvite(inviteFor, await api.mintLinkedRepoInvite(inviteFor.id, Number(lifetime)), inviting);
    },
    {},
    signal,
  );
  minted.setAttribute("aria-describedby", "repo-minted-note");
  minted.addEventListener(
    "hv-dialog-close",
    () => {
      redraw(minted.querySelector("[data-slot=invite]")!, null);
      paging.reload();
      if (sheet.open) drawSheet();
    },
    { signal },
  );

  confirming(
    deleting,
    async () => {
      if (!deleteFor) return;
      await api.deleteLinkedRepo(deleteFor.id);
      // Close its sheet first: it showed what's now gone, and its focus has to go back to the page.
      if (sheet.open) sheet.close();
      paging.reload();
    },
    { after: focusToolbar },
    signal,
  );

  confirming(
    revoking,
    async () => {
      if (!revokeId || !invites) return;
      try {
        await api.revokeLinkedRepoInvite(invites.id, revokeId);
      } catch (cause) {
        // Used, expired, or already revoked: it doesn't work any more either way.
        if (!(cause instanceof AdminApiError && cause.kind === "not-found")) throw cause;
      }
      invites.list.reload();
    },
    { after: () => sheet.querySelector("summary") },
    signal,
  );

  draw();
});
