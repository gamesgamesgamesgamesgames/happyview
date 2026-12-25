// Lua's own keywords, builtins and snippets, the script's own names, and
// hover and signature help for Lua's builtins (`string.format`, `table.insert`,
// ...), for one Lua editor. What HappyView's libraries offer is providers.ts.
// Like those, each provider answers only for its own editor's model.

import { languages as monacoLanguages, type editor, type IDisposable, type Position } from "monaco-editor/editor/editor.api";

import { HOVER_DOCS } from "./hover";
import { LUA_BUILTINS, LUA_KEYWORDS, LUA_SNIPPETS } from "./language";
import { parseLuaIdentifiers } from "./parser";
import { builtinCall, signatureParams } from "./signature";

export function registerLuaBasics(
  owns: (model: editor.ITextModel) => boolean,
  /** Whether the script has a trigger, which gives it `input` and `ctx`. */
  hasTrigger: () => boolean,
): IDisposable[] {
  const kinds = monacoLanguages.CompletionItemKind;

  const completion = monacoLanguages.registerCompletionItemProvider("lua", {
    provideCompletionItems(model: editor.ITextModel, position: Position) {
      if (!owns(model)) return { suggestions: [] };
      const word = model.getWordUntilPosition(position);
      const range = {
        startLineNumber: position.lineNumber,
        endLineNumber: position.lineNumber,
        startColumn: word.startColumn,
        endColumn: word.endColumn,
      };
      const before = model.getLineContent(position.lineNumber).substring(0, position.column - 1);

      // Member access and strings are the declarations' provider's.
      if (/[.:]\s*\w*$/.test(before)) return { suggestions: [] };
      if (/["'][\w.]*$/.test(before)) return { suggestions: [] };

      const staticLabels = new Set([...LUA_KEYWORDS, ...LUA_BUILTINS, ...LUA_SNIPPETS.map((s) => s.label)]);
      const identifiers = parseLuaIdentifiers(model.getValue());
      // Not the word being typed.
      if (word.word) identifiers.delete(word.word);
      if (hasTrigger()) {
        identifiers.add("input");
        identifiers.add("ctx");
      }

      return {
        suggestions: [
          ...LUA_KEYWORDS.map((kw) => ({ label: kw, kind: kinds.Keyword, insertText: kw, detail: "keyword", range })),
          ...LUA_BUILTINS.map((fn) => ({ label: fn, kind: kinds.Function, insertText: fn, detail: "function", range })),
          ...LUA_SNIPPETS.map((snip) => ({
            label: snip.label,
            kind: kinds.Snippet,
            insertText: snip.insertText,
            insertTextRules: monacoLanguages.CompletionItemInsertTextRule.InsertAsSnippet,
            detail: snip.detail,
            documentation: snip.description,
            range,
          })),
          ...[...identifiers]
            .filter((id) => !staticLabels.has(id))
            .map((id) => ({ label: id, kind: kinds.Variable, insertText: id, detail: "identifier", range })),
        ],
      };
    },
  });

  const hover = monacoLanguages.registerHoverProvider("lua", {
    provideHover(model: editor.ITextModel, position: Position) {
      if (!owns(model)) return null;
      const word = model.getWordAtPosition(position);
      if (!word) return null;
      const line = model.getLineContent(position.lineNumber);
      const charBefore = line[word.startColumn - 2];
      let key = word.word;
      if (charBefore === "." || charBefore === ":") {
        // The module or object before the separator.
        const prefix = /(\w+)$/.exec(line.substring(0, word.startColumn - 2));
        if (prefix) key = `${prefix[1]}${charBefore}${word.word}`;
      }
      const entry = HOVER_DOCS.get(key);
      if (!entry) return null;
      return {
        range: { startLineNumber: position.lineNumber, endLineNumber: position.lineNumber, startColumn: word.startColumn, endColumn: word.endColumn },
        contents: [{ value: "```lua\n" + entry.signature + "\n```" }, { value: entry.description }],
      };
    },
  });

  const signatures = monacoLanguages.registerSignatureHelpProvider("lua", {
    signatureHelpTriggerCharacters: ["(", ","],
    provideSignatureHelp(model: editor.ITextModel, position: Position) {
      if (!owns(model)) return null;
      const before = model.getLineContent(position.lineNumber).substring(0, position.column - 1);
      const call = builtinCall(before);
      if (!call) return null;
      // `s:format(...)` is `string.format`.
      const entry = HOVER_DOCS.get(call.name) ?? HOVER_DOCS.get(call.name.replace(/^\w+:/, "string."));
      if (!entry) return null;
      const params = signatureParams(entry.signature);
      if (params.length === 0) return null;
      return {
        value: {
          signatures: [{ label: entry.signature, documentation: entry.description, parameters: params.map((label) => ({ label })) }],
          activeSignature: 0,
          activeParameter: Math.min(call.argument, params.length - 1),
        },
        dispose() {},
      };
    },
  });

  return [completion, hover, signatures];
}
