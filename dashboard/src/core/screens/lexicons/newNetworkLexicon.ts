import type { ResolvedNetworkLexicon } from "../../data/api";
import { isNsid } from "../../data/validate";
import { codeView } from "../../dom/code";
import { fieldMessage, identity, switchRow } from "../../dom/controls";
import { fact, h, loading, redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { toast } from "../../ui/toasts";
import { lookupError, RESOLVE_DELAY_MS, typeLabel } from "./rules";

type Lookup =
  | { status: "resolving"; nsid: string }
  | { status: "invalid"; nsid: string }
  | { status: "failed"; nsid: string; message: string }
  | { status: "resolved"; nsid: string; lexicon: ResolvedNetworkLexicon };

/**
 * Add a network lexicon: one its authority publishes, followed by NSID
 * rather than written here. The lookup runs as you type; adding opens it.
 */
onInstance("[data-screen=new-network-lexicon]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const backfills = viewing(instance).holds("backfill:create");
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const input = $<HTMLInputElement>("#network-nsid");
  const field = input.closest<HTMLElement>(".hv-field")!;
  const status = $<HTMLElement>("[data-slot=status]");
  const resolvedSlot = $<HTMLElement>("[data-slot=resolved]");
  const jsonSlot = $<HTMLElement>("[data-slot=json]");
  const add = $<HTMLButtonElement>("[data-action=add]");
  let typed = "";
  let lookup: Lookup | null = null;
  let indexed = true;
  let backfill = true;
  let adding = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running: AbortController | undefined;
  input.value = "";
  requestAnimationFrame(() => !signal.aborted && input.focus());
  signal.addEventListener("abort", () => {
    clearTimeout(timer);
    running?.abort();
  });

  // Debounced, and each new NSID drops the lookup before it.
  const look = () => {
    clearTimeout(timer);
    running?.abort();
    if (!typed) return;
    const controller = (running = new AbortController());
    const nsid = typed;
    timer = setTimeout(() => {
      if (!isNsid(nsid)) {
        lookup = { status: "invalid", nsid };
        draw();
        return;
      }
      lookup = { status: "resolving", nsid };
      draw();
      api.resolveNetworkLexicon(nsid, controller.signal).then(
        (lexicon) => {
          if (controller.signal.aborted) return;
          lookup = { status: "resolved", nsid, lexicon };
          draw();
        },
        (cause: unknown) => {
          if (controller.signal.aborted) return;
          lookup = { status: "failed", nsid, message: lookupError(nsid, cause) };
          draw();
        },
      );
    }, RESOLVE_DELAY_MS);
  };

  // Only what answers the NSID in the field now: an older answer is never shown.
  const current = () => (lookup && lookup.nsid === typed ? lookup : null);
  const resolved = () => {
    const now = current();
    return now?.status === "resolved" ? now.lexicon : null;
  };

  const submit = async () => {
    const lexicon = resolved();
    if (!lexicon || lexicon.exists || adding) return;
    adding = true;
    draw();
    try {
      const record = lexicon.type === "record";
      const added = await api.addNetworkLexicon(lexicon.nsid, { indexed: record ? indexed : undefined, backfill: record ? backfill : undefined });
      toast(added.backfillJobId ? `Added ${added.nsid}. Its backfill has started.` : `Added ${added.nsid}.`);
      host().navigate(`${basePath}${corePaths.lexicon(added.nsid)}`, { force: true });
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : "Couldn't add it.", "error");
      adding = false;
      draw();
    }
  };

  function draw(): void {
    const now = current();
    const lexicon = resolved();
    fieldMessage(field, { error: now?.status === "invalid" ? "Not a valid NSID, such as com.example.thing." : now?.status === "failed" ? now.message : null });
    status.textContent = typed && (!now || now.status === "resolving") ? "Looking it up…" : "";
    redraw(
      resolvedSlot,
      lexicon && [
        h(
          "dl",
          { class: "hv-facts" },
          fact("namespace authority", identity(api, undefined, lexicon.authorityDid)),
          fact("type", lexicon.type ? typeLabel(lexicon.type).toLowerCase() : "unknown"),
        ),
        lexicon.exists
          ? h(
              "p",
              { class: "hv-notice", role: "note" },
              `${lexicon.nsid} is already on this instance. `,
              h("a", { href: `${basePath}${corePaths.lexicon(lexicon.nsid)}` }, "Open it"),
            )
          : lexicon.type === "record" && [
              switchRow({
                label: "Index records",
                description: backfills ? undefined : "New records index as they arrive. A backfill of older records needs the backfill:create permission.",
                checked: indexed,
                keep: "network-index",
                onChange: (on) => {
                  indexed = on;
                  draw();
                },
              }),
              backfills &&
                indexed &&
                switchRow({
                  label: "Backfill existing records",
                  description: "Fetches the records already on the network.",
                  checked: backfill,
                  keep: "network-backfill",
                  onChange: (on) => {
                    backfill = on;
                    draw();
                  },
                }),
            ],
      ],
    );
    redraw(jsonSlot, lexicon && codeView(JSON.stringify(lexicon.json, null, 2), "Lexicon JSON"));
    add.disabled = !lexicon || lexicon.exists;
    loading(add, adding);
  }

  input.addEventListener(
    "input",
    () => {
      typed = input.value.trim();
      look();
      draw();
    },
    { signal },
  );
  $<HTMLFormElement>("[data-slot=form]").addEventListener(
    "submit",
    (event) => {
      event.preventDefault();
      void submit();
    },
    { signal },
  );
  $<HTMLButtonElement>("[data-action=cancel]").addEventListener("click", () => host().navigate(`${basePath}${corePaths.lexicons()}`), { signal });
  draw();
});
