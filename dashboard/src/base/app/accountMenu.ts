import { actionMenu, type ActionItem } from "../../core/dom/menu";
import { whenFree } from "../router";
import { applyTheme, readTheme, type ThemeMode } from "../theme";

const THEMES: { mode: ThemeMode; label: string }[] = [
  { mode: "system", label: "System theme" },
  { mode: "light", label: "Light theme" },
  { mode: "dark", label: "Dark theme" },
];

/**
 * The account menu (Figma 19:12070) into the shell's `[data-shell=account]`:
 * the theme, the host's own items, then sign out.
 *
 * DECISION (extension: Figma has no theme control): three choices, with
 * "System" the default, so the app follows the OS until the viewer picks.
 */
export function drawAccountMenu(menu: HTMLElement, { label, items = [], onSignOut }: { label: string; items?: ActionItem[]; onSignOut?: () => void }): void {
  const theme = readTheme();
  actionMenu({
    id: "hv-account",
    into: menu,
    icon: { grid: 24, name: "user" },
    label,
    items: [
      ...THEMES.map(({ mode, label: text }) => ({ label: text, checked: mode === theme, onSelect: () => applyTheme(mode) })),
      ...items,
      // A form with unsaved changes asks first (review, Dec 2).
      ...(onSignOut ? [{ label: "Sign out", onSelect: () => whenFree(onSignOut) }] : []),
    ],
  });
}
