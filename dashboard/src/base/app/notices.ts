import type { AdminApi } from "../../core/data/api";
import type { InstalledPlugin } from "../../core/data/plugins";
import type { DatabaseStatus, DbInfo, IngestStatus, TelemetrySettings, UpdateStatus } from "../../core/data/types";
import { redraw } from "../../core/dom/h";
import { corePaths } from "../../core/routes";
import { DEAD_LETTERS_CHANGED } from "../../core/screens/scripts/deadLetterRules";
import type { NavSlots } from "../../core/shell/nav";
import { viewerOf } from "../../core/shell/viewer";
import { createStore } from "../../core/store";
import { at } from "../root";
import { navigate } from "../router";
import { admission } from "./admission";
import {
  configBanner,
  deadLetterBadge,
  dismissed,
  ingestBanner,
  pluginBadge,
  pluginBanner,
  pluginUpdates,
  restartBanner,
  restartReasons,
  telemetryBanner,
  updateBanner,
  vacuumBanner,
  type Dismissal,
  type VacuumSeen,
} from "./banners";
import { instance } from "./instance";

/** The update check runs once a day on the instance; the dashboard asks it this often. */
const POLL_MS = 30 * 60 * 1000;
const PLUGINS_MS = 60_000;
const DATABASE_MS = 60_000;
const DEAD_LETTERS_MS = 30_000;
const DISMISSED_KEY = "happyview:update-dismissed";
// The old dashboard's keys, so what was dismissed there stays dismissed.
const VACUUM_RESULT_KEY = "happyview:vacuum-result-seen";
const VACUUM_PROMPT_KEY = "happyview:vacuum-prompt-seen";
const PLUGIN_SEEN_PREFIX = "happyview:plugin-update-seen:";

const stored = (key: string): string | null => {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
};
const store = (key: string, value: string) => {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Private browsing: dismissed for this page only.
  }
};

const readDismissal = (): Dismissal | null => {
  const raw = stored(DISMISSED_KEY);
  if (!raw) return null;
  try {
    return JSON.parse(raw) as Dismissal;
  } catch {
    return null;
  }
};

/** What waits on the nav's items, for frame.ts to draw. */
export const navBadges = createStore<NonNullable<NavSlots["badges"]>>({});

let watching: AdminApi | undefined;
let timers: ReturnType<typeof setInterval>[] = [];
let stopViewer: (() => void) | undefined;
let update: UpdateStatus | null = null;
let ingest: IngestStatus | null = null;
let telemetry: TelemetrySettings | null = null;
let configErrors: string[] = [];
let database: DatabaseStatus | null = null;
let pools: DbInfo | null = null;
let plugins: InstalledPlugin[] = [];
let recount: (() => void) | undefined;
const vacuumSeen = (): VacuumSeen => ({ result: stored(VACUUM_RESULT_KEY), prompt: stored(VACUUM_PROMPT_KEY) === "1" });

function draw() {
  const slot = document.querySelector<HTMLElement>("[data-banners]");
  if (!slot) return;
  const api = instance.get()?.api;
  const answer = (review: boolean) => {
    telemetry = null;
    draw();
    void api?.telemetry.dismiss().catch(() => undefined);
    if (review) navigate(at("/telemetry"));
  };
  const dismiss = () => {
    const offer = update?.available;
    if (!offer) return;
    store(DISMISSED_KEY, JSON.stringify({ version: offer.version, at: Date.now() }));
    update = null;
    draw();
    document.querySelector<HTMLElement>("#hv-main")?.focus({ preventScroll: true });
  };
  const markVacuum = (seen: Partial<VacuumSeen>) => {
    if (seen.result) store(VACUUM_RESULT_KEY, seen.result);
    if (seen.prompt) store(VACUUM_PROMPT_KEY, "1");
    draw();
  };
  const updates = pluginUpdates(plugins, (id) => stored(`${PLUGIN_SEEN_PREFIX}${id}`));
  const seePlugins = () => {
    for (const u of updates) store(`${PLUGIN_SEEN_PREFIX}${u.id}`, u.version);
    draw();
  };
  const databasePage = at(corePaths.observability("database"));
  const offer = update?.available;
  redraw(slot, [
    configBanner(configErrors),
    restartBanner(restartReasons(database, pools), databasePage),
    update && offer && !dismissed(offer, readDismissal()) ? updateBanner(update, dismiss) : null,
    ingest && ingestBanner(ingest),
    database && vacuumBanner(database, vacuumSeen(), databasePage, markVacuum),
    pluginBanner(updates, (id) => at(id ? corePaths.plugin(id) : corePaths.plugins()), seePlugins),
    telemetry && telemetryBanner(telemetry, answer),
  ]);
}

