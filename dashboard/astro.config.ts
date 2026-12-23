import { defineConfig } from "astro/config";
import { shells } from "./src/base/astro/shells";
import { BASE_SHAPES } from "./src/base/shapes";
import { CORE_SHAPES } from "./src/core/shapes";

/**
 * HappyView's dashboard. HappyView serves it under /dashboard and swaps the
 * sentinel for its BASE_PATH as it serves each file. A copy hosted on its own
 * builds with DASHBOARD_BASE=/.
 */
export default defineConfig({
  output: "static",
  base: process.env.DASHBOARD_BASE || "/__HAPPYVIEW_BP__/dashboard",
  srcDir: "./src/base",
  publicDir: "./src/base/public",
  outDir: "./dist",
  integrations: [shells(["/", ...CORE_SHAPES, ...BASE_SHAPES])],
  devToolbar: { enabled: false },
  server: { host: "127.0.0.1", port: 5173 },
  vite: {
    envPrefix: "VITE_",
    server: { strictPort: true },
  },
});
