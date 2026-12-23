import { AdminApiError } from "../../data/api";
import { diffLines, diffStats, withContext, type DiffLine } from "../../data/diff";
import type { ValidationIssue } from "../../data/types";
import { lineForPath, parseJson } from "../../data/validate";
import { codeView } from "../../dom/code";
import { button, h, loading, redraw } from "../../dom/h";
import { codeEditor } from "../../ui/code/editor";
import { LEXICON_PATH } from "../../ui/code/paths";
import { toast } from "../../ui/toasts";
import { afterReload, lintText, sameJson, type IssueAt } from "./rules";

export type SaveLexicon = (json: unknown, publish: boolean) => Promise<{ issues: ValidationIssue[]; publishError?: string }>;

/**
 * A lexicon's JSON as it's edited (review lexicon item 2): its text, the
 * review of its changes, and its save. A lexicon's page holds one across
 * its tabs; a new lexicon has its own. Dirty only against what's saved, and
 * not between a save and the reload that brings the saved text back.
 */
export function jsonDraft(initial: string, { expectedId, exact = false }: { expectedId?: string; exact?: boolean } = {}) {
  let saved = initial;
  let text: string | null = null;
  let justSaved: string | null = null;
  let reviewing = false;
  let serverIssues: IssueAt[] = [];
  let saving: "save" | "publish" | null = null;
  let joined = false;
  let note: string | null = null;
  const listeners = new Set<() => void>();
  const changed = () => listeners.forEach((listener) => listener());
  const current = () => text ?? saved;
  const dirty = () => text !== null && text !== justSaved && (exact ? text !== saved : !sameJson(text, saved));
  const local = () => lintText(current(), expectedId);

  return {
    listen(listener: () => void, signal: AbortSignal) {
      listeners.add(listener);
      signal.addEventListener("abort", () => listeners.delete(listener));
    },
    saved: () => saved,
    text: current,
    dirty,
    /** The instance's answer to the last save, or what's wrong with the text now. */
    issues: (): IssueAt[] => (serverIssues.length > 0 ? serverIssues : local()),
    /** Errors in the text as it stands, which hold its save. */
    problems: () => local().filter((issue) => issue.severity === "error").length,
    reviewing: () => reviewing && dirty(),
    saving: () => saving,
    /** How a save made with the settings went, for the page's bar to say. */
    note: () => note,
    setText(next: string) {
      text = next;
      serverIssues = [];
      changed();
    },
    setReviewing(on: boolean) {
      reviewing = on;
      changed();
    },
    discard() {
      text = null;
      reviewing = false;
      serverIssues = [];
      changed();
    },
    /** The text read again from the instance: what was just saved gives way to it; an edit made since stays. */
    reloaded(next: string) {
      if (next === saved) return;
      text = afterReload(text, justSaved, next);
      justSaved = null;
      saved = next;
      changed();
    },
    /** What was saved shows at once, and isn't a change while the reload comes. */
    stored(next: string) {
      text = next;
      justSaved = next;
    },
    /** Starts over from `next` as the saved text, as a new lexicon does once created. */
    reset(next: string) {
      saved = next;
      text = null;
      justSaved = null;
      changed();
    },
    async save(publish: boolean, run: SaveLexicon, withSettings = false) {
      if (saving !== null) return;
      const parsed = parseJson(current());
      if (!parsed.ok) return;
      saving = publish ? "publish" : "save";
      joined = withSettings;
      note = null;
      changed();
      try {
        const result = await run(parsed.value, publish);
        serverIssues = [];
        reviewing = false;
        const warnings = result.issues.filter((i) => i.severity === "warning").length;
        if (result.publishError) toast(`Saved, but not published: ${result.publishError}`, "error");
        else {
          const said = `${publish ? "Saved and published" : "Saved"}${warnings ? `, with ${warnings} ${warnings === 1 ? "warning" : "warnings"}` : ""}.`;
          if (joined) note = said;
          else toast(said);
        }
      } catch (cause) {
        if (cause instanceof AdminApiError && cause.issues.length > 0) {
          serverIssues = cause.issues.map((issue) => ({ ...issue, line: lineForPath(current(), issue.path) }));
          reviewing = false;
          toast("The instance refused it. Fix the marked lines and try again.", "error");
        } else {
          toast(cause instanceof Error ? cause.message : "Couldn't save.", "error");
        }
      } finally {
        saving = null;
        joined = false;
        changed();
      }
    },
  };
}

export type JsonDraft = ReturnType<typeof jsonDraft>;

let ids = 0;

/**
 * The lexicon editor (core's LexiconEditor): the JSON, editable straight
 * away, with its problems pinned to lines; or the review of its changes,
 * with Save and publish where the lexicon publishes; or, read-only, the
 * JSON and why it can't change here.
 */
