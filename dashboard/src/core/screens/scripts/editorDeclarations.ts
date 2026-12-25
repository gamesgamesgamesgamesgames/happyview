import { AdminApiError, type AdminApi } from "../../data/api";
import type { DeclarationFile } from "../../data/types";

/**
 * Everything HappyView-specific the script editor knows comes from here: the
 * declarations the instance's interpreter renders from its installed
 * libraries, its lexicons, ctx and the events (GET /admin/editor/declarations).
 * There is no built-in list of HappyView APIs to fall back on.
 */

/** Languages whose interpreter renders declarations an editor reads. */
const TYPED = new Set(["lua", "typescript", "javascript"]);

/** One empty list, so an editor watching the result sees no change. */
const NONE: DeclarationFile[] = [];

type Entry = { files: DeclarationFile[]; pending?: Promise<DeclarationFile[]> };

/** Per instance and language: the last rendering, and the request in flight, which editors opening together share. */
const cache = new WeakMap<AdminApi, Map<string, Entry>>();

function entryFor(api: AdminApi, language: string): Entry {
  let byLanguage = cache.get(api);
  if (!byLanguage) cache.set(api, (byLanguage = new Map()));
  let entry = byLanguage.get(language);
  if (!entry) byLanguage.set(language, (entry = { files: NONE }));
  return entry;
}

/** What the editor can show before the fresh answer arrives: the last rendering, or none. */
export function lastDeclarations(api: AdminApi, language: string): DeclarationFile[] {
  return cache.get(api)?.get(language)?.files ?? NONE;
}

/**
 * Ask again, as every editor does when it opens, so a library or lexicon installed since shows up.
 * The adapter revalidates against the ETag, so an unchanged rendering costs a 304. A 404 (no
 * interpreter for the language, or a release before 3.0.0-alpha.34) means none; any other failure
 * keeps the last rendering, or none.
 */
export function loadDeclarations(api: AdminApi, language: string): Promise<DeclarationFile[]> {
  const entry = entryFor(api, language);
  entry.pending ??= api
    .getEditorDeclarations(language)
    .then(
      // An unchanged rendering keeps its old list, so editors don't redo their completion data.
      (files) => (entry.files = JSON.stringify(files) === JSON.stringify(entry.files) ? entry.files : files),
      (cause: unknown) => {
        if (cause instanceof AdminApiError && cause.status === 404) entry.files = NONE;
        return entry.files;
      },
    )
    .finally(() => {
      entry.pending = undefined;
    });
  return entry.pending;
}

/** The declarations for a script editor's language: the last rendering at once, then the fresh one. The returned function stops following. */
export function followDeclarations(api: AdminApi, language: string, apply: (files: DeclarationFile[]) => void): () => void {
  if (!TYPED.has(language)) {
    apply(NONE);
    return () => {};
  }
  apply(lastDeclarations(api, language));
  let live = true;
  void loadDeclarations(api, language).then((files) => live && apply(files));
  return () => {
    live = false;
  };
}
