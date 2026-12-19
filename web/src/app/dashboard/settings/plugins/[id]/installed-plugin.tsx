"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";
import {
  ArrowUpCircle,
  GitBranch,
  Loader2,
  RefreshCw,
  Trash2,
} from "lucide-react";

import { useCurrentUser } from "@/hooks/use-current-user";
import { useOfficialPlugins } from "@/hooks/use-official-plugins";
import {
  checkPluginUpdate,
  getPluginAllowedHosts,
  getPluginSecrets,
  getPluginSettings,
  getPlugins,
  removePlugin,
  updatePluginAllowedHosts,
  updatePluginSecrets,
  updatePluginSettings,
  type PluginSettingDefinition,
} from "@/lib/api";
import { PluginSettingsForm } from "@/components/plugin-settings-form";
import {
  draftFromStored,
  valuesFromDraft,
  type SettingDraft,
} from "@/lib/plugin-settings";
import type { PluginSummary } from "@/types/plugins";
import { reloadInstalledPlugin, type ReloadOutcome } from "@/lib/plugin-reload";
import { visibleCapabilities } from "@/components/plugin-capabilities";
import { PluginDetail, type PluginView } from "@/components/plugin-detail";
import { PluginUpdateDialog } from "@/components/plugin-update-dialog";
import { PluginChannelDialog } from "@/components/plugin-channel-dialog";
import { PluginReloadConsentDialog } from "@/components/plugin-reload-consent-dialog";
import {
  PluginDroppedLexiconsDialog,
  PluginRemoveDialog,
} from "@/components/plugin-remove-dialog";
import {
  LifecycleNotice,
  channelsFor,
  unavailableChannelCopy,
} from "@/components/plugin-lifecycle";
import { PageBreadcrumbs } from "@/components/page-breadcrumbs";
import { SiteHeader } from "@/components/site-header";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";

/**
 * What the publisher has since said about the installed version, and about
 * where its channel now points. A retired or unavailable version keeps
 * running, so this is the only place an operator learns of it.
 */
function LifecycleNotices({ plugin }: { plugin: PluginSummary }) {
  const registry = plugin.registry;
  if (!registry) return null;
  if (registry.unresolved) {
    return (
      <LifecycleNotice
        tone="info"
        title="Unresolved: not matched to a registry project"
      >
        This plugin was installed from a URL that no registry project matched,
        so it doesn&apos;t follow a channel, has no lifecycle state, and
        isn&apos;t offered updates. It is matched again each time the catalogue
        refreshes. To get updates now, remove it and add it from the registry.
      </LifecycleNotice>
    );
  }

  const notices: React.ReactNode[] = [];
  const reason = registry.installed_reason;
  switch (registry.installed_state) {
    case "retired":
      notices.push(
        <LifecycleNotice
          key="installed"
          tone="danger"
          title="This version is retired by its publisher"
        >
          {reason ? <p>{reason}</p> : null}
          <p>It keeps running until you update, switch channel or remove it.</p>
        </LifecycleNotice>,
      );
      break;
    case "deprecated":
      notices.push(
        <LifecycleNotice
          key="installed"
          tone="warning"
          title={
            reason
              ? `Deprecated: ${reason}`
              : "This version is deprecated by its publisher"
          }
        />,
      );
      break;
    case "unavailable":
      notices.push(
        <LifecycleNotice
          key="installed"
          tone="warning"
          title="This version is no longer available from the registry"
        >
          {reason ? <p>{reason}</p> : null}
          <p>
            It keeps running, but it can&apos;t be reloaded from the registry.
          </p>
        </LifecycleNotice>,
      );
      break;
  }

  // The channel moved somewhere that can't be installed, so no update is
  // offered; without this the plugin would look current.
  if (registry.channel && plugin.latest_version_installable === false) {
    notices.push(
      <LifecycleNotice
        key="channel"
        tone="warning"
        title={unavailableChannelCopy(
          registry.channel,
          plugin.latest_state ?? registry.channel_state,
        )}
      >
        Nothing is offered until it moves to a version that can be installed.
      </LifecycleNotice>,
    );
  }

  return notices.length > 0 ? (
    <div className="flex flex-col gap-3">{notices}</div>
  ) : null;
}

