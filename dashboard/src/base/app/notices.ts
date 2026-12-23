import type { AdminApi } from "../../core/data/api";
import type { IngestStatus, TelemetrySettings, UpdateStatus } from "../../core/data/types";
import { redraw } from "../../core/dom/h";
import { at } from "../root";
import { navigate } from "../router";
import { admission } from "./admission";
import { dismissed, ingestBanner, telemetryBanner, updateBanner, type Dismissal } from "./banners";
import { instance } from "./instance";

/** The update check runs once a day on the instance; the dashboard asks it this often. */
const POLL_MS = 30 * 60 * 1000;
const DISMISSED_KEY = "happyview:update-dismissed";

const readDismissal = (): Dismissal | null => {
  try {
    const raw = window.localStorage.getItem(DISMISSED_KEY);
    return raw ? (JSON.parse(raw) as Dismissal) : null;
  } catch {
    return null;
  }
};

let watching: AdminApi | undefined;
let timer: ReturnType<typeof setInterval> | undefined;
let update: UpdateStatus | null = null;
let ingest: IngestStatus | null = null;
let telemetry: TelemetrySettings | null = null;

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
    try {
      window.localStorage.setItem(DISMISSED_KEY, JSON.stringify({ version: offer.version, at: Date.now() }));
    } catch {
      // Private browsing: dismissed for this page only.
    }
    update = null;
    draw();
    document.querySelector<HTMLElement>("#hv-main")?.focus({ preventScroll: true });
  };
  const offer = update?.available;
  redraw(slot, [
    update && offer && !dismissed(offer, readDismissal()) ? updateBanner(update, dismiss) : null,
    ingest && ingestBanner(ingest),
    telemetry && telemetryBanner(telemetry, answer),
  ]);
}

function watch() {
  const current = instance.get();
  const now = admission.get();
  const api = current && now.status === "in" ? current.api : undefined;
  if (api === watching) return draw();
  watching = api;
  clearInterval(timer);
  update = ingest = telemetry = null;
  draw();
  if (!api) return;
  // Each is said only when it can be read: an older server, or an admin without the permission, says nothing.
  const readUpdate = () =>
    api.getUpdateStatus().then(
      (status) => watching === api && ((update = status), draw()),
      () => undefined,
    );
  readUpdate();
  timer = setInterval(readUpdate, POLL_MS);
  api.getIngestStatus().then(
    (status) => watching === api && ((ingest = status), draw()),
    () => undefined,
  );
  api.telemetry.get().then(
    (settings) => watching === api && ((telemetry = settings), draw()),
    () => undefined,
  );
}

instance.subscribe(watch);
admission.subscribe(watch);
document.addEventListener("astro:page-load", draw);
watch();
