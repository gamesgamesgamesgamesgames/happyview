/**
 * A dynamic route's page is built once, as a `_` shell (`/projects/_/`), and
 * every path of its shape is served that shell. wisp gets the mapping as
 * `_redirects` rewrites, and dev and `bun run preview` apply the same rules.
 * Literal pages get a rule too, so they win over a shell whatever the host
 * does with directory indexes. Anything else falls back to `/index.html`, as
 * `--spa` did.
 */

export type Rewrite = { from: string; to: string };

const segments = (path: string): string[] => path.split("/").filter(Boolean);

function bySpecificity(a: string[], b: string[]): number {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    if (a[i] === b[i]) continue;
    if (a[i] === "_") return 1;
    if (b[i] === "_") return -1;
    return a[i]! < b[i]! ? -1 : 1;
  }
  return a.length - b.length;
}

export function shellRewrites(patterns: readonly string[]): Rewrite[] {
  const shells = patterns
    .map(segments)
    .filter((parts) => parts.length > 0)
    .sort(bySpecificity)
    .map((parts) => {
      let n = 0;
      return {
        from: `/${parts.map((part) => (part === "_" ? `:p${++n}` : part)).join("/")}`,
        to: `/${parts.join("/")}/index.html`,
      };
    });
  return [...shells, { from: "/*", to: "/index.html" }];
}

/** The rules as `_redirects`, for a site served under `root` ("" at a host's root). */
export function redirectsFile(rules: readonly Rewrite[], root = ""): string {
  return rules.map(({ from, to }) => `${root}${from} ${root}${to} 200\n`).join("");
}

export function parseRedirects(text: string): Rewrite[] {
  return text
    .split("\n")
    .map((line) => line.trim().split(/\s+/))
    .filter(([from, to, status]) => from && to && status === "200" && !from.startsWith("#"))
    .map(([from, to]) => ({ from: from!, to: to! }));
}

function matches(pattern: string[], path: string[]): boolean {
  if (pattern.at(-1) === "*") return pattern.slice(0, -1).every((part, i) => part === path[i]);
  return pattern.length === path.length && pattern.every((part, i) => part.startsWith(":") || part === path[i]);
}

export function rewrite(rules: readonly Rewrite[], pathname: string): string | undefined {
  const path = segments(pathname);
  return rules.find((rule) => matches(segments(rule.from), path))?.to;
}
