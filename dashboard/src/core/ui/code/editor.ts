import type { DeclarationFile } from "../../data/types";
import { h } from "../../dom/h";
import type { EditorLanguage, EditorMark, EditorState, MountedEditor } from "./monacoHost";

export type { EditorLanguage, EditorMark };

/** A script language as Monaco names it; anything without a grammar is plain text. */
export const editorLanguage = (language: string): EditorLanguage =>
  language === "lua" || language === "typescript" || language === "javascript" ? language : "plaintext";

export type CodeEditor = {
  element: HTMLElement;
  get(): string;
  set(value: string): void;
  language(language: EditorLanguage): void;
  marks(marks: EditorMark[]): void;
  readOnly(readOnly: boolean): void;
  describedBy(id: string | undefined): void;
  declarations(files: DeclarationFile[]): void;
  trigger(trigger: string | undefined): void;
  focus(): void;
  goToLine(line: number): void;
};

/**
 * A code editor: a raised head naming it, then Monaco, which loads the
 * first time an editor opens. Tab indents; Escape then Tab leaves it, and
 * Ctrl+M (Ctrl+Shift+M on macOS) switches Tab to moving focus for good.
 */
export function codeEditor(
  options: Partial<Omit<EditorState, "label" | "value" | "language">> &
    Pick<EditorState, "label" | "value" | "language"> & { onChange?: (value: string) => void },
  signal: AbortSignal,
): CodeEditor {
  const state: EditorState = { marks: [], readOnly: false, declarations: [], ...options };
  const box = h("div", { class: "hv-monaco hv-monaco--loading", role: "status", "aria-label": `Loading the ${state.label} editor` });
  const element = h("div", { class: "hv-code" }, h("div", { class: "hv-code-head" }, state.label), box);
  let mounted: MountedEditor | null = null;
  // Asked before Monaco has loaded: it takes focus once it's there.
  let focusOnMount = false;
  void import("./monacoHost").then(({ mountEditor }) => {
    if (signal.aborted) return;
    box.className = "hv-monaco";
    box.removeAttribute("role");
    box.removeAttribute("aria-label");
    mounted = mountEditor(box, { ...state }, (value) => {
      state.value = value;
      options.onChange?.(value);
    });
    if (focusOnMount) mounted.focus();
  });
  signal.addEventListener("abort", () => {
    mounted?.dispose();
    mounted = null;
  });
  return {
    element,
    get: () => state.value,
    set(value) {
      state.value = value;
      mounted?.setValue(value);
    },
    language(language) {
      state.language = language;
      mounted?.setLanguage(language);
    },
    marks(marks) {
      state.marks = marks;
      mounted?.setMarks(marks);
    },
    readOnly(readOnly) {
      state.readOnly = readOnly;
      mounted?.setReadOnly(readOnly);
    },
    describedBy(id) {
      state.describedBy = id;
      mounted?.setDescribedBy(id);
    },
    declarations(files) {
      state.declarations = files;
      mounted?.setDeclarations(files);
    },
    trigger(trigger) {
      state.trigger = trigger;
      mounted?.setTrigger(trigger);
    },
    focus: () => {
      if (mounted) mounted.focus();
      else focusOnMount = true;
    },
    goToLine: (line) => mounted?.goToLine(line),
  };
}
