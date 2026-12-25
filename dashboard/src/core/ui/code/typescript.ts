/**
 * TypeScript and JavaScript language features: completion, hover, signature
 * help and type checking, from Monaco's TypeScript worker. Loaded only when a
 * TypeScript or JavaScript editor opens (monacoHost imports it lazily), so
 * neither the page nor a Lua or JSON editor pays for it.
 *
 * The interpreter's `.d.ts` files go in as extra libraries under
 * file:///happyview-types/, so `import type { QueryCtx } from "happyview:ctx"`
 * resolves.
 */
import type { IDisposable } from "monaco-editor/editor/editor.api";
import { javascriptDefaults, typescriptDefaults } from "monaco-editor/languages/features/typescript/register";
import TsWorker from "monaco-editor/language/typescript/ts.worker?worker";
import type { DeclarationFile } from "../../data/types";
import { workers } from "./monacoSetup";

workers.typescript = () => new TsWorker();
workers.javascript = () => new TsWorker();

/** An extra library and the editors holding it: two editors on a page share one, and the last to go removes it. */
const held = new Map<string, { contents: string; count: number; lib: IDisposable }>();

/** Add the `.d.ts` files for a language; dispose the answer to take them away again. */
export function addDeclarations(language: "typescript" | "javascript", files: DeclarationFile[]): IDisposable {
  const defaults = language === "typescript" ? typescriptDefaults : javascriptDefaults;
  const keys: string[] = [];
  for (const file of files) {
    if (!file.path.endsWith(".d.ts")) continue;
    const path = `file:///happyview-types/${file.path}`;
    const key = `${language} ${path}`;
    const entry = held.get(key);
    if (entry && entry.contents === file.contents) {
      entry.count++;
    } else {
      // A newer rendering replaces the older for every editor holding it.
      entry?.lib.dispose();
      held.set(key, { contents: file.contents, count: (entry?.count ?? 0) + 1, lib: defaults.addExtraLib(file.contents, path) });
    }
    keys.push(key);
  }
  return {
    dispose() {
      for (const key of keys.splice(0)) {
        const entry = held.get(key);
        if (!entry) continue;
        if (--entry.count > 0) continue;
        entry.lib.dispose();
        held.delete(key);
      }
    },
  };
}