function DroppedLexiconsNotice({
  plugin,
  canChange,
  onChoose,
}: {
  plugin: PluginSummary;
  canChange: boolean;
  onChoose: () => void;
}) {
  const dropped = plugin.dropped_lexicons;
  if (dropped.length === 0) return null;
  return (
    <LifecycleNotice
      tone="warning"
      title={
        dropped.length === 1
          ? "This version no longer ships a lexicon it installed"
          : `This version no longer ships ${dropped.length} lexicons it installed`
      }
    >
      <p className="font-mono">{dropped.join(", ")}</p>
      <p>
        {dropped.length === 1 ? "It stays" : "They stay"} in use until you keep
        or remove {dropped.length === 1 ? "it" : "them"}.
      </p>
      {canChange ? (
        <Button variant="outline" size="sm" className="mt-2" onClick={onChoose}>
          Keep or remove
        </Button>
      ) : null}
    </LifecycleNotice>
  );
}

function NotLoadedNotice({
  plugin,
  canChange,
  onReload,
}: {
  plugin: PluginSummary;
  canChange: boolean;
  onReload: () => void;
}) {
  if (plugin.loaded) return null;
  const beyond = plugin.beyond_consent;
  return (
    <LifecycleNotice
      tone="danger"
      title={
        beyond.length > 0
          ? "Not loaded: it needs more than you accepted to start"
          : "Not loaded: it failed to load when HappyView started"
      }
    >
      {beyond.length > 0 ? (
        <p className="font-mono">{beyond.join(", ")}</p>
      ) : null}
      {plugin.record_scripts.length > 0 ? (
        <p>Its record scripts don&apos;t run until it loads.</p>
      ) : null}
      {canChange ? (
        <Button variant="outline" size="sm" className="mt-2" onClick={onReload}>
          {beyond.length > 0 ? "Review and reload" : "Reload"}
        </Button>
      ) : null}
    </LifecycleNotice>
  );
}

function BeyondConsentNotice({
  plugin,
  canChange,
  onReview,
}: {
  plugin: PluginSummary;
  canChange: boolean;
  onReview: () => void;
}) {
  const beyond = plugin.beyond_consent;
  if (!plugin.loaded || beyond.length === 0) return null;
  return (
    <LifecycleNotice
      tone="warning"
      title="Its manifest now asks for more than you accepted"
    >
      <p className="font-mono">{beyond.join(", ")}</p>
      <p>It runs without these until you reload it and accept them.</p>
      {canChange ? (
        <Button variant="outline" size="sm" className="mt-2" onClick={onReview}>
          Review and reload
        </Button>
      ) : null}
    </LifecycleNotice>
  );
}

/** Only `network:request:defined` has a host list the operator may set. */
function managesHosts(plugin: PluginSummary): boolean {
  return visibleCapabilities(plugin.capabilities).some(
    (c) => c.name === "network:request:defined",
  );
}

