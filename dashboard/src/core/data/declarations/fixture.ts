import type { DeclarationFile } from "../types";

/**
 * The declarations the fixtures adapter serves, so the script editor
 * completes offline. lua/ is what the Lua interpreter rendered for the
 * plugins repo's declarations fixture (the old dashboard's luals fixture);
 * typescript/ is hand-written in the shape the QuickJS interpreter renders
 * (`declare module "happyview:ctx"`, `"happyview.db"`,
 * `"happyview:lexicons/<nsid>"`), which serves JavaScript as well.
 *
 * Loaded only when an editor asks (fixtures.ts imports this lazily).
 */
const LUA = import.meta.glob<string>("./lua/**/*.lua", { query: "?raw", import: "default", eager: true });
const TYPESCRIPT = import.meta.glob<string>("./typescript/**/*.d.ts", { query: "?raw", import: "default", eager: true });

const files = (glob: Record<string, string>, root: string): DeclarationFile[] =>
  Object.entries(glob).map(([path, contents]) => ({ path: path.slice(root.length), contents }));

/** A language's files, or null when no fixture interpreter claims it (the route's 404). */
export function fixtureDeclarations(language: string): DeclarationFile[] | null {
  if (language === "lua") return files(LUA, "./lua/");
  if (language === "typescript" || language === "javascript") return files(TYPESCRIPT, "./typescript/");
  return null;
}
