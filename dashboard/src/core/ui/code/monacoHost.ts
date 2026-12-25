import type { DeclarationFile } from "../../data/types";
import { registerLuaBasics } from "./lua/basics";
import { registerLuaProviders, type LuaEditorState } from "./lua/providers";
import { readDeclarations } from "./lua/read";
import { monaco, TabFocus, themeFor } from "./monacoSetup";

export type EditorMark = { line: number; severity: "error" | "warning"; message: string };
export type EditorLanguage = "json" | "lua" | "typescript" | "javascript" | "plaintext";

/** What an editor shows and knows, kept by editor.ts until Monaco has loaded. */
export type EditorState = {
  label: string;
  value: string;
  language: EditorLanguage;
  marks: EditorMark[];
  readOnly: boolean;
  describedBy?: string;
  /** A file name for the model, which picks the JSON schema that completes it (LEXICON_PATH). */
  path?: string;
  /** What the language's interpreter declares (GET /admin/editor/declarations), for completion and hover. */
  declarations: DeclarationFile[];
  /** The script's id (`<trigger>:<nsid>`), which types a Lua handler's `input` and `ctx`. */
  trigger?: string;
};

export type MountedEditor = {
  setValue(value: string): void;
  setLanguage(language: EditorLanguage): void;
  setMarks(marks: EditorMark[]): void;
  setReadOnly(readOnly: boolean): void;
  setDescribedBy(id: string | undefined): void;
  setDeclarations(files: DeclarationFile[]): void;
  setTrigger(trigger: string | undefined): void;
  focus(): void;
  goToLine(line: number): void;
  dispose(): void;
};

// Each editor's model gets its own folder, so two editors can share a file name.
let modelCount = 0;

/** TypeScript's language features and worker, loaded the first time a TS or JS editor opens. */
let typescript: Promise<typeof import("./typescript")> | undefined;
let typescriptLoaded = false;
const isScript = (language: EditorLanguage): language is "typescript" | "javascript" => language === "typescript" || language === "javascript";
function loadTypeScript() {
  typescript ??= import("./typescript").then(
    (m) => {
      typescriptLoaded = true;
      return m;
    },
    (cause: unknown) => {
      // The editor stays plain text; the next TS or JS editor tries again.
      typescript = undefined;
      throw cause;
    },
  );
  return typescript;
}
/** A TS or JS model waits as plain text until TypeScript's features have loaded. */
const languageNow = (language: EditorLanguage): EditorLanguage => (isScript(language) && !typescriptLoaded ? "plaintext" : language);

