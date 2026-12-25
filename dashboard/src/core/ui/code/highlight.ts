/**
 * Shiki, loaded on demand: the grammars the admin shows (JSON, Lua,
 * TypeScript, JavaScript) and VS Code's Dark+ and Light+ themes (the Figma
 * editor frame, 34:14134, is a Dark+ screenshot). The JavaScript regex
 * engine, so no WebAssembly.
 */
import type { HighlighterCore } from "shiki/core";

export type CodeLanguage = "json" | "lua" | "typescript" | "javascript" | "plaintext";

/** One token: its text and both themes' colours, as CSS custom properties. */
export type Token = { content: string; light?: string; dark?: string };

let highlighter: Promise<HighlighterCore> | null = null;

function load(): Promise<HighlighterCore> {
  highlighter ??= (async () => {
    const [{ createHighlighterCore }, { createJavaScriptRegexEngine }] = await Promise.all([import("shiki/core"), import("shiki/engine/javascript")]);
    return createHighlighterCore({
      themes: [import("@shikijs/themes/dark-plus"), import("@shikijs/themes/light-plus")],
      langs: [import("@shikijs/langs/json"), import("@shikijs/langs/lua"), import("@shikijs/langs/typescript"), import("@shikijs/langs/javascript")],
      engine: createJavaScriptRegexEngine(),
    });
  })();
  return highlighter;
}

/** Each line's tokens, or null for plain text. */
export async function tokenize(text: string, language: CodeLanguage): Promise<Token[][] | null> {
  if (language === "plaintext") return null;
  const shiki = await load();
  const result = shiki.codeToTokens(text, { lang: language, themes: { light: "light-plus", dark: "dark-plus" }, defaultColor: false });
  return result.tokens.map((line) =>
    line.map((token) => {
      const style = (token.htmlStyle ?? {}) as Record<string, string>;
      return { content: token.content, light: style["--shiki-light"], dark: style["--shiki-dark"] };
    }),
  );
}
