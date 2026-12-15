"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Upload, Trash2 } from "lucide-react";
import Link from "next/link";

import { useCurrentUser } from "@/hooks/use-current-user";
import { useConfig } from "@/lib/config-context";
import {
  getSettings,
  getDbInfo,
  getCallerBudgets,
  upsertSetting,
  deleteSetting,
  uploadLogo,
  deleteLogo,
  countEvents,
  purgeEvents,
  SCRIPT_LIMIT_BOUNDS,
  SCRIPT_LIMIT_DEFAULTS,
  type ScriptLimitSettings,
  type SettingEntry,
  type DbInfo,
  type CallerBudgetsStatus,
  type EventPurgeFilter,
} from "@/lib/api";
import { SiteHeader } from "@/components/site-header";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";

import {
  type FieldKey,
  type SettingSource,
  settingWrites,
} from "./saved-settings";

type FieldConfig = {
  key: FieldKey;
  label: string;
  placeholder: string;
  description: string;
};

const FIELDS: FieldConfig[] = [
  {
    key: "app_name",
    label: "Instance Name",
    placeholder: "My HappyView Instance",
    description:
      "Display name for this instance. Shown in the sidebar and on the OAuth consent screen.",
  },
  {
    key: "client_uri",
    label: "Instance URI",
    placeholder: "https://example.com",
    description:
      "The public URL for this instance, linked from the OAuth consent screen.",
  },
  {
    key: "logo_uri",
    label: "Logo URI",
    placeholder: "https://example.com/logo.png",
    description:
      "External URL to a logo image. Overridden by an uploaded logo below.",
  },
  {
    key: "tos_uri",
    label: "Terms of Service URI",
    placeholder: "https://example.com/terms",
    description: "Link to your terms of service. Optional.",
  },
  {
    key: "policy_uri",
    label: "Privacy Policy URI",
    placeholder: "https://example.com/privacy",
    description: "Link to your privacy policy. Optional.",
  },
];

const SCRIPT_LIMIT_FIELDS: {
  key: keyof ScriptLimitSettings;
  label: string;
  description: string;
}[] = [
  {
    key: "script_instruction_limit",
    label: "Instruction limit",
    description:
      "Lua instructions a script may execute per run before it fails with a timeout; jobs are exempt.",
  },
  {
    key: "script_wall_clock_seconds",
    label: "Script wall clock (seconds)",
    description:
      "How long a query, procedure, record or label script may run by the clock. Time spent waiting on the host isn't counted, and jobs are exempt.",
  },
  {
    key: "script_request_seconds",
    label: "Request time (seconds)",
    description:
      "How long a query or procedure's script may take in all, including time spent waiting on the host, before the request fails with a timeout.",
  },
];

// A number input hands over "1e6", "1.5" and "-1" as typed, and the
// min/max attributes only bite on a form submit this page never makes, so
// the range is checked here, against the same bounds the server enforces.
function scriptLimitError(
  key: keyof ScriptLimitSettings,
  value: string,
): string | null {
  if (value === "") return null;
  const { min, max } = SCRIPT_LIMIT_BOUNDS[key];
  const n = /^\d+$/.test(value.trim()) ? Number(value) : NaN;
  if (n >= min && n <= max) return null;
  return `Enter a whole number from ${min.toLocaleString()} to ${max.toLocaleString()}.`;
}

const SOURCE_LABELS: Partial<Record<SettingSource, string>> = {
  env: "from env var",
  project: "from happyview.toml",
  platform: "set by your hosting provider",
};

function SourceLabel({ source }: { source: SettingSource }) {
  const label = SOURCE_LABELS[source];
  if (!label) return null;
  return <span className="text-xs text-muted-foreground">{label}</span>;
}

