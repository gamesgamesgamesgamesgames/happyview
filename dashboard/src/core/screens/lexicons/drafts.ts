import type { AdminApi } from "../../data/api";
import type { LexiconDetail, RecordQuery } from "../../data/types";
import { firstPage, type Paging } from "../../dom/pager";
import { jsonDraft, type JsonDraft } from "./lexiconEditor";
import { NO_RECORD_FILTERS, sameSettings, settingsPatch, toSettingsDraft, type RecordDraft, type SettingsDraft } from "./rules";

/** The lexicon's settings as they're edited on Publishing and Settings: one draft, one Save. */
function settingsDraft(api: AdminApi, first: LexiconDetail, changed: () => void) {
  let lexicon = first;
  let draft = toSettingsDraft(first);
  let baseline = draft;
  let saving = false;
  let saved = false;
  let error: string | null = null;
  const patch = () => settingsPatch(lexicon, draft);
  return {
    draft: () => draft,
    dirty: () => !sameSettings(draft, baseline),
    invalid: () => {
      const next = patch();
      return "error" in next ? next.error : null;
    },
    saving: () => saving,
    saved: () => saved,
    error: () => error,
    edit(change: (d: SettingsDraft) => SettingsDraft) {
      saved = false;
      draft = change(draft);
      changed();
    },
    discard() {
      draft = baseline;
      error = null;
      changed();
    },
    /** New stored settings: an unsaved draft survives them. */
    reloaded(next: LexiconDetail) {
      lexicon = next;
      const fresh = toSettingsDraft(next);
      if (sameSettings(draft, baseline)) draft = fresh;
      baseline = fresh;
    },
    async save(onSaved: () => void) {
      const sending = patch();
      if ("error" in sending) return;
      saving = true;
      error = null;
      changed();
      try {
        await api.updateLexiconSettings(lexicon.nsid, sending);
        baseline = draft;
        saved = true;
        onSaved();
      } catch (cause) {
        const message = cause instanceof Error ? cause.message : "Couldn't save.";
        // Re-following a network lexicon fetches its schema from its authority again.
        error = lexicon.source === "network" ? `${message} Changing its indexing fetches its schema from the network again; if its authority isn't answering, try later.` : message;
      } finally {
        saving = false;
        changed();
      }
    },
  };
}

export type RecordsView = {
  paging: Paging;
  filters: RecordQuery;
  draft: RecordDraft;
  panel: boolean;
};

export type LexiconDrafts = {
  json: JsonDraft;
  settings: ReturnType<typeof settingsDraft>;
  /** Whether the bar's last save sent the settings: only then does the bar say how it went. */
  settingsInSave: boolean;
  /** The records tab's paging and filters, kept while a record's sheet opens over it. */
  records: RecordsView;
  /** Reads the lexicon again, on whichever of its pages is showing. */
  reload: () => void;
  listen(listener: () => void, signal: AbortSignal): void;
  changed(): void;
};

const store = new Map<string, LexiconDrafts>();
let showing: string | null = null;
if (typeof document !== "undefined") {
  document.addEventListener("astro:page-load", () => {
    if (!document.querySelector("[data-screen=lexicon]")) showing = null;
  });
}

export const freshRecords = (): RecordsView => ({ paging: firstPage(), filters: {}, draft: NO_RECORD_FILTERS, panel: false });

/**
 * A lexicon's unsaved edits, held across its tabs (each its own page) until
 * they're saved or discarded. Its records' paging and filters last while
 * its pages show, and start over once another lexicon's page has.
 */
export function draftsFor(api: AdminApi, basePath: string, lexicon: LexiconDetail): LexiconDrafts {
  const key = `${basePath} ${lexicon.nsid}`;
  let drafts = store.get(key);
  if (!drafts) {
    const listeners = new Set<() => void>();
    const changed = () => listeners.forEach((listener) => listener());
    const json = jsonDraft(JSON.stringify(lexicon.json, null, 2), { expectedId: lexicon.nsid });
    drafts = {
      json,
      settings: settingsDraft(api, lexicon, changed),
      settingsInSave: false,
      records: freshRecords(),
      reload: () => {},
      listen(listener, signal) {
        listeners.add(listener);
        json.listen(listener, signal);
        signal.addEventListener("abort", () => listeners.delete(listener));
      },
      changed,
    };
    store.set(key, drafts);
  }
  if (showing !== key) drafts.records = freshRecords();
  showing = key;
  return drafts;
}

/** The lexicon read again: its JSON and settings follow it, unless they've been changed. */
export function reloaded(drafts: LexiconDrafts, lexicon: LexiconDetail): void {
  drafts.settings.reloaded(lexicon);
  drafts.json.reloaded(JSON.stringify(lexicon.json, null, 2));
  drafts.changed();
}

/** Forgets a lexicon's drafts, once it's gone. */
export function forget(basePath: string, nsid: string): void {
  store.delete(`${basePath} ${nsid}`);
}
