import { searchActors, type ActorHit } from "../data/actors";
import { h } from "../dom/h";

export type Typeahead = { value(): string; set(value: string): void };

/**
 * ActorTypeahead.astro's combobox: arrow keys move, Enter picks, Escape
 * closes. A DID or anything typed by hand still goes through as typed.
 */
export function actorTypeahead(
  root: HTMLElement,
  { onInput, onPick }: { onInput?: (value: string) => void; onPick?: (actor: ActorHit) => void },
  signal: AbortSignal,
): Typeahead {
  const input = root.querySelector<HTMLInputElement>("input[role=combobox]")!;
  const list = root.querySelector<HTMLUListElement>("[role=listbox]")!;
  let hits: ActorHit[] = [];
  let active = -1;
  let picked: string | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let search: AbortController | undefined;

  const draw = () => {
    const open = hits.length > 0;
    list.hidden = !open;
    input.setAttribute("aria-expanded", String(open));
    if (open && active >= 0) input.setAttribute("aria-activedescendant", `${list.id}-${active}`);
    else input.removeAttribute("aria-activedescendant");
    list.replaceChildren(
      ...hits.map((hit, i) =>
        h(
          "li",
          {
            id: `${list.id}-${i}`,
            role: "option",
            "aria-selected": String(i === active),
            class: "hv-typeahead-option",
            onmousedown: (event) => {
              event.preventDefault();
              pick(hit);
            },
          },
          h("span", { class: "hv-typeahead-text" }, h("span", null, `@${hit.handle}`), hit.displayName && h("span", { class: "hv-sub" }, hit.displayName)),
        ),
      ),
    );
  };
  const close = () => {
    hits = [];
    active = -1;
    draw();
  };
  const pick = (actor: ActorHit) => {
    picked = actor.handle;
    input.value = actor.handle;
    onInput?.(actor.handle);
    onPick?.(actor);
    close();
  };
  const suggest = () => {
    clearTimeout(timer);
    search?.abort();
    const q = input.value.trim().replace(/^@/, "");
    if (q.length < 2 || q.startsWith("did:") || picked === input.value) return close();
    const mine = (search = new AbortController());
    timer = setTimeout(() => {
      searchActors(q, mine.signal).then(
        (found) => {
          if (mine.signal.aborted) return;
          hits = found;
          active = -1;
          draw();
        },
        // A search dropped for the next keystroke isn't a failure: the list stays.
        () => !mine.signal.aborted && close(),
      );
    }, 200);
  };

  input.addEventListener(
    "input",
    () => {
      picked = null;
      onInput?.(input.value);
      suggest();
    },
    { signal },
  );
  input.addEventListener("blur", () => setTimeout(close, 120), { signal });
  input.addEventListener(
    "keydown",
    (event) => {
      if (hits.length === 0) return;
      if (event.key === "ArrowDown") active = (active + 1) % hits.length;
      else if (event.key === "ArrowUp") active = active <= 0 ? hits.length - 1 : active - 1;
      else if (event.key === "Enter" && active >= 0) pick(hits[active]!);
      else if (event.key === "Escape") close();
      else return;
      event.preventDefault();
      event.stopPropagation();
      draw();
    },
    { signal },
  );
  signal.addEventListener("abort", () => {
    clearTimeout(timer);
    search?.abort();
  });

  return {
    value: () => input.value,
    set: (value) => {
      input.value = value;
      picked = null;
      clearTimeout(timer);
      search?.abort();
      close();
    },
  };
}
