import { openDialog } from "@happyview/design-system/behaviors";
import { AdminApiError, type AdminApi } from "../../data/api";
import type { AccessGrant, AccountSpaceRecord, GrantScope, InspectorStatus, SpaceRecord } from "../../data/types";
import { stacked } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { errorWords } from "../../dom/errors";
import { button, fact, h, loading, redraw, type Child } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { formatBytes } from "../../format";
import { corePaths } from "../../routes";
import { toast } from "../../ui/toasts";
import { asDownload, blobCids, durationLabel, grantDurations, previewType, timeLeft } from "./inspector";

export type GrantState = { status: "loading" } | { status: "ready"; grant: AccessGrant | null } | { status: "error"; error: unknown };

export type GrantWatch = {
  get(): GrantState;
  set(grant: AccessGrant | null): void;
  /** The server refused a read for want of a grant: whatever this page held has ended. */
  drop(): void;
  /** Ends the grant shown, then looks again, since another may still cover the page. */
  end(api: AdminApi): Promise<void>;
  reload(): void;
};

export const grantRequired = (cause: unknown) => cause instanceof AdminApiError && cause.code === "SpaceAccessGrantRequired";

/**
 * The viewer's grant over a space or an account, as `load` finds it. While
 * there is one, `tick` runs each second for the countdown, and the grant is
 * dropped here the moment it expires; the server enforces the same expiry.
 */
export function grantWatch(load: () => Promise<AccessGrant | null>, { changed, tick }: { changed: () => void; tick: (left: number) => void }, signal: AbortSignal): GrantWatch {
  let state: GrantState = { status: "loading" };
  let generation = 0;
  let timer: ReturnType<typeof setInterval> | undefined;
  const show = (next: GrantState) => {
    if (signal.aborted) return;
    state = next;
    clearInterval(timer);
    timer = undefined;
    if (next.status === "ready" && next.grant) {
      const expires = Date.parse(next.grant.expiresAt);
      timer = setInterval(() => {
        const left = expires - Date.now();
        if (left > 0) return tick(left);
        generation += 1;
        show({ status: "ready", grant: null });
      }, 1000);
    }
    changed();
  };
  const reload = () => {
    const mine = (generation += 1);
    load().then(
      (grant) => mine === generation && show({ status: "ready", grant }),
      (error) => mine === generation && show({ status: "error", error }),
    );
  };
  signal.addEventListener("abort", () => clearInterval(timer));
  reload();
  return {
    get: () => state,
    reload,
    set(grant) {
      generation += 1;
      show({ status: "ready", grant });
    },
    drop() {
      generation += 1;
      show({ status: "ready", grant: null });
    },
    async end(api) {
      if (state.status !== "ready" || !state.grant) return;
      await api.endAccess(state.grant.id);
      generation += 1;
      show({ status: "ready", grant: null });
      reload();
    },
  };
}

/** Who the grant is for, its reason and time left, and End access. */
export function grantNotice(grant: AccessGrant, name: (did: string) => Node, end: () => Promise<void>): HTMLElement {
  const ending = button(
    {
      size: "sm",
      onclick: async () => {
        loading(ending, true);
        try {
          await end();
        } catch (cause) {
          loading(ending, false);
          toast(`Couldn't end access: ${cause instanceof Error ? cause.message : "try again."}`, "error");
        }
      },
    },
    "End access",
  );
  return h(
    "section",
    { class: "hv-notice hv-banner", "data-tone": "warning", "aria-label": "Access" },
    h(
      "div",
      null,
      h("p", null, h("strong", null, grant.scope === "space" ? "Access to this space" : ["Access to ", name(grant.target), " in every space"]), " · ", h("span", { class: "hv-num", "data-slot": "left" }, timeLeft(Date.parse(grant.expiresAt) - Date.now()))),
      h("p", { class: "hv-sub hv-break" }, grant.reason),
    ),
    h("div", { class: "hv-section-actions" }, ending),
  );
}

export const showTimeLeft = (root: Element, left: number) => {
  const slot = root.querySelector("[data-slot=left]");
  if (slot) slot.textContent = timeLeft(left);
};

export type ScopeOption = { scope: GrantScope; target: string; label: Child };

/**
 * The Request access dialog: what to read (when there's a choice), why, and
 * for how long. The grant comes back to `onGranted`.
 */
