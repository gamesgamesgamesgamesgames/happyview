/**
 * Monaco, loaded on demand (it's large): the editor core, the languages the
 * admin edits (JSON with its worker; Lua, TypeScript and JavaScript as
 * tokenizers, with TypeScript's worker loaded later by typescript.ts),
 * workers, and HappyUI's two themes.
 *
 * DECISION (Trezy: Shiki renders, Monaco edits): the themes are VS Code's
 * Dark+ and Light+ (the Figma editor frame, 34:14134, is a Dark+ screenshot)
 * on HappyUI's surface colour.
 */
import * as monaco from "monaco-editor/editor/editor.api";
// The editor's full contribution set, and the services they need, registered before the first
// editor starts its services. JSON's language mode pulls this in lazily otherwise, after the
// services are up, and every editor then logs "depends on UNKNOWN service" (codelens, inlay
// hints, suggest memory, drop, the action widget).
import "monaco-editor/internal/common/workers";
import { jsonDefaults } from "monaco-editor/languages/features/json/register";
import "monaco-editor/languages/definitions/lua/register";
import "monaco-editor/languages/definitions/typescript/register";
import "monaco-editor/languages/definitions/javascript/register";
// Ctrl+M (Ctrl+Shift+M on macOS): Tab moves focus instead of indenting. editor.api leaves it out.
import "monaco-editor/editor/contrib/toggleTabFocusMode/browser/toggleTabFocusMode";
import { TabFocus } from "monaco-editor/editor/browser/config/tabFocus";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import JsonWorker from "monaco-editor/language/json/json.worker?worker";
import { LEXICON_SCHEMA_URI, lexiconJsonSchema } from "./lexiconSchema";
import { LEXICON_PATH } from "./paths";
import { sixDigitHex } from "./themeColor";

declare global {
  interface Window {
    MonacoEnvironment?: { getWorker: (workerId: string, label: string) => Worker };
  }
}

/** Workers by label, beyond JSON's and the editor's own. typescript.ts adds TypeScript's when a TS or JS editor first opens. */
export const workers: Record<string, () => Worker> = { json: () => new JsonWorker() };

window.MonacoEnvironment = {
  getWorker: (_id, label) => workers[label]?.() ?? new EditorWorker(),
};

// Our own lexicon checks mark problems; the JSON service colours, folds, and
// completes and explains lexicon fields from the schema, but never marks.
jsonDefaults.setDiagnosticsOptions({
  validate: false,
  schemas: [{ uri: LEXICON_SCHEMA_URI, fileMatch: [LEXICON_PATH], schema: lexiconJsonSchema }],
});

/** The theme for the page's current scheme, with the surface token as the editor's ground. */
export function themeFor(element: Element): "hv-dark" | "hv-light" {
  const style = getComputedStyle(element);
  const surface = sixDigitHex(style.getPropertyValue("--hv-surface").trim(), "#0d0d0d");
  const fg = sixDigitHex(style.getPropertyValue("--hv-fg").trim(), "#f5f5f5");
  const muted = sixDigitHex(style.getPropertyValue("--hv-muted").trim(), "#a4a4a4");
  const dark = isDark(surface);
  const name = dark ? "hv-dark" : "hv-light";
  monaco.editor.defineTheme(name, {
    base: dark ? "vs-dark" : "vs",
    inherit: true,
    rules: [],
    colors: {
      "editor.background": surface,
      "editor.foreground": fg,
      "editorLineNumber.foreground": muted,
      "editorLineNumber.activeForeground": fg,
      "editorGutter.background": surface,
    },
  });
  return name;
}

function isDark(hex: string): boolean {
  const m = /^#?([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})/i.exec(hex);
  if (!m) return true;
  const [r, g, b] = [m[1], m[2], m[3]].map((h) => parseInt(h!, 16) / 255) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 0.5;
}

export { monaco, TabFocus };
