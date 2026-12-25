/** The starter bodies by path under starters/, read in at build time. HappyView's tests save and run each one. */
export const STARTER_FILES: Record<string, string> = import.meta.glob<string>("./starters/*/*", { query: "?raw", import: "default", eager: true });