export function accessDialog(dialog: HTMLDialogElement, api: AdminApi, signal: AbortSignal) {
  const reason = dialog.querySelector<HTMLTextAreaElement>("textarea")!;
  const scopeSet = dialog.querySelector<HTMLFieldSetElement>("[data-slot=scopes]")!;
  const durationSlot = dialog.querySelector<HTMLElement>("[data-slot=duration]")!;
  let scopes: ScopeOption[] = [];
  let chosen = 0;
  let minutes = 60;
  let granted: (grant: AccessGrant) => void = () => {};
  confirming(
    dialog,
    async () => {
      const option = scopes[chosen]!;
      granted(await api.requestAccess({ scope: option.scope, target: option.target, reason: reason.value.trim(), minutes }));
    },
    { ready: () => reason.value.trim() !== "" },
    signal,
  );
  return (opener: HTMLElement, { options, inspector, onGranted }: { options: ScopeOption[]; inspector: InspectorStatus; onGranted: (grant: AccessGrant) => void }) => {
    scopes = options;
    chosen = 0;
    minutes = inspector.defaultMinutes;
    granted = onGranted;
    reason.value = "";
    scopeSet.hidden = options.length < 2;
    redraw(
      scopeSet.querySelector("[data-slot=scope-list]")!,
      options.map((option, i) => {
        const id = `${dialog.id}-scope-${i}`;
        return h(
          "div",
          { class: "hv-choice" },
          h("input", { type: "radio", id, name: `${dialog.id}-scope`, checked: i === 0, onchange: () => (chosen = i) }),
          h("span", { class: "hv-choice-text" }, h("label", { for: id, class: "hv-setting-label" }, option.label)),
        );
      }),
    );
    const durations = () =>
      redraw(
        durationSlot,
        choiceMenu({
          id: `${dialog.id}-duration`,
          labelledby: `${dialog.id}-duration-label`,
          options: grantDurations(inspector.maxMinutes).map((d) => ({ value: String(d), label: durationLabel(d) })),
          value: String(minutes),
          onSelect: (value) => {
            minutes = Number(value);
            durations();
          },
        }),
      );
    durations();
    openDialog(dialog, opener);
  };
}

const isAccountRecord = (record: SpaceRecord): record is AccountSpaceRecord => "spaceId" in record;

/**
 * A record read under a grant, in a sheet: where it's from, its blobs, and
 * its JSON. A blob is fetched only when asked for, since each read is logged.
 */
export function recordSheet(dialog: HTMLDialogElement, { api, basePath, name, copy }: { api: AdminApi; basePath: string; name: (did: string) => Node; copy: HTMLTemplateElement }, signal: AbortSignal) {
  const urls: string[] = [];
  const release = () => urls.splice(0).forEach((url) => URL.revokeObjectURL(url));
  dialog.addEventListener("hv-dialog-close", release, { signal });
  signal.addEventListener("abort", release);
  const $ = <E extends Element>(selector: string) => dialog.querySelector<E>(selector)!;

  const blobRow = (spaceId: string, cid: string) => {
    const result = h("span", { class: "hv-setting-value" });
    const open = button(
      {
        size: "sm",
        onclick: async () => {
          loading(open, true);
          try {
            const blob = await api.spaceBlob(spaceId, cid);
            const url = URL.createObjectURL(asDownload(blob));
            urls.push(url);
            const save = h("a", { href: url, download: cid }, "Save");
            redraw(result, [h("span", { class: "hv-sub" }, `${blob.type || "unknown type"} · ${formatBytes(blob.size)}`), " ", save]);
            const preview = previewType(blob.type);
            if (preview) {
              const shown = URL.createObjectURL(new Blob([blob], { type: preview }));
              urls.push(shown);
              row.after(h("img", { class: "hv-blob-preview", src: shown, alt: `Blob ${cid}` }));
            }
          } catch (cause) {
            loading(open, false);
            redraw(result, [h("span", { class: "hv-danger-text" }, errorWords(cause)), " ", open]);
          }
        },
      },
      "Open",
    );
    result.append(open);
    const row = h("div", { class: "hv-setting" }, h("span", { class: "hv-setting-label hv-mono hv-break" }, cid), result);
    return row;
  };

  return (record: SpaceRecord | AccountSpaceRecord, spaceId: string, opener?: HTMLElement) => {
    release();
    $(".hv-dialog-title").textContent = `Record ${record.rkey}`;
    const uri = $(".hv-sheet-titles .hv-sub");
    uri.className = "hv-sub hv-mono hv-break";
    uri.textContent = record.uri;
    const blobs = blobCids(record.value);
    redraw(
      $("[data-slot=facts]"),
      h(
        "dl",
        { class: "hv-facts" },
        fact("author", name(record.did)),
        fact("collection", h("span", { class: "hv-mono" }, record.collection)),
        isAccountRecord(record) && fact("space", h("a", { class: "hv-mono hv-break", href: `${basePath}${corePaths.space(record.spaceId)}` }, record.spaceUri), true),
        fact("cid", [h("span", { class: "hv-mono hv-break" }, record.cid), " ", copyButton(copy, record.cid, "Copy CID")], true),
        fact("indexed at", stacked(record.indexedAt)),
      ),
    );
    $<HTMLElement>("[data-slot=blobs]").hidden = blobs.length === 0;
    redraw(
      $("[data-slot=blob-list]"),
      blobs.map((cid) => blobRow(spaceId, cid)),
    );
    redraw($("[data-slot=json]"), codeView(JSON.stringify(record.value, null, 2), "Record JSON"));
    openDialog(dialog, opener);
  };
}