export default function InstalledPlugin() {
  // The `[id]` segment carries the URL-encoded plugin id, which contains dots.
  const id = decodeURIComponent(
    usePathname().split("/").filter(Boolean).pop() ?? "",
  );
  const router = useRouter();
  const { hasPermission } = useCurrentUser();
  const { byId } = useOfficialPlugins();

  const [plugin, setPlugin] = useState<PluginSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<"reload" | "check" | "remove" | null>(null);

  const [secrets, setSecrets] = useState<Record<string, string>>({});
  const [hosts, setHosts] = useState<string[]>([]);
  const [settingDefs, setSettingDefs] = useState<PluginSettingDefinition[]>([]);
  const [settingDraft, setSettingDraft] = useState<
    Record<string, SettingDraft>
  >({});
  const [saving, setSaving] = useState(false);
  const [updateOpen, setUpdateOpen] = useState(false);
  const [channelOpen, setChannelOpen] = useState(false);
  const [removeOpen, setRemoveOpen] = useState(false);
  const [droppedOpen, setDroppedOpen] = useState(false);
  const [reloadConsent, setReloadConsent] = useState<Extract<
    ReloadOutcome,
    { kind: "consent" }
  > | null>(null);

  // The permissions the admin API checks: every change but removal is
  // `plugins:create`.
  const canChange = hasPermission("plugins:create");
  const canRemove = hasPermission("plugins:delete");
  const canKeepLexicons = hasPermission("lexicons:create");

  const load = useCallback(async () => {
    try {
      const response = await getPlugins();
      setPlugin(response.plugins.find((p) => p.id === id) ?? null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [id]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!plugin?.loaded) return;
    let cancelled = false;
    void (async () => {
      try {
        const stored = await getPluginSecrets(plugin.id);
        const next: Record<string, string> = {};
        for (const secret of plugin.required_secrets) {
          next[secret.key] = stored.secrets[secret.key] ?? "";
        }
        if (cancelled) return;
        setSecrets(next);
        if (managesHosts(plugin)) {
          const answered = await getPluginAllowedHosts(plugin.id);
          if (cancelled) return;
          setHosts([...answered.hosts, ""]);
        } else {
          setHosts([]);
        }
        const settings = await getPluginSettings(plugin.id);
        if (cancelled) return;
        setSettingDefs(settings.definitions);
        setSettingDraft(draftFromStored(settings.definitions, settings.stored));
      } catch {
        // Configuration is a tab, not the page. Failing to read it should not
        // take the plugin's identity down with it.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [plugin]);

  const view: PluginView | null = useMemo(() => {
    if (!plugin) return null;
    // A registry install's releases are its own project's; another
    // publisher's project can hold the same name in the catalogue.
    const listed = byId.get(plugin.registry?.name ?? plugin.id);
    const catalogue =
      plugin.registry?.did && listed?.publisher_did !== plugin.registry.did
        ? undefined
        : listed;
    return {
      id: plugin.id,
      name: plugin.name,
      version: plugin.version,
      description: plugin.description,
      iconUrl: plugin.icon_url,
      bannerUrl: plugin.banner_url,
      type: plugin.plugin_type,
      namespace: plugin.namespace,
      capabilities: plugin.capabilities,
      lexicons: plugin.shipped_lexicons,
      dependencies: plugin.dependencies,
      allowedHosts: plugin.allowed_hosts,
      requiredSecrets: plugin.required_secrets,
      sha256: plugin.sha256,
      source: { kind: plugin.source, url: plugin.url },
      installed: true,
      updateAvailable: plugin.update_available,
      latestVersion: plugin.latest_version ?? null,
      releases: catalogue?.releases ?? plugin.pending_releases,
      sections: catalogue?.sections ?? {},
      registry: plugin.registry
        ? {
            did: plugin.registry.did,
            channel: plugin.registry.channel,
            state: plugin.registry.installed_state,
            reason: plugin.registry.installed_reason,
            unresolved: plugin.registry.unresolved,
          }
        : null,
    };
  }, [plugin, byId]);

  async function run(
    kind: "reload" | "check" | "remove",
    action: () => Promise<unknown>,
  ) {
    setBusy(kind);
    setError(null);
    try {
      await action();
      if (kind === "remove") {
        router.push("/dashboard/settings/plugins");
        return;
      }
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  function reload() {
    void run("reload", async () => {
      if (!plugin) return;
      const outcome = await reloadInstalledPlugin(plugin);
      if (outcome.kind === "consent") setReloadConsent(outcome);
    });
  }

  async function saveSettings() {
    if (!plugin) return;
    setSaving(true);
    setError(null);
    try {
      await updatePluginSecrets(plugin.id, secrets);
      if (managesHosts(plugin)) {
        const trimmed = hosts.map((h) => h.trim()).filter(Boolean);
        const answered = await updatePluginAllowedHosts(plugin.id, trimmed);
        setHosts([...answered.hosts, ""]);
      }
      if (settingDefs.length > 0) {
        const answered = await updatePluginSettings(
          plugin.id,
          valuesFromDraft(settingDefs, settingDraft),
        );
        setSettingDraft(draftFromStored(answered.definitions, answered.stored));
      }
      await load();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  // Only a registry install follows a channel; any other has none to switch.
  const followsProject = Boolean(plugin?.registry?.did && plugin.registry.name);
  const projectEntry = plugin?.registry
    ? byId.get(plugin.registry.name ?? plugin.id)
    : undefined;
  const projectChannels = plugin?.registry
    ? channelsFor(projectEntry, plugin.registry.did)
    : null;
  // Only the install's own project's releases; `channelsFor` says whether
  // the entry is that project.
  const projectReleases =
    projectChannels && projectEntry ? projectEntry.releases : [];

  const hasSettings =
    plugin !== null &&
    plugin.loaded &&
    canChange &&
    (plugin.required_secrets.length > 0 ||
      managesHosts(plugin) ||
      settingDefs.length > 0);

  return (
    <>
      <SiteHeader title="Plugins" />
      <PageBreadcrumbs
        crumbs={[
          { label: "Plugins", href: "/dashboard/settings/plugins" },
          { label: plugin?.name ?? id },
        ]}
      />
      <div className="flex flex-1 flex-col gap-4 p-4 md:p-6">
        {error ? (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        ) : null}

        {loading ? (
          <div className="flex flex-col gap-4">
            <Skeleton className="h-24 w-full rounded-lg" />
            <Skeleton className="h-40 w-full rounded-lg" />
          </div>
        ) : !view ? (
          <div className="flex flex-col items-start gap-3 rounded-lg border border-dashed p-8">
            <p className="text-sm font-medium">No plugin with that id</p>
            <p className="text-sm text-muted-foreground">
              <span className="font-mono text-xs">{id}</span> is not installed.
            </p>
            <Button variant="outline" size="sm" asChild>
              <Link href="/dashboard/settings/plugins">Installed plugins</Link>
            </Button>
          </div>
        ) : (
          <>
            {plugin ? (
              <NotLoadedNotice
                plugin={plugin}
                canChange={canChange}
                onReload={reload}
              />
            ) : null}
            {plugin ? <LifecycleNotices plugin={plugin} /> : null}
            {plugin ? (
              <BeyondConsentNotice
                plugin={plugin}
                canChange={canChange}
                onReview={reload}
              />
            ) : null}
            {plugin ? (
              <DroppedLexiconsNotice
                plugin={plugin}
                canChange={canChange}
                onChoose={() => setDroppedOpen(true)}
              />
            ) : null}
            <PluginDetail
              plugin={view}
              actions={
                canChange || canRemove ? (
                  <>
                    {canChange &&
                    plugin?.loaded &&
                    plugin.update_available &&
                    followsProject ? (
                      <Button onClick={() => setUpdateOpen(true)}>
                        <ArrowUpCircle />
                        Update
                      </Button>
                    ) : null}
                    {canChange && plugin?.loaded && followsProject ? (
                      <Button
                        variant="outline"
                        onClick={() => setChannelOpen(true)}
                        disabled={busy !== null}
                      >
                        <GitBranch />
                        Switch channel
                      </Button>
                    ) : null}
                    {canChange ? (
                      <>
                        <Button
                          variant="outline"
                          onClick={reload}
                          disabled={busy !== null}
                        >
                          {busy === "reload" ? (
                            <Loader2 className="animate-spin" />
                          ) : (
                            <RefreshCw />
                          )}
                          Reload
                        </Button>
                        {plugin?.loaded ? (
                          <Button
                            variant="outline"
                            onClick={() =>
                              void run("check", () => checkPluginUpdate(id))
                            }
                            disabled={busy !== null}
                          >
                            {busy === "check" ? (
                              <Loader2 className="animate-spin" />
                            ) : null}
                            Check for update
                          </Button>
                        ) : null}
                      </>
                    ) : null}
                    {canRemove ? (
                      <Button
                        variant="destructive"
                        onClick={() =>
                          plugin?.lexicons.length ||
                          plugin?.dropped_lexicons.length
                            ? setRemoveOpen(true)
                            : void run("remove", () => removePlugin(id))
                        }
                        disabled={busy !== null}
                      >
                        {busy === "remove" ? (
                          <Loader2 className="animate-spin" />
                        ) : (
                          <Trash2 />
                        )}
                        Remove
                      </Button>
                    ) : null}
                  </>
                ) : null
              }
              settings={
                hasSettings && plugin ? (
                  <div className="flex max-w-xl flex-col gap-4">
                    {plugin.required_secrets.map((secret) => (
                      <div key={secret.key} className="flex flex-col gap-2">
                        <Label htmlFor={`secret-${secret.key}`}>
                          {secret.name}
                        </Label>
                        <Input
                          id={`secret-${secret.key}`}
                          type="password"
                          autoComplete="off"
                          placeholder={secret.key}
                          value={secrets[secret.key] ?? ""}
                          onChange={(e) =>
                            setSecrets((prev) => ({
                              ...prev,
                              [secret.key]: e.target.value,
                            }))
                          }
                        />
                        {secret.description ? (
                          <p className="text-xs text-muted-foreground">
                            {secret.description}
                          </p>
                        ) : null}
                      </div>
                    ))}

                    {managesHosts(plugin) ? (
                      <div className="flex flex-col gap-2">
                        <Label>Allowed hosts</Label>
                        {hosts.map((host, index) => (
                          <Input
                            key={index}
                            value={host}
                            placeholder="api.example.com"
                            onChange={(e) => {
                              const next = [...hosts];
                              next[index] = e.target.value;
                              setHosts([...next.filter((h) => h.trim()), ""]);
                            }}
                          />
                        ))}
                        <p className="text-xs text-muted-foreground">
                          A leading <code className="font-mono">*.</code> allows
                          subdomains.
                        </p>
                      </div>
                    ) : null}

                    <PluginSettingsForm
                      definitions={settingDefs}
                      draft={settingDraft}
                      onChange={(key, value) =>
                        setSettingDraft((prev) => ({ ...prev, [key]: value }))
                      }
                      disabled={saving}
                    />

                    <div className="flex items-center gap-3">
                      <Button
                        onClick={saveSettings}
                        disabled={saving}
                        size="sm"
                      >
                        {saving ? <Loader2 className="animate-spin" /> : null}
                        Save
                      </Button>
                      {plugin.secrets_configured ? null : (
                        <span className="text-xs text-muted-foreground">
                          Not configured
                        </span>
                      )}
                    </div>
                  </div>
                ) : undefined
              }
            />
          </>
        )}
      </div>

      {plugin && followsProject ? (
        <PluginChannelDialog
          plugin={plugin}
          channels={projectChannels}
          releases={projectReleases}
          open={channelOpen}
          onOpenChange={setChannelOpen}
          onSwitched={() => void load()}
        />
      ) : null}

      <PluginRemoveDialog
        plugin={plugin}
        open={removeOpen}
        canKeep={canKeepLexicons}
        onClose={() => setRemoveOpen(false)}
        onDone={() => router.push("/dashboard/settings/plugins")}
      />
      <PluginDroppedLexiconsDialog
        plugin={plugin}
        open={droppedOpen}
        canKeep={canKeepLexicons}
        onClose={() => setDroppedOpen(false)}
        onDone={() => {
          setDroppedOpen(false);
          void load();
        }}
      />
      <PluginReloadConsentDialog
        plugin={plugin}
        consent={reloadConsent}
        onClose={() => setReloadConsent(null)}
        onReloaded={() => {
          setReloadConsent(null);
          void load();
        }}
      />

      <PluginUpdateDialog
        plugin={plugin}
        open={updateOpen}
        onOpenChange={setUpdateOpen}
        onUpdated={() => {
          setUpdateOpen(false);
          void load();
        }}
      />
    </>
  );
}
