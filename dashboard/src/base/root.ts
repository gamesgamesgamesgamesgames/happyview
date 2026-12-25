import type { MountPath } from "../core/shell/instance";

const mount = (path: string): MountPath => (path.startsWith("/") ? `/${path.slice(1)}` : "");

/** Where this dashboard is served from: "" at a host's root, "/dashboard" inside HappyView. */
export const ROOT = mount((import.meta.env.BASE_URL ?? "/").replace(/\/+$/, ""));

/** A path of this dashboard's own, under its root. */
export const at = (path: string): string => `${ROOT}${path}`;

/** The path within this dashboard, without its root. */
export const within = (pathname: string): string => (pathname.startsWith(ROOT) ? pathname.slice(ROOT.length) : pathname) || "/";