export function jsonPanel(
  host: HTMLElement,
  draft: JsonDraft,
  {
    readOnly,
    publish,
    cancel,
    focus = false,
  }: {
    readOnly?: string;
    /** Save and publish, in the review. */
    publish?: () => void;
    /** Leaves a new lexicon. */
    cancel?: () => void;
    /** Starts in the editor, as a new lexicon does. */
    focus?: boolean;
  },
  signal: AbortSignal,
): { bar: HTMLElement } {
  const bar = h("div", { class: "hv-slot" });
  if (readOnly) {
    host.replaceChildren(
      h("div", { class: "hv-stack" }, h("div", { class: "hv-editor-bar" }, h("p", { class: "hv-editor-readonly" }, readOnly)), codeView(draft.saved(), "Lexicon JSON")),
    );
    return { bar };
  }
  const issuesId = `lexicon-issues-${(ids += 1)}`;
  const editor = codeEditor(
    {
      label: "Lexicon JSON",
      language: "json",
      path: LEXICON_PATH,
      value: draft.text(),
      onChange: (next) => draft.setText(next),
    },
    signal,
  );
  const issues = h("div", { class: "hv-slot" });
  const editing = h(
    "div",
    { class: "hv-stack" },
    h("div", { class: "hv-editor-bar" }, h("span"), cancel && h("div", { class: "hv-editor-actions" }, button({ onclick: cancel }, "Cancel"))),
    editor.element,
    issues,
  );
  const heading = h("h2", { class: "hv-section-title", tabindex: "-1" });
  const publishing = publish && button({ variant: "primary", onclick: publish }, "Save and publish");
  const diff = h("div", { class: "hv-slot" });
  const review = h(
    "div",
    { class: "hv-stack", hidden: true },
    h("div", { class: "hv-editor-bar" }, heading, h("div", { class: "hv-editor-actions" }, publishing)),
    diff,
  );
  host.replaceChildren(editing, review, bar);
  let mode: "edit" | "review" = "edit";
  let shown = "";
  let first = true;

  const sync = () => {
    const next = draft.reviewing() ? "review" : "edit";
    if (editor.get() !== draft.text()) editor.set(draft.text());
    const found = draft.issues();
    const marks = found.map((issue) => ({ line: issue.line, severity: issue.severity, message: issue.message }));
    const shape = JSON.stringify(marks);
    if (shape !== shown) {
      shown = shape;
      editor.marks(marks);
      editor.describedBy(found.length > 0 ? issuesId : undefined);
      redraw(issues, found.length > 0 && issueList(found, issuesId, (line) => editor.goToLine(line)));
    }
    if (publishing) {
      loading(publishing, draft.saving() === "publish");
      publishing.disabled = draft.saving() === "save";
    }
    const moved = !first;
    first = false;
    if (next === mode) return;
    mode = next;
    if (mode === "review") {
      const all = diffLines(draft.saved(), draft.text());
      const { added, removed } = diffStats(all);
      heading.replaceChildren(
        "Review changes ",
        h(
          "span",
          { class: "hv-num" },
          h("span", { class: "hv-perm-count hv-perm-count--added" }, `+${added}`),
          " ",
          h("span", { class: "hv-perm-count hv-perm-count--removed" }, `−${removed}`),
        ),
      );
      redraw(diff, diffView(withContext(all)));
    }
    editing.hidden = mode === "review";
    review.hidden = mode === "edit";
    if (moved) (mode === "review" ? heading : editor).focus();
  };
  draft.listen(sync, signal);
  sync();
  if (focus) requestAnimationFrame(() => editor.focus());
  return { bar };
}

function issueList(issues: IssueAt[], id: string, goToLine: (line: number) => void): HTMLElement {
  return h(
    "ul",
    { id, class: "hv-issues", "aria-label": "Problems" },
    issues.map((issue) =>
      h(
        "li",
        { "data-severity": issue.severity },
        h(
          "button",
          { type: "button", class: "hv-issue", onclick: () => goToLine(issue.line) },
          h("span", { class: "hv-issue-line hv-num" }, `Line ${issue.line}`),
          h("span", { class: "hv-issue-severity" }, issue.severity === "error" ? "Error" : "Warning"),
          issue.path && h("span", { class: "hv-mono hv-muted" }, issue.path),
          h("span", null, issue.message),
        ),
      ),
    ),
  );
}

function diffView(lines: (DiffLine | null)[]): HTMLElement {
  if (lines.length === 0) return h("p", { class: "hv-muted" }, "No changes.");
  return h(
    "figure",
    { class: "hv-code hv-diff" },
    h("figcaption", { class: "hv-code-head" }, "Changes"),
    h(
      "pre",
      { tabindex: "0" },
      h(
        "code",
        null,
        lines.map((line) =>
          line === null
            ? h("span", { class: "hv-diff-gap" }, "⋯\n")
            : h(
                "span",
                { class: "hv-code-line", "data-diff": line.kind },
                h("span", { class: "hv-code-gutter", "aria-hidden": "true" }, line.kind === "added" ? "" : String(line.oldLine ?? "")),
                h("span", { class: "hv-code-gutter", "aria-hidden": "true" }, line.kind === "removed" ? "" : String(line.newLine ?? "")),
                h(
                  "span",
                  { class: "hv-diff-sign" },
                  line.kind === "added" ? "+" : line.kind === "removed" ? "−" : " ",
                  h("span", { class: "hv-visually-hidden" }, line.kind === "added" ? " added: " : line.kind === "removed" ? " removed: " : ""),
                ),
                line.text || " ",
                "\n",
              ),
        ),
      ),
    ),
  );
}
