import { isNsid } from "../../data/validate";
import { h } from "../../dom/h";
import { corePaths } from "../../routes";

const ADDED_KEY = "hv-added-script";

/** The lexicon a script form was opened from (`?lexicon=`), to go back to it. Only an NSID, so it can't send anyone elsewhere. */
export function returnLexicon(search = location.search): string | null {
  const nsid = new URLSearchParams(search).get("lexicon");
  return nsid && isNsid(nsid) ? nsid : null;
}

/** Remembers a just-added record script's collection for the page the save lands on. */
export function noteAddedScript(id: string): void {
  const [trigger, nsid] = [id.slice(0, id.indexOf(":")), id.slice(id.indexOf(":") + 1)];
  if (!trigger.startsWith("record.") || !nsid) return;
  try {
    sessionStorage.setItem(ADDED_KEY, nsid);
  } catch {
    // Only a suggestion.
  }
}

/**
 * After a record script is added: records already here came in before it,
 * and it doesn't run over them until a backfill does. Not shown when the
 * collection is known to be empty.
 */
export function backfillHint(nsid: string, recordCount: number | undefined, basePath: string): HTMLElement | null {
  if (recordCount === 0) return null;
  return h(
    "p",
    { class: "hv-notice", role: "status" },
    h("a", { href: `${basePath}${corePaths.jobs()}?collection=${encodeURIComponent(nsid)}` }, "Start a backfill"),
    " to run the new script over records already here.",
  );
}

/** The collection a record script was just added to, once: reading it forgets it. */
export function takeAddedScript(): string | null {
  try {
    const nsid = sessionStorage.getItem(ADDED_KEY);
    sessionStorage.removeItem(ADDED_KEY);
    return nsid;
  } catch {
    return null;
  }
}