/** Reads `read` now and every `ms`, keeping its answer while `api` is still the one watched. Failures say nothing. */
function every(api: AdminApi, ms: number | null, read: () => Promise<void>) {
  const run = () => void read().catch(() => undefined);
  run();
  if (ms !== null) timers.push(setInterval(() => watching === api && run(), ms));
}

/** What the viewer may read decides what's asked: a viewer without the permission is never polled. */
function start(api: AdminApi, holds: (permission: string) => boolean) {
  const mine = <T>(apply: (value: T) => void) => (value: T) => {
    if (watching !== api) return;
    apply(value);
    draw();
  };
  if (holds("settings:manage")) {
    every(api, DATABASE_MS, () => api.getDatabaseStatus().then(mine((s) => (database = s))));
    every(api, null, () => api.getDbInfo().then(mine((i) => (pools = i))));
  }
  if (holds("plugins:read")) {
    every(api, PLUGINS_MS, () =>
      api.listPlugins().then(
        mine(({ plugins: list }) => {
          plugins = list;
          navBadges.set({ ...navBadges.get(), plugins: pluginBadge(list) });
        }),
      ),
    );
  }
  if (holds("dead-letters:read")) {
    const count = () => api.countDeadLetters().then(mine((n) => navBadges.set({ ...navBadges.get(), scripts: deadLetterBadge(n) })));
    every(api, DEAD_LETTERS_MS, count);
    recount = () => void count().catch(() => undefined);
  }
}

function watch() {
  const current = instance.get();
  const now = admission.get();
  const api = current && now.status === "in" ? current.api : undefined;
  if (api === watching) return draw();
  watching = api;
  for (const timer of timers) clearInterval(timer);
  timers = [];
  stopViewer?.();
  stopViewer = undefined;
  update = ingest = telemetry = database = pools = null;
  configErrors = [];
  plugins = [];
  recount = undefined;
  navBadges.set({});
  draw();
  if (!api || !current) return;
  // Each is said only when it can be read: an older server, or an admin without the permission, says nothing.
  every(api, POLL_MS, () => api.getUpdateStatus().then((status) => void (watching === api && ((update = status), draw()))));
  every(api, null, () => api.getIngestStatus().then((status) => void (watching === api && ((ingest = status), draw()))));
  every(api, null, () => api.telemetry.get().then((settings) => void (watching === api && ((telemetry = settings), draw()))));
  every(api, null, () => api.getInstanceInfo().then((info) => void (watching === api && ((configErrors = info.configErrors), draw()))));
  const viewer = viewerOf(current);
  const begin = () => {
    const known = viewer.get();
    if (!known.ready || watching !== api) return;
    stopViewer?.();
    stopViewer = undefined;
    start(api, known.holds);
  };
  stopViewer = viewer.subscribe(begin);
  begin();
}

instance.subscribe(watch);
admission.subscribe(watch);
document.addEventListener(DEAD_LETTERS_CHANGED, () => recount?.());
document.addEventListener("astro:page-load", () => {
  // A vacuum scheduled or cancelled on another page shows here without waiting for the poll.
  const api = watching;
  if (api && database) void api.getDatabaseStatus().then((s) => void (watching === api && ((database = s), draw())), () => undefined);
  draw();
});
watch();
