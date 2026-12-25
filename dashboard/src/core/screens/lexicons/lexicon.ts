import { openDialog, type KeptPath } from "@happyview/design-system/behaviors";
import { lexiconTitle } from "../../data/nsid";
import { isLocked, type LexiconDetail, type RecordDeletion } from "../../data/types";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { h, redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { actionMenu, type ActionEntry } from "../../dom/menu";
import { headerPart } from "../../dom/pageHeader";
import { resource, staleNotice, viewState } from "../../dom/resource";
import { saveBar } from "../../dom/saveBar";
import { formatCount } from "../../format";
import { corePaths, LEXICON_TABS, resolveCoreRoute, type LexiconTab } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { editedBadge, handles } from "../../ui/memberName";
import { tabNav } from "../../ui/tabNav";
import { toast } from "../../ui/toasts";
import { mainRegion } from "../toolbar";
import { detailsTab } from "./detailsTab";
import { draftsFor, forget, reloaded, type LexiconDrafts } from "./drafts";
import { jsonPanel, type SaveLexicon } from "./lexiconEditor";
import { recordSheet } from "./recordSheet";
import { recordsTab } from "./recordsTab";
import { canPublishNow, deleteLexiconEffect, lexiconTabs, offersPublish, publishLabel, readOnlyReason, unpublishEffect } from "./rules";
import { takeAddedScript } from "../scripts/added";
import { scriptsTab } from "./scriptsTab";
import { settingsTab } from "./settingsTab";

/**
 * One lexicon: a tab each for its details, JSON, handlers, records,
 * publishing, and settings, each its own address. The JSON and settings
 * edits are held across the tabs, under one save bar and one guard.
 */
onInstance("[data-screen=lexicon]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const viewer = viewing(instance);
  // Records and scripts tabs read what the viewer may not.
  const tabsFor = (lexicon: LexiconDetail) =>
    lexiconTabs(lexicon).filter((t) => (t !== "records" || viewer.holds("records:read")) && (t !== "scripts" || viewer.holds("scripts:read")));
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const state = $<HTMLElement>("[data-slot=state]");
  const synced = $<HTMLElement>("[data-slot=synced]");
  const dropped = $<HTMLElement>("[data-slot=dropped]");
  if (route.screen === "redirect") {
    root.hidden = true;
    host().navigate(`${basePath}${route.to}`, { replace: true });
    return;
  }
  root.hidden = false;
  $<HTMLElement>("[data-slot=not-found]").hidden = route.screen === "lexicon" || route.screen === "record";
  if (route.screen !== "lexicon" && route.screen !== "record") {
    header.hidden = body.hidden = synced.hidden = dropped.hidden = true;
    return;
  }
  const { nsid } = route;
  const tab: LexiconTab = route.screen === "record" ? "records" : route.tab;
  const here: KeptPath = `${basePath}${corePaths.lexicon(nsid)}`;
  const handle = handles(api);
  const detail = resource(() => api.getLexicon(nsid), draw, signal, { basePath, key: `lexicon:${nsid}` });
  const deleting = $<HTMLDialogElement>("#lexicon-delete");
  const withRecords = $<HTMLInputElement>("[data-slot=with-records] input");
  let drafts: LexiconDrafts | undefined;
  let shown: LexiconDetail | undefined;
  let deletion: RecordDeletion | undefined;
  let started = false;
  const go = (to: LexiconTab) => host().navigate(`${basePath}${corePaths.lexicon(nsid, to)}`);

  const links = root.querySelectorAll<HTMLAnchorElement>("[data-tabs] a.hv-tab");
  LEXICON_TABS.forEach((key, i) => (links[i]!.dataset.path = corePaths.lexicon(nsid, key)));
  tabNav($("[data-tabs]"), basePath, corePaths.lexicon(nsid, tab));
  for (const panel of root.querySelectorAll<HTMLElement>("[data-panel]")) panel.hidden = panel.dataset.panel !== tab;
  const panel = $<HTMLElement>(`[data-panel="${tab}"]`);
  const added = tab === "scripts" && takeAddedScript() === nsid;

  const bar = saveBar(
    $("[data-slot=save-bar]"),
    {
      label: "Save settings",
      dialog: $<HTMLDialogElement>("#lexicon-unsaved"),
      // This lexicon's own pages (its tabs, a record's sheet) keep the edits.
      keep: [`${here}/*`],
      keepsDraft: true,
      onDiscard: () => discard(),
      onReview: () => {
        if (!drafts) return;
        drafts.json.setReviewing(!drafts.json.reviewing());
        if (tab !== "json") go("json");
      },
      onSave: () => {
        if (!drafts) return;
        const { settings, json } = drafts;
        drafts.settingsInSave = settings.dirty();
        if (settings.dirty()) void settings.save(() => drafts?.reload());
        // The JSON saves where its problems and the instance's answer show.
        if (json.dirty()) {
          void json.save(false, saveJson, settings.dirty());
          if (tab !== "json") go("json");
        }
      },
    },
    signal,
  );
  const discard = () => {
    drafts?.settings.discard();
    drafts?.json.discard();
  };

  const saveJson: SaveLexicon = async (json, publish) => {
    const result = await api.saveLexicon(json);
    let publishError: string | undefined;
    if (publish) {
      // The save stands whatever happens to the publish.
      try {
        const published = await api.publishLexicon(nsid);
        if (!published.ok) publishError = published.error;
      } catch (cause) {
        publishError = cause instanceof Error ? cause.message : "the instance didn't answer";
      }
    }
    drafts?.json.stored(JSON.stringify(json, null, 2));
    drafts?.reload();
    return { issues: result.issues, publishError };
  };

  const sync = () => {
    if (!drafts) return;
    const { json, settings } = drafts;
    const jsonDirty = json.dirty();
    const problems = jsonDirty ? json.problems() : 0;
    bar({
      label: jsonDirty ? "Save the lexicon" : "Save settings",
      review: jsonDirty ? { reviewing: json.reviewing(), disabled: problems > 0 } : undefined,
      dirty: settings.dirty() || jsonDirty,
      saving: settings.saving() || json.saving() !== null,
      saved: drafts.settingsInSave && settings.saved(),
      savedText: json.note() ?? "Saved.",
      error: jsonDirty && problems > 0 ? `${problems} ${problems === 1 ? "problem" : "problems"} to fix in the JSON` : (settings.error() ?? undefined),
      saveDisabled: jsonDirty ? problems > 0 : settings.invalid() !== null,
    });
  };

  /** Publish now, and Delete or Remove, where the lexicon allows them. */
  const actions = (lexicon: LexiconDetail) => {
    const items: ActionEntry[] = [];
    const publication = lexicon.publication;
    if (publication && offersPublish(publication) && lexicon.source !== "network" && viewer.holds("lexicons:publish")) {
      items.push({
        label: publishLabel(publication),
        disabled: !canPublishNow(publication),
        onSelect: async () => {
          try {
            const result = await api.publishLexicon(nsid);
            if (result.ok) toast("Published.");
            else toast(result.error, "error");
            detail.reload();
          } catch (cause) {
            toast(cause instanceof Error ? cause.message : "Couldn't publish.", "error");
          }
        },
      });
      if (publication.publishedAt && publication.canUnpublish !== false && ["current", "outdated", "moved"].includes(publication.status)) {
        items.push({ label: "Unpublish", onSelect: () => openUnpublish(publication) });
      }
    }
    if (lexicon.source === "network" && viewer.holds("lexicons:create")) {
      items.push({
        label: "Fetch from the network again",
        onSelect: async () => {
          try {
            await api.refetchNetworkLexicon(nsid);
            toast("Fetched again.");
            detail.reload();
          } catch (cause) {
            toast(cause instanceof Error ? cause.message : "Couldn't fetch it.", "error");
          }
        },
      });
    }
    // The instance refuses to delete what its own happyview.toml declares, and what a plugin owns.
    if (!isLocked(lexicon) && !lexicon.declared && lexicon.source !== "plugin" && viewer.holds("lexicons:delete")) {
      items.push({
        label: lexicon.source === "network" ? "Remove network lexicon" : "Delete lexicon",
        tone: "danger",
        onSelect: () => void openDelete(),
      });
    }
    return items;
  };

  /** Asks how many records there are, and whether they can go too, before the dialog opens. */
  const openDelete = async () => {
    deletion = undefined;
    if (shown?.type === "record" && viewer.holds("records:delete-collection") && viewer.holds("records:delete")) {
      deletion = await api.recordDeletion(nsid).catch(() => undefined);
    }
    deleteWords();
    openDialog(deleting, $<HTMLElement>("#lexicon-actions-button"));
  };

  /** The delete dialog's words follow the lexicon and whether its records go too. */
  const deleteWords = () => {
    if (!shown) return;
    const network = shown.source === "network";
    const records = shown.type === "record" && viewer.holds("records:delete-collection") && viewer.holds("records:delete") && deletion?.deletable !== false;
    if (!records) withRecords.checked = false;
    deleting.querySelector(".hv-dialog-title")!.textContent = network ? `Remove network lexicon ${shown.nsid}?` : `Delete ${shown.nsid}?`;
    $("[data-slot=effect]").textContent = deleteLexiconEffect(shown);
    $<HTMLElement>("[data-slot=with-records]").hidden = !records;
    const count = deletion?.count ?? shown.recordCount;
    $("[data-slot=records-label]").textContent = `Also delete its indexed records${count != null ? ` (${formatCount(count)})` : ""}`;
    $<HTMLElement>("[data-slot=kept]").hidden = !records || withRecords.checked;
    const refused = $<HTMLElement>("[data-slot=records-refused]");
    refused.textContent = deletion?.deletable === false ? (deletion.reason ?? "") : "";
    refused.hidden = !refused.textContent;
    const confirm = deleting.querySelector("[data-confirm] .hv-button-body > span:last-child") ?? deleting.querySelector("[data-confirm]")!;
    confirm.textContent = network ? (withRecords.checked ? "Remove and delete records" : "Remove lexicon") : withRecords.checked ? "Delete with its records" : "Delete lexicon";
  };
  withRecords.checked = false;
  withRecords.addEventListener("change", deleteWords, { signal });
  deleting.addEventListener("hv-dialog-close", () => ((withRecords.checked = false), deleteWords()), { signal });
  confirming(
    deleting,
    async () => {
      if (!shown) return;
      const { jobId } = await api.deleteLexicon(nsid, shown.source, { deleteRecords: withRecords.checked });
      // The lexicon is gone, and its unsaved edits with it: nothing to ask about.
      discard();
      forget(basePath, nsid);
      document.addEventListener("astro:page-load", () => mainRegion()?.focus({ preventScroll: true }), { once: true });
      host().navigate(`${basePath}${jobId ? corePaths.job(jobId) : corePaths.lexicons()}`, { force: true });
    },
    {},
    signal,
  );
  deleting.setAttribute("aria-describedby", "delete-lexicon-effect");

  const unpublishing = $<HTMLDialogElement>("#lexicon-unpublish");
  const openUnpublish = (publication: NonNullable<LexiconDetail["publication"]>) => {
    unpublishing.querySelector(".hv-dialog-title")!.textContent = `Unpublish ${nsid}?`;
    unpublishing.querySelector("[data-slot=effect]")!.textContent = unpublishEffect(publication);
    openDialog(unpublishing, $<HTMLElement>("#lexicon-actions-button"));
  };
  unpublishing.setAttribute("aria-describedby", "lexicon-unpublish-effect");
  confirming(
    unpublishing,
    async () => {
      await api.unpublishLexicon(nsid);
      toast("Unpublished.");
      detail.reload();
    },
    {},
    signal,
  );

  function start(lexicon: LexiconDetail): void {
    drafts = draftsFor(api, basePath, lexicon);
    const mine = drafts;
    mine.reload = detail.reload;
    signal.addEventListener("abort", () => {
      if (mine.reload === detail.reload) mine.reload = () => {};
    });
    drafts.listen(sync, signal);
    const tabs = tabsFor(lexicon);
    // A tab this type doesn't have (a stale link, say) opens Details.
    if (!tabs.includes(tab)) {
      host().navigate(here, { replace: true });
      return;
    }
    const editable = (lexicon.source === "manual" || (lexicon.source === "project" && !isLocked(lexicon))) && viewer.holds("lexicons:create");
    const publishes = lexicon.publication !== undefined && !["no_rule", "target_unavailable"].includes(lexicon.publication.status) && viewer.holds("lexicons:publish");
    if (tab === "json") {
      jsonPanel(
        panel,
        drafts.json,
        {
          readOnly: editable ? undefined : (readOnlyReason(lexicon) ?? "Changing a lexicon needs the lexicons:create permission."),
          publish: publishes ? () => void mine.json.save(true, saveJson) : undefined,
        },
        signal,
      );
    } else if (tab === "records") {
      recordsTab(panel, root, instance, drafts, () => shown!, signal);
      if (route.screen === "record") recordSheet(root, instance, route, signal);
    } else if (tab === "publishing" || tab === "settings") {
      settingsTab(panel, root, instance, drafts, () => shown!, tab === "publishing" ? "publishing" : "lexicon", signal);
    }
    sync();
  }

  function draw(): void {
    const loaded = detail.get();
    const waiting = viewState(loaded, "this lexicon", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw(state, waiting ?? staleNotice(loaded, detail.reload));
    if (loaded.status !== "ready") {
      synced.hidden = dropped.hidden = true;
      return;
    }
    const lexicon = loaded.data;
    shown = lexicon;
    if (drafts) reloaded(drafts, lexicon);
    $("[data-slot=title]").textContent = lexiconTitle(lexicon.nsid);
    $("[data-slot=nsid]").textContent = lexicon.nsid;
    redraw($("[data-slot=copy]"), copyButton($<HTMLTemplateElement>("template[data-copy]"), lexicon.nsid, "Copy NSID"));
    redraw($("[data-slot=meta]"), editedBadge(lexicon.editedSinceDeploy, handle, signal));
    const items = actions(lexicon);
    const actionSlot = $<HTMLElement>("[data-slot=actions]");
    headerPart(actionSlot, "actions").hidden = items.length === 0;
    const menu = actionMenu({ id: "lexicon-actions", label: "Actions", items, appearance: "button", into: actionSlot.querySelector<HTMLElement>("[data-hv-menu]") ?? undefined });
    if (!menu.isConnected) actionSlot.replaceChildren(menu);
    synced.hidden = !(lexicon.source === "project" && !isLocked(lexicon) && lexicon.editedSinceDeploy);
    const plugin = lexicon.plugin?.droppedAt ? lexicon.plugin.id : undefined;
    dropped.hidden = !plugin;
    redraw(
      dropped,
      plugin && [
        h("strong", null, `The ${plugin} plugin no longer ships this lexicon.`),
        " It stays in use until you keep or remove it on the ",
        h("a", { href: `${basePath}${corePaths.plugin(plugin)}` }, "plugin's page"),
        ".",
      ],
    );
    const tabs = tabsFor(lexicon);
    LEXICON_TABS.forEach((key, i) => (links[i]!.closest("li")!.hidden = !tabs.includes(key)));
    deleteWords();
    if (tab === "details") redraw(panel, detailsTab(lexicon, instance));
    else if (tab === "scripts") redraw(panel, scriptsTab(lexicon, basePath, added));
    if (!started) {
      started = true;
      start(lexicon);
    }
  }
  draw();
});
