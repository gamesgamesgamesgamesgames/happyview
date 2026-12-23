import { writeFile } from "node:fs/promises";
import type { AstroIntegration } from "astro";
import { redirectsFile, rewrite, shellRewrites, type Rewrite } from "./redirects";

const FALLBACK = "/index.html";

/** Vite's own requests, and Astro's built assets. */
const internal = (pathname: string) => /^\/(?:[@_]|src\/|node_modules\/)/.test(pathname);

/**
 * Serves each page shape's page for every path of that shape: as
 * `_redirects` in the build, and from the dev server, which falls back to
 * `/` for the rest so `/callback` and deep links work there too.
 */
export function shells(shapes: readonly string[]): AstroIntegration {
  const pages = new Set(shapes);
  const rules: Rewrite[] = shellRewrites(shapes);
  let root = "";
  return {
    name: "happyview-dashboard-shells",
    hooks: {
      "astro:config:done": ({ config }) => {
        root = config.base.replace(/\/+$/, "");
      },
      "astro:server:setup": ({ server }) => {
        server.middlewares.use((req, _res, next) => {
          // Vite has already taken any base off the path.
          const pathname = req.url?.split("?")[0] ?? "/";
          if (pathname !== "/" && !internal(pathname) && !pages.has(pathname.replace(/\/$/, ""))) {
            const shell = rewrite(rules, pathname);
            // A path of a page's shape is that page, dots and all (an NSID); anything else that isn't a file is the app's index.
            if (shell && shell !== FALLBACK) req.url = shell.replace(/index\.html$/, "");
            else if (!/\.[^/]+$/.test(pathname)) req.url = "/";
          }
          next();
        });
      },
      "astro:build:done": async ({ dir }) => {
        await writeFile(new URL("_redirects", dir), redirectsFile(rules, root));
      },
    },
  };
}
