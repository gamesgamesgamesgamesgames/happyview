/**
 * The viewer's theme: the system's (the default), light or dark.
 *
 * "System" is the ABSENCE of `data-theme` on <html>, so the tokens follow
 * the OS on their own; a pinned theme sets it. Both HappyUI's tokens
 * (src/core/tokens.css) and the design system's, which the screens not yet
 * rebuilt use, key on it. The design system's ThemeScript paints the stored
 * choice before first paint and after each swap (layouts/Dashboard.astro),
 * with the same key.
 */

export type ThemeMode = "system" | "light" | "dark";

const STORAGE_KEY = "hp-theme";

function isMode(value: unknown): value is ThemeMode {
  return value === "system" || value === "light" || value === "dark";
}

export function readTheme(): ThemeMode {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    return isMode(stored) ? stored : "system";
  } catch {
    // Private-mode Safari throws on localStorage rather than returning null.
    return "system";
  }
}

export function paintTheme(mode: ThemeMode, root: HTMLElement = document.documentElement): void {
  if (mode === "system") delete root.dataset.theme;
  else root.dataset.theme = mode;
}

export function applyTheme(mode: ThemeMode): void {
  paintTheme(mode);
  try {
    if (mode === "system") localStorage.removeItem(STORAGE_KEY);
    else localStorage.setItem(STORAGE_KEY, mode);
  } catch {
    // A preference that can't be saved still applies for this visit.
  }
}
