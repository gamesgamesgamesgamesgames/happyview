import { actorFor } from "../data/actors";
import type { AdminApi } from "../data/api";
import { h } from "../dom/h";
import { formatTimestamp } from "../format";
import { badge } from "../dom/bits";

/** An account's handle: the team's own first, then the instance's lookup, once per DID. */
export function handles(api: AdminApi): (did: string) => Promise<string | undefined> {
  const team = api.listTeam().catch(() => []);
  return (did) => team.then((members) => members.find((m) => m.did === did)?.handle ?? actorFor(api, did).then((actor) => actor.handle)).catch(() => undefined);
}

/**
 * Accounts by their handles: "@handle" with the DID on hover,
 * else the DID. The team's own handles first, then the instance's lookup,
 * once per DID.
 */
export function memberNames(api: AdminApi, signal: AbortSignal): (did: string) => HTMLSpanElement {
  const handle = handles(api);
  return (did) => {
    const shown = h("span", { class: "hv-mono hv-break" }, did);
    void handle(did).then((found) => {
      if (!found || signal.aborted) return;
      shown.className = "";
      shown.title = did;
      shown.textContent = `@${found}`;
    });
    return shown;
  };
}

/** "edited since deploy", saying when and by whom (core's EditedBadge): "@handle" once it resolves, else the DID. */
export function editedBadge(
  edited: { at: string; by: string } | null | undefined,
  handle: (did: string) => Promise<string | undefined>,
  signal: AbortSignal,
): HTMLSpanElement | null {
  if (!edited) return null;
  const when = formatTimestamp(edited.at);
  const said = h("span", { class: "hv-visually-hidden" }, `, ${when} by ${edited.by}`);
  const shown = h("span", { class: "hv-inline hv-layered", title: `Edited ${when} by ${edited.by}` }, badge("edited since deploy", "accent"), said);
  void handle(edited.by).then((found) => {
    if (!found || signal.aborted) return;
    shown.title = `Edited ${when} by @${found}`;
    said.textContent = `, ${when} by @${found}`;
  });
  return shown;
}