export default function GeneralSettingsPage() {
  const { hasPermission } = useCurrentUser();
  const { refreshConfig } = useConfig();
  const canManage = hasPermission("settings:manage");
  const canReadEvents = hasPermission("events:read");
  const canPurgeEvents = hasPermission("events:purge");

  const [values, setValues] = useState<Record<FieldKey, string>>({
    app_name: "",
    backfill_concurrent_dids_per_pds: "3",
    backfill_concurrent_pds: "10",
    backfill_concurrent_resolution: "100",
    backfill_retention_days: "28",
    client_uri: "",
    event_log_retention_days: "30",
    "feature.space_inspector_enabled": "",
    logo_uri: "",
    tos_uri: "",
    policy_uri: "",
    script_instruction_limit: "",
    script_wall_clock_seconds: "",
    script_request_seconds: "",
    space_access_log_retention_days: "",
    space_inspector_max_grant_minutes: "60",
    verbose_event_logging: "",
    xrpc_caller_budgets: "",
  });
  const [sources, setSources] = useState<Record<FieldKey, SettingSource>>({
    app_name: "unset",
    backfill_concurrent_dids_per_pds: "unset",
    backfill_concurrent_pds: "unset",
    backfill_concurrent_resolution: "unset",
    backfill_retention_days: "unset",
    client_uri: "unset",
    event_log_retention_days: "unset",
    "feature.space_inspector_enabled": "unset",
    logo_uri: "unset",
    tos_uri: "unset",
    policy_uri: "unset",
    script_instruction_limit: "unset",
    script_wall_clock_seconds: "unset",
    script_request_seconds: "unset",
    space_access_log_retention_days: "unset",
    space_inspector_max_grant_minutes: "unset",
    verbose_event_logging: "unset",
    xrpc_caller_budgets: "unset",
  });
  const [logoUploaded, setLogoUploaded] = useState(false);
  const [dbInfo, setDbInfo] = useState<DbInfo | null>(null);
  const [callerBudgets, setCallerBudgets] =
    useState<CallerBudgetsStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const [purgeFilter, setPurgeFilter] = useState<EventPurgeFilter>({});
  const [purgeCount, setPurgeCount] = useState<number | null>(null);
  const [purgeBusy, setPurgeBusy] = useState(false);
  const [purgeJobId, setPurgeJobId] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const entries = await getSettings();
      const byKey = new Map<string, SettingEntry>(
        entries.map((e) => [e.key, e]),
      );
      const val = (key: string, fallback: string) =>
        byKey.get(key)?.value ?? fallback;
      const src = (key: string) => byKey.get(key)?.source ?? "unset";
      setValues({
        app_name: val("app_name", ""),
        backfill_concurrent_dids_per_pds: val(
          "backfill_concurrent_dids_per_pds",
          "3",
        ),
        backfill_concurrent_pds: val("backfill_concurrent_pds", "10"),
        backfill_concurrent_resolution: val(
          "backfill_concurrent_resolution",
          "100",
        ),
        backfill_retention_days: val("backfill_retention_days", "28"),
        client_uri: val("client_uri", ""),
        event_log_retention_days: val("event_log_retention_days", "30"),
        "feature.space_inspector_enabled": val(
          "feature.space_inspector_enabled",
          "",
        ),
        logo_uri: val("logo_uri", ""),
        tos_uri: val("tos_uri", ""),
        policy_uri: val("policy_uri", ""),
        script_instruction_limit: val("script_instruction_limit", ""),
        script_wall_clock_seconds: val("script_wall_clock_seconds", ""),
        script_request_seconds: val("script_request_seconds", ""),
        // Left empty when unset: an empty field isn't saved, so the setting
        // keeps following the event log retention.
        space_access_log_retention_days: val(
          "space_access_log_retention_days",
          "",
        ),
        space_inspector_max_grant_minutes: val(
          "space_inspector_max_grant_minutes",
          "60",
        ),
        verbose_event_logging: val("verbose_event_logging", ""),
        xrpc_caller_budgets: val("xrpc_caller_budgets", ""),
      });
      setSources({
        app_name: src("app_name"),
        backfill_concurrent_dids_per_pds: src(
          "backfill_concurrent_dids_per_pds",
        ),
        backfill_concurrent_pds: src("backfill_concurrent_pds"),
        backfill_concurrent_resolution: src("backfill_concurrent_resolution"),
        backfill_retention_days: src("backfill_retention_days"),
        client_uri: src("client_uri"),
        event_log_retention_days: src("event_log_retention_days"),
        "feature.space_inspector_enabled": src(
          "feature.space_inspector_enabled",
        ),
        logo_uri: src("logo_uri"),
        tos_uri: src("tos_uri"),
        policy_uri: src("policy_uri"),
        script_instruction_limit: src("script_instruction_limit"),
        script_wall_clock_seconds: src("script_wall_clock_seconds"),
        script_request_seconds: src("script_request_seconds"),
        space_access_log_retention_days: src("space_access_log_retention_days"),
        space_inspector_max_grant_minutes: src(
          "space_inspector_max_grant_minutes",
        ),
        verbose_event_logging: src("verbose_event_logging"),
        xrpc_caller_budgets: src("xrpc_caller_budgets"),
      });
      setLogoUploaded(byKey.has("logo_data"));
      try {
        setDbInfo(await getDbInfo());
      } catch {
        // non-critical
      }
      try {
        setCallerBudgets(await getCallerBudgets());
      } catch {
        // non-critical
      }
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const fieldErrors = useMemo(() => {
    const errors: Partial<Record<keyof ScriptLimitSettings, string>> = {};
    for (const { key } of SCRIPT_LIMIT_FIELDS) {
      const message = scriptLimitError(key, values[key]);
      if (message) errors[key] = message;
    }
    return errors;
  }, [values]);
  const hasFieldErrors = Object.keys(fieldErrors).length > 0;

  // Each key is its own request, so one rejection must not abandon the rest:
  // the operator would read the banner as "nothing saved" while half the
  // form had been. Every key is sent, the failures are named together, and
  // their typed values survive the reload so they can be corrected and
  // resent.
  async function handleSave() {
    setError(null);
    setNotice(null);
    setSaving(true);
    const failed: { key: FieldKey; value: string; message: string }[] = [];
    for (const write of settingWrites(values, sources)) {
      try {
        if (write.action === "delete") {
          await deleteSetting(write.key);
        } else {
          await upsertSetting(write.key, write.value);
        }
      } catch (e: unknown) {
        const message = e instanceof Error ? e.message : String(e);
        failed.push({ key: write.key, value: values[write.key], message });
      }
    }
    try {
      await load();
      // The inspector switch changes which pages the dashboard shows.
      await refreshConfig();
      if (failed.length === 0) {
        setNotice("Settings saved.");
      } else {
        setValues((v) => ({
          ...v,
          ...Object.fromEntries(failed.map((f) => [f.key, f.value])),
        }));
        setError(
          `Could not save ${failed.map((f) => `${f.key} (${f.message})`).join(", ")}. Every other setting was saved.`,
        );
      }
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  async function handleLogoUpload(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    setError(null);
    try {
      await uploadLogo(file);
      setNotice("Logo uploaded.");
      await load();
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (fileInputRef.current) fileInputRef.current.value = "";
    }
  }

  async function handleLogoDelete() {
    setError(null);
    try {
      await deleteLogo();
      setNotice("Logo removed.");
      await load();
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  // Editing any filter invalidates the count, which re-disables Purge. The
  // count is a precondition, not a convenience: this page has no events table
  // in view, so it is the only thing between a mistyped bound and a mass delete.
  function updatePurgeFilter(key: keyof EventPurgeFilter, value: string) {
    setPurgeFilter((prev) => ({ ...prev, [key]: value }));
    setPurgeCount(null);
    setPurgeJobId(null);
  }

  async function handleCheckMatches() {
    setError(null);
    setPurgeBusy(true);
    const requested = purgeFilter;
    try {
      const { count } = await countEvents(requested);
      // Discard a stale resolution: if the filter changed while this request
      // was in flight, `purgeCount` must stay null rather than showing a count
      // computed for a filter that is no longer the one Purge would send.
      setPurgeFilter((cur) => {
        if (cur === requested) setPurgeCount(count);
        return cur;
      });
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPurgeBusy(false);
    }
  }

  async function handlePurge() {
    setError(null);
    setPurgeBusy(true);
    try {
      const { job_id } = await purgeEvents(purgeFilter);
      setPurgeJobId(job_id);
      setPurgeCount(null);
      setNotice("Purge started.");
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setPurgeBusy(false);
    }
  }

  const connectionEstimate = useMemo(() => {
    const pds = parseInt(values.backfill_concurrent_pds) || 10;
    const dids = parseInt(values.backfill_concurrent_dids_per_pds) || 3;
    const resolution = parseInt(values.backfill_concurrent_resolution) || 100;
    const needed = pds * dids + resolution + 4;
    const mainPool = dbInfo?.main_pool_size ?? 32;
    const total = needed + mainPool;
    const serverMax = dbInfo?.server_max_connections ?? null;
    return { needed, mainPool, total, serverMax };
  }, [values, dbInfo]);

  const connectionWarning = useMemo(() => {
    if (!connectionEstimate.serverMax) return null;
    if (connectionEstimate.total > connectionEstimate.serverMax) {
      return `These settings need ~${connectionEstimate.total} connections (${connectionEstimate.needed} backfill + ${connectionEstimate.mainPool} main), but the database allows ${connectionEstimate.serverMax}. Reduce concurrency or increase the database's max_connections.`;
    }
    return null;
  }, [connectionEstimate]);

  return (
    <>
      <SiteHeader title="General Settings" />
      <div className="flex flex-1 flex-col gap-6 p-4 md:p-6 max-w-3xl">
        {error && <p className="text-destructive text-sm">{error}</p>}
        {notice && (
          <p className="text-sm text-green-600 dark:text-green-400">{notice}</p>
        )}

        <div>
          <h2 className="text-lg font-semibold">Instance Identity</h2>
          <p className="text-muted-foreground text-sm">
            These values are used in the dashboard sidebar and on the OAuth
            consent screen.
          </p>
        </div>

        {FIELDS.map((field) => (
          <div key={field.key} className="flex flex-col gap-2">
            <div className="flex items-center justify-between">
              <Label htmlFor={field.key}>{field.label}</Label>
              <SourceLabel source={sources[field.key]} />
            </div>
            <Input
              id={field.key}
              value={values[field.key]}
              onChange={(e) =>
                setValues((v) => ({ ...v, [field.key]: e.target.value }))
              }
              placeholder={field.placeholder}
              disabled={!canManage}
            />
            <p className="text-muted-foreground text-xs">{field.description}</p>
          </div>
        ))}

        <div className="flex flex-col gap-2">
          <Label>Logo Upload</Label>
          <p className="text-muted-foreground text-xs">
            Max 5MB. Overrides the Logo URI above when set.
          </p>
          <div className="flex items-center gap-2">
            <input
              ref={fileInputRef}
              type="file"
              accept="image/*"
              className="hidden"
              onChange={handleLogoUpload}
              disabled={!canManage}
            />
            <Button
              type="button"
              variant="outline"
              onClick={() => fileInputRef.current?.click()}
              disabled={!canManage}
            >
              <Upload className="size-4 mr-2" />
              {logoUploaded ? "Replace logo" : "Upload logo"}
            </Button>
            {logoUploaded && (
              <Button
                type="button"
                variant="ghost"
                onClick={handleLogoDelete}
                disabled={!canManage}
              >
                <Trash2 className="size-4 mr-2" />
                Remove
              </Button>
            )}
            {logoUploaded && (
              <span className="text-xs text-muted-foreground">
                Current logo served at /settings/logo
              </span>
            )}
          </div>
        </div>

        <h2 className="text-lg font-semibold">Data Retention</h2>

        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between">
            <Label htmlFor="backfill_retention_days">
              Backfill Detail Retention (days)
            </Label>
            <SourceLabel source={sources["backfill_retention_days"]} />
          </div>
          <Input
            id="backfill_retention_days"
            type="number"
            min={0}
            step={1}
            value={values["backfill_retention_days"]}
            onChange={(e) =>
              setValues((v) => ({
                ...v,
                backfill_retention_days: e.target.value,
              }))
            }
            placeholder="28"
            disabled={!canManage}
          />
          <p className="text-muted-foreground text-xs">
            How long to keep per-repo detail data from completed backfill jobs.
            Set to 0 to keep indefinitely.
          </p>
        </div>

        <div>
          <h2 className="text-lg font-semibold">Backfill Performance</h2>
          <p className="text-muted-foreground text-sm">
            Tune concurrency limits for backfill jobs. Changes only apply to new
            or resumed jobs.
          </p>
          {dbInfo?.server_max_connections && (
            <p className="text-muted-foreground text-xs mt-1">
              Database limit: {dbInfo.server_max_connections} connections · Main
              pool: {connectionEstimate.mainPool} · Backfill estimate:{" "}
              {connectionEstimate.needed}
            </p>
          )}
          {connectionWarning && (
            <p className="text-sm text-destructive mt-2">{connectionWarning}</p>
          )}
        </div>

        {[
          {
            key: "backfill_concurrent_resolution" as const,
            id: "backfill_concurrent_resolution",
            label: "Concurrent PLC Resolutions",
            placeholder: "100",
            description:
              "How many DID document lookups to run in parallel during PDS resolution.",
          },
          {
            key: "backfill_concurrent_pds" as const,
            id: "backfill_concurrent_pds",
            label: "Concurrent PDS Hosts",
            placeholder: "10",
            description:
              "How many PDS servers to fetch records from simultaneously.",
          },
          {
            key: "backfill_concurrent_dids_per_pds" as const,
            id: "backfill_concurrent_dids_per_pds",
            label: "Concurrent DIDs per PDS",
            placeholder: "3",
            description:
              "How many repos to fetch concurrently from each PDS host.",
          },
        ].map((field) => (
          <div key={field.key} className="flex flex-col gap-2">
            <div className="flex items-center justify-between">
              <Label htmlFor={field.id}>{field.label}</Label>
              <SourceLabel source={sources[field.key]} />
            </div>
            <Input
              id={field.id}
              type="number"
              min={1}
              step={1}
              value={values[field.key]}
              onChange={(e) =>
                setValues((v) => ({ ...v, [field.key]: e.target.value }))
              }
              placeholder={field.placeholder}
              disabled={!canManage}
            />
            <p className="text-muted-foreground text-xs">{field.description}</p>
          </div>
        ))}

        <div>
          <h2 className="text-lg font-semibold">Scripts</h2>
          <p className="text-muted-foreground text-sm">
            Budgets for query, procedure, record and label scripts. Changes
            apply to the next run. Jobs are exempt from both.
          </p>
        </div>

        {SCRIPT_LIMIT_FIELDS.map((field) => (
          <div key={field.key} className="flex flex-col gap-2">
            <div className="flex items-center justify-between">
              <Label htmlFor={field.key}>{field.label}</Label>
              <SourceLabel source={sources[field.key]} />
              {sources[field.key] === "unset" && (
                <span className="text-xs text-muted-foreground">
                  default {SCRIPT_LIMIT_DEFAULTS[field.key]}
                </span>
              )}
            </div>
            <Input
              id={field.key}
              type="number"
              min={SCRIPT_LIMIT_BOUNDS[field.key].min}
              max={SCRIPT_LIMIT_BOUNDS[field.key].max}
              step={1}
              value={values[field.key]}
              onChange={(e) =>
                setValues((v) => ({ ...v, [field.key]: e.target.value }))
              }
              placeholder={SCRIPT_LIMIT_DEFAULTS[field.key]}
              disabled={!canManage}
              aria-invalid={fieldErrors[field.key] ? true : undefined}
              aria-describedby={
                fieldErrors[field.key] ? `${field.key}-error` : undefined
              }
            />
            {fieldErrors[field.key] && (
              <p id={`${field.key}-error`} className="text-destructive text-xs">
                {fieldErrors[field.key]}
              </p>
            )}
            <p className="text-muted-foreground text-xs">{field.description}</p>
          </div>
        ))}

        <h2 className="text-lg font-semibold">Rate Limits</h2>

        <div className="flex items-center justify-between gap-4">
          <div className="flex flex-col gap-1">
            <div className="flex items-center gap-2">
              <Label htmlFor="xrpc_caller_budgets">
                Per-Caller Rate Budgets
              </Label>
              <SourceLabel source={sources["xrpc_caller_budgets"]} />
            </div>
            <p className="text-muted-foreground text-xs">
              Give each caller without an API client a rate budget of its own on
              every XRPC route: a signed-in user&apos;s, else one per address.
              Off, they share one budget. Needs TRUSTED_PROXIES set to the
              reverse proxies in front of HappyView, so each caller is seen at
              its own address.
            </p>
            {callerBudgets && !callerBudgets.trusted_proxies_configured && (
              <p className="text-destructive text-xs">
                TRUSTED_PROXIES isn&apos;t set, so callers stay on one shared
                budget even with this on.
              </p>
            )}
          </div>
          <Switch
            id="xrpc_caller_budgets"
            checked={values.xrpc_caller_budgets.trim() === "per_caller"}
            onCheckedChange={(checked) =>
              setValues((v) => ({
                ...v,
                xrpc_caller_budgets: checked ? "per_caller" : "shared",
              }))
            }
            disabled={
              !canManage || sources["xrpc_caller_budgets"] === "platform"
            }
          />
        </div>

        <h2 className="text-lg font-semibold">Space Inspector</h2>

        <div className="flex items-center justify-between gap-4">
          <div className="flex flex-col gap-1">
            <div className="flex items-center gap-2">
              <Label htmlFor="feature.space_inspector_enabled">
                Enable Space Inspector
              </Label>
              <SourceLabel
                source={sources["feature.space_inspector_enabled"]}
              />
            </div>
            <p className="text-muted-foreground text-xs">
              Users with the Inspect Space Contents permission can read records
              and blobs in private spaces after they give a reason. Access
              expires, and every grant and read is logged under their account.
            </p>
          </div>
          <Switch
            id="feature.space_inspector_enabled"
            checked={
              values["feature.space_inspector_enabled"].trim().toLowerCase() ===
              "true"
            }
            onCheckedChange={(checked) =>
              setValues((v) => ({
                ...v,
                "feature.space_inspector_enabled": checked ? "true" : "false",
              }))
            }
            disabled={!canManage}
          />
        </div>

        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between">
            <Label htmlFor="space_inspector_max_grant_minutes">
              Maximum Access Length (minutes)
            </Label>
            <SourceLabel
              source={sources["space_inspector_max_grant_minutes"]}
            />
          </div>
          <Input
            id="space_inspector_max_grant_minutes"
            type="number"
            min={5}
            step={5}
            value={values["space_inspector_max_grant_minutes"]}
            onChange={(e) =>
              setValues((v) => ({
                ...v,
                space_inspector_max_grant_minutes: e.target.value,
              }))
            }
            placeholder="60"
            disabled={
              !canManage ||
              sources["space_inspector_max_grant_minutes"] === "platform"
            }
          />
          <p className="text-muted-foreground text-xs">
            The longest a moderator can request access for. Requests default to
            60 minutes or this value, whichever is shorter.
          </p>
        </div>

        <h2 className="text-lg font-semibold">Event Logs</h2>

        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between">
            <Label htmlFor="event_log_retention_days">
              Event Log Retention (days)
            </Label>
            <SourceLabel source={sources["event_log_retention_days"]} />
          </div>
          <Input
            id="event_log_retention_days"
            type="number"
            min={0}
            step={1}
            value={values["event_log_retention_days"]}
            onChange={(e) =>
              setValues((v) => ({
                ...v,
                event_log_retention_days: e.target.value,
              }))
            }
            placeholder="30"
            disabled={!canManage}
          />
          <p className="text-muted-foreground text-xs">
            Delete event log entries older than this many days. 0 disables
            automatic cleanup. Changes take effect within an hour.
          </p>
        </div>

        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between">
            <Label htmlFor="space_access_log_retention_days">
              Space Access Log Retention (days)
            </Label>
            <SourceLabel source={sources["space_access_log_retention_days"]} />
          </div>
          <Input
            id="space_access_log_retention_days"
            type="number"
            min={0}
            step={1}
            value={values["space_access_log_retention_days"]}
            onChange={(e) =>
              setValues((v) => ({
                ...v,
                space_access_log_retention_days: e.target.value,
              }))
            }
            placeholder={
              values.event_log_retention_days.trim() === "0" ? "0" : "365"
            }
            disabled={
              !canManage ||
              sources["space_access_log_retention_days"] === "platform"
            }
          />
          <p className="text-muted-foreground text-xs">
            How long to keep records of space access: grants, the reads made
            under them, inspector changes, and purges. These can&apos;t be
            purged by hand. 0 keeps them forever. Left blank, it keeps them
            forever while event log retention is 0, and for 365 days otherwise.
          </p>
        </div>

        <div className="flex items-center justify-between">
          <div className="flex flex-col gap-1">
            <div className="flex items-center gap-2">
              <Label htmlFor="verbose_event_logging">
                Verbose Event Logging
              </Label>
              <SourceLabel source={sources["verbose_event_logging"]} />
            </div>
            <p className="text-muted-foreground text-xs">
              Log every record index, hook execution, and hook skip to the event
              log. Generates high write volume and <em>will</em> cause issues if
              you&apos;re indexing high-traffic collections. Recommended to only
              use for debugging.
            </p>
          </div>
          <Switch
            id="verbose_event_logging"
            checked={values.verbose_event_logging.toLowerCase() === "true"}
            onCheckedChange={(checked) =>
              setValues((v) => ({
                ...v,
                verbose_event_logging: checked ? "true" : "false",
              }))
            }
            disabled={!canManage}
          />
        </div>

        <div className="flex justify-end pt-2">
          <Button
            onClick={handleSave}
            disabled={
              !canManage || saving || !!connectionWarning || hasFieldErrors
            }
          >
            {saving ? "Saving..." : "Save changes"}
          </Button>
        </div>

        {(canReadEvents || canPurgeEvents) && (
          <section className="space-y-4 border-t pt-6">
            <div>
              <h2 className="text-lg font-medium">Purge Event Logs</h2>
              <p className="text-muted-foreground text-sm">
                Delete event log entries matching a filter. Leave every field
                blank to match all entries. Runs as a background job you can
                pause or cancel.
              </p>
            </div>

            <div className="grid gap-4 sm:grid-cols-2">
              {(
                [
                  ["event_type", "Event Type", "record.skipped"],
                  ["category", "Category", "record,script"],
                  ["severity", "Severity", "info,warn,error"],
                  ["subject", "Subject contains", "did:plc:..."],
                  ["after", "After (RFC3339)", "2026-07-01T00:00:00Z"],
                  ["before", "Before (RFC3339)", "2026-08-01T00:00:00Z"],
                ] as const
              ).map(([key, label, placeholder]) => (
                <div key={key} className="space-y-2">
                  <Label htmlFor={`purge-${key}`}>{label}</Label>
                  <Input
                    id={`purge-${key}`}
                    value={purgeFilter[key] ?? ""}
                    placeholder={placeholder}
                    onChange={(e) => updatePurgeFilter(key, e.target.value)}
                    disabled={!canPurgeEvents || purgeBusy}
                  />
                </div>
              ))}
            </div>

            <div className="flex items-center gap-3">
              <Button
                variant="outline"
                onClick={handleCheckMatches}
                disabled={!canReadEvents || purgeBusy}
              >
                Check matches
              </Button>
              <Button
                variant="destructive"
                onClick={handlePurge}
                disabled={
                  !canPurgeEvents ||
                  purgeBusy ||
                  purgeCount === null ||
                  purgeCount === 0
                }
              >
                Purge
              </Button>
              {purgeCount !== null && (
                <span className="text-sm">
                  This will delete {purgeCount.toLocaleString()} events.
                </span>
              )}
              {purgeJobId && (
                <Link
                  href="/dashboard/jobs"
                  className="text-sm underline underline-offset-4"
                >
                  View job progress
                </Link>
              )}
            </div>
          </section>
        )}
      </div>
    </>
  );
}
