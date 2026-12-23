import { openDialog } from "@happyview/design-system/behaviors";
import { confirming } from "../../dom/confirm";
import { h, redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { choiceMenu } from "../../dom/menu";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { listField } from "../../ui/listField";
import { inBatches, knownExecutor, ownerName, parseAccounts, storeOwned } from "./backfill";

type Load = "loading" | "ready" | "error";

/**
 * Start a backfill job (POST /admin/backfill), then open it. Leaving the
 * collection or the accounts empty backfills all of them, as the API does.
 * Start waits until it's known who backfills the chosen collections: on a
 * store tenant the network store backfills them whole, and this would fetch
 * nothing.
 */
export function startDialog(root: HTMLElement, { api, basePath }: CoreInstance, opener: HTMLButtonElement, started: () => void, signal: AbortSignal): void {
  const dialog = root.querySelector<HTMLDialogElement>("#job-start")!;
  const pick = dialog.querySelector<HTMLElement>("[data-slot=collection]")!;
  const notice = dialog.querySelector<HTMLElement>("[data-slot=owner]")!;
  let collection = "";
  let records: string[] = [];
  let lexicons: Load = "loading";
  let executors: Load = "ready";
  let owner: string | null = null;
  let asked = 0;

  const accounts = listField({
    label: "accounts",
    help: "DIDs or handles. None finds every account through the relay. Paste a list to add several.",
    itemLabel: (i) => `Account ${i + 1}`,
    placeholder: "did:plc:… or alice.example.com",
    split: { newlines: true, commas: true, spaces: true },
  });
  redraw(dialog.querySelector("[data-slot=accounts]")!, accounts.element);

  const chosen = () => (collection ? [collection] : records);
  const checking = () => (chosen().length > 0 && executors === "loading") || (!collection && lexicons === "loading");
  const show = () => {
    notice.hidden = owner === null;
    notice.replaceChildren(
      ...(owner === null
        ? []
        : [
            `${ownerName(owner)} already backfills `,
            collection ? h("span", { class: "hv-mono" }, collection) : "every collection here",
            " whole, so this backfill wouldn't fetch anything. Its own backfill jobs are in the list.",
          ]),
    );
    dialog.dispatchEvent(new Event("input"));
  };
  const drawPick = () =>
    redraw(
      pick,
      choiceMenu({
        id: "job-collection",
        labelledby: "job-collection-label",
        value: collection,
        options: [{ value: "", label: "Every collection" }, ...records.map((nsid) => ({ value: nsid, label: nsid }))],
        onSelect: (value) => {
          collection = value;
          ask();
        },
      }),
    );
  // Four at a time, so "Every collection" doesn't send one request per collection at once.
  const ask = () => {
    const mine = ++asked;
    owner = null;
    const nsids = chosen();
    executors = nsids.length ? "loading" : "ready";
    show();
    if (!nsids.length) return;
    void inBatches(nsids, 4, (nsid) => knownExecutor(api, nsid)).then((answers) => {
      if (mine !== asked || signal.aborted) return;
      owner = storeOwned(answers);
      executors = "ready";
      show();
    });
  };

  drawPick();
  opener.addEventListener(
    "click",
    () => {
      collection = "";
      records = [];
      lexicons = "loading";
      drawPick();
      ask();
      openDialog(dialog, opener);
      // Loaded when the dialog opens, not on every visit to Jobs.
      const mine = asked;
      api.listLexicons().then(
        (list) => {
          if (signal.aborted || mine !== asked || !dialog.open) return;
          records = list
            .filter((l) => l.type === "record")
            .map((l) => l.nsid)
            .sort();
          lexicons = "ready";
          drawPick();
          ask();
        },
        () => {
          if (signal.aborted || mine !== asked) return;
          lexicons = "error";
          show();
        },
      );
    },
    { signal },
  );
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      asked++;
      collection = "";
      owner = null;
      accounts.set([""]);
      show();
    },
    { signal },
  );
  confirming(
    dialog,
    async () => {
      const dids = parseAccounts(accounts.get().join("\n"));
      const { jobId } = await api.startBackfill({ collection: collection || undefined, dids: dids.length ? dids : undefined });
      started();
      host().navigate(`${basePath}${corePaths.job(jobId)}`);
    },
    { ready: () => owner === null && !checking() },
    signal,
  );
}
