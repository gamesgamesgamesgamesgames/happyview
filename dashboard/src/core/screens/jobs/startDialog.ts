import { openDialog } from "@happyview/design-system/behaviors";
import type { BackfillSource, CollectionSummary } from "../../data/api";
import { confirming } from "../../dom/confirm";
import { h, redraw } from "../../dom/h";
import { host, policy } from "../../dom/host";
import { choiceMenu } from "../../dom/menu";
import { formatTimestamp } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { listField } from "../../ui/listField";
import { coveredBackfill, inBatches, knownExecutor, parseAccounts, storeOwned } from "./backfill";
import { summaryParts } from "./backfillRules";

type Load = "loading" | "ready" | "error";
type Source = BackfillSource | "default";

const SOURCE_HELP: Record<Source, string> = {
  default: "The instance's default source: crawl, unless it's set otherwise.",
  replay: "Reads the Jetstream archive. Needs Jetstream v2, and can miss an account's oldest records.",
  crawl: "Lists accounts from the relay and fetches each data server.",
};

/**
 * Start a backfill job (POST /admin/backfill), then open it. Leaving the
 * collection or the accounts empty backfills all of them, as the API does;
 * the instance resolves handles itself. Start waits until it's known who
 * backfills the chosen collections: where another source (the network
 * store) backfills them whole, the records come from there, and a host that
 * refuses such a backfill keeps Start off. Otherwise the source is a
 * choice: replay or crawl, or the instance's default. Account backfills
 * always crawl.
 */
export function startDialog(root: HTMLElement, { api, basePath }: CoreInstance, opener: HTMLButtonElement, started: () => void, signal: AbortSignal): { open: (collection?: string) => void } {
  const dialog = root.querySelector<HTMLDialogElement>("#job-start")!;
  const pick = dialog.querySelector<HTMLElement>("[data-slot=collection]")!;
  const notice = dialog.querySelector<HTMLElement>("[data-slot=owner]")!;
  const sourceField = dialog.querySelector<HTMLElement>("[data-slot=source-field]")!;
  let collection = "";
  let records: string[] = [];
  let lexicons: Load = "loading";
  let executors: Load = "ready";
  let owner: string | null = null;
  let summary: CollectionSummary | null = null;
  let source: Source = "default";
  let asked = 0;

  const accounts = listField({
    label: "accounts",
    help: "DIDs or handles. None finds every account through the relay. Paste a list to add several.",
    itemLabel: (i) => `Account ${i + 1}`,
    placeholder: "did:plc:… or alice.example.com",
    split: { newlines: true, commas: true, spaces: true },
  });
  redraw(dialog.querySelector("[data-slot=accounts]")!, accounts.element);

  const typedAccounts = () => parseAccounts(accounts.get().join("\n"));
  const chosen = () => (collection ? [collection] : records);
  const checking = () => (chosen().length > 0 && executors === "loading") || (!collection && lexicons === "loading");
  const covered = () =>
    owner === null
      ? null
      : coveredBackfill(
          owner,
          collection ? h("span", { class: "hv-mono" }, collection) : "every collection here",
          policy().refuseCoveredBackfills,
          summary ? summaryParts(summary, formatTimestamp) : [],
        );
  const chosenSource = (): Source => (source === "replay" && typedAccounts().length > 0 ? "default" : source);
  const drawSource = () => {
    // Records come from the executor whatever source is asked for.
    sourceField.hidden = owner !== null;
    const forAccounts = typedAccounts().length > 0;
    redraw(
      dialog.querySelector("[data-slot=source]")!,
      choiceMenu({
        id: "job-source",
        labelledby: "job-source-label",
        value: chosenSource(),
        options: [
          { value: "default", label: "Default" },
          ...(forAccounts ? [] : [{ value: "replay", label: "Replay from Jetstream" }]),
          { value: "crawl", label: "Crawl data servers" },
        ],
        onSelect: (value) => {
          source = value as Source;
          drawSource();
        },
      }),
    );
    dialog.querySelector("[data-slot=source-help]")!.textContent = forAccounts ? "Account backfills always crawl each account's data server." : SOURCE_HELP[chosenSource()];
  };
  const show = () => {
    notice.hidden = owner === null;
    redraw(notice, covered()?.words ?? null);
    drawSource();
    dialog.dispatchEvent(new Event("input"));
  };
  const drawPick = () =>
    redraw(
      pick,
      choiceMenu({
        id: "job-collection",
        labelledby: "job-collection-label",
        value: collection,
        options: [{ value: "", label: "Every collection" }, ...[...new Set([...records, ...(collection ? [collection] : [])])].sort().map((nsid) => ({ value: nsid, label: nsid }))],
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
    summary = null;
    const nsids = chosen();
    executors = nsids.length ? "loading" : "ready";
    show();
    if (!nsids.length) return;
    void inBatches(nsids, 4, (nsid) => knownExecutor(api, nsid)).then((answers) => {
      if (mine !== asked || signal.aborted) return;
      owner = storeOwned(answers);
      executors = "ready";
      show();
      if (owner === null || !collection) return;
      void api.backfillCollection(collection).then(
        (found) => {
          if (mine !== asked || signal.aborted) return;
          summary = found.summary;
          show();
        },
        () => {},
      );
    });
  };

  const open = (preset = "") => {
    collection = preset;
    records = [];
    source = "default";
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
  };

  drawPick();
  drawSource();
  opener.addEventListener("click", () => open(), { signal });
  accounts.element.addEventListener("input", drawSource, { signal });
  dialog.addEventListener(
    "hv-dialog-close",
    () => {
      asked++;
      collection = "";
      owner = null;
      summary = null;
      source = "default";
      accounts.set([""]);
      show();
    },
    { signal },
  );
  confirming(
    dialog,
    async () => {
      const dids = typedAccounts();
      const asking = chosenSource();
      const { jobId } = await api.startBackfill({
        collection: collection || undefined,
        dids: dids.length ? dids : undefined,
        source: owner === null && asking !== "default" ? asking : undefined,
      });
      started();
      host().navigate(`${basePath}${corePaths.job(jobId)}`);
    },
    { ready: () => (covered()?.starts ?? true) && !checking() },
    signal,
  );
  return { open };
}