/** Monaco in `el`, loaded on demand through editor.ts. */
export function mountEditor(el: HTMLElement, state: EditorState, onChange: (value: string) => void): MountedEditor {
  const model = monaco.editor.createModel(
    state.value,
    languageNow(state.language),
    state.path ? monaco.Uri.parse(`file:///editor-${++modelCount}/${state.path}`) : undefined,
  );
  const instance = monaco.editor.create(el, {
    model,
    theme: themeFor(el),
    ariaLabel: state.label,
    readOnly: state.readOnly,
    automaticLayout: true,
    minimap: { enabled: false },
    scrollBeyondLastLine: false,
    fontFamily: getComputedStyle(el).getPropertyValue("--hv-font-mono") || "monospace",
    fontSize: 12,
    lineHeight: 18,
    tabSize: 2,
    bracketPairColorization: { enabled: true },
    guides: { indentation: true, bracketPairs: false },
    renderLineHighlight: "line",
    accessibilitySupport: "auto",
    // A textarea, not EditContext: the element that takes focus then carries our labels.
    editContext: false,
    padding: { top: 8, bottom: 8 },
    // Completion, hover and signature help near the editor's top edge show whole, not cut off by its box.
    fixedOverflowWidgets: true,
  });
  const lua: LuaEditorState = { decls: readDeclarations(state.declarations), trigger: state.trigger };
  let luaProviders: monaco.IDisposable[] | null = null;
  let declared: monaco.IDisposable | undefined;
  let declaring = 0;
  let marks = state.marks;
  let describedBy = state.describedBy;

  const sub = instance.onDidChangeModelContent(() => onChange(instance.getValue()));
  // Escape, then Tab, leaves the editor: Escape turns Tab-moves-focus on for one Tab; any other key, or leaving, turns it off.
  let escaped = false;
  const keys = instance.onKeyDown((event) => {
    if (event.keyCode === monaco.KeyCode.Escape) {
      if (!TabFocus.getTabFocusMode()) {
        TabFocus.setTabFocusMode(true);
        escaped = true;
      }
    } else if (escaped && event.keyCode !== monaco.KeyCode.Tab && event.keyCode !== monaco.KeyCode.Shift) {
      TabFocus.setTabFocusMode(false);
      escaped = false;
    }
  });
  const blur = instance.onDidBlurEditorText(() => {
    if (escaped) {
      TabFocus.setTabFocusMode(false);
      escaped = false;
    }
  });
  // Follow the page's light or dark switch.
  const observer = new MutationObserver(() => monaco.editor.setTheme(themeFor(el)));
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  const onMedia = () => monaco.editor.setTheme(themeFor(el));
  media.addEventListener("change", onMedia);

  // The labels go on whatever takes focus (Monaco's textarea, or its textbox).
  const label = () => {
    const invalid = marks.some((m) => m.severity === "error");
    for (const target of el.querySelectorAll("textarea, [role=textbox]")) {
      if (describedBy) target.setAttribute("aria-describedby", describedBy);
      else target.removeAttribute("aria-describedby");
      if (invalid) target.setAttribute("aria-invalid", "true");
      else target.removeAttribute("aria-invalid");
    }
  };
  const mark = () => {
    monaco.editor.setModelMarkers(
      model,
      "happyui",
      marks.map((m) => ({
        startLineNumber: m.line,
        endLineNumber: m.line,
        startColumn: 1,
        endColumn: model.getLineMaxColumn(Math.min(m.line, model.getLineCount())),
        message: m.message,
        severity: m.severity === "error" ? monaco.MarkerSeverity.Error : monaco.MarkerSeverity.Warning,
      })),
    );
  };
  const language = (next: EditorLanguage) => {
    state.language = next;
    monaco.editor.setModelLanguage(model, languageNow(next));
    // Lua's providers answer only this editor's model; they stay until it goes.
    if (next === "lua" && !luaProviders) {
      const owns = (m: monaco.editor.ITextModel) => m === instance.getModel();
      luaProviders = [...registerLuaProviders(owns, () => lua), ...registerLuaBasics(owns, () => Boolean(lua.trigger))];
    }
    declare();
    if (!isScript(next) || typescriptLoaded) return;
    loadTypeScript().then(
      () => {
        if (!model.isDisposed() && state.language === next) monaco.editor.setModelLanguage(model, next);
      },
      () => {},
    );
  };
  // TypeScript and JavaScript read the interpreter's .d.ts files as ambient modules.
  const declare = () => {
    const round = ++declaring;
    declared?.dispose();
    declared = undefined;
    const current = state.language;
    if (!isScript(current) || state.declarations.length === 0) return;
    loadTypeScript().then(
      (ts) => {
        if (round === declaring && !model.isDisposed()) declared = ts.addDeclarations(current, state.declarations);
      },
      () => {},
    );
  };

  language(state.language);
  label();
  mark();

  return {
    setValue(value) {
      if (instance.getValue() !== value) instance.setValue(value);
      mark();
    },
    setLanguage(next) {
      if (next !== state.language) language(next);
    },
    setMarks(next) {
      marks = next;
      label();
      mark();
    },
    setReadOnly(readOnly) {
      instance.updateOptions({ readOnly });
    },
    setDescribedBy(id) {
      describedBy = id;
      label();
    },
    setDeclarations(files) {
      state.declarations = files;
      lua.decls = readDeclarations(files);
      declare();
    },
    setTrigger(trigger) {
      lua.trigger = trigger;
    },
    focus: () => instance.focus(),
    goToLine(line) {
      instance.revealLineInCenter(line);
      instance.setSelection({ startLineNumber: line, startColumn: 1, endLineNumber: line, endColumn: model.getLineMaxColumn(line) });
      instance.focus();
    },
    dispose() {
      sub.dispose();
      keys.dispose();
      blur.dispose();
      observer.disconnect();
      media.removeEventListener("change", onMedia);
      for (const provider of luaProviders ?? []) provider.dispose();
      declared?.dispose();
      // The editor lets go of its model first; disposing the model under a live editor throws from its pending work.
      instance.dispose();
      model.dispose();
    },
  };
}
