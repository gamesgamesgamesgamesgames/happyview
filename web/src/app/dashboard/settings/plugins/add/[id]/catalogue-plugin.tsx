"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { usePathname, useRouter, useSearchParams } from "next/navigation";

import { useOfficialPlugins } from "@/hooks/use-official-plugins";
import { NOT_INSTALLABLE_HERE } from "@/lib/error-message";
import {
  ApiError,
  addPlugin,
  getPlugins,
  previewPlugin,
  previewedVersion,
  type HeldLexicon,
  type PluginOrigin,
  type PluginPreview,
} from "@/lib/api";
import { URL_PLUGIN_ID, installedPluginHref } from "@/lib/plugin-routes";
import { acceptance } from "@/components/plugin-capabilities";
import {
  InstallAction,
  PluginDetail,
  type PluginView,
} from "@/components/plugin-detail";
import {
  ChannelSelect,
  LifecycleNotice,
  headInstallable,
  ReleaseStateBadge,
  orderedChannels,
  unavailableChannelCopy,
} from "@/components/plugin-lifecycle";
import { LexiconConflictNotice } from "@/components/plugin-lexicon-conflict";
import { PageBreadcrumbs } from "@/components/page-breadcrumbs";
import { SiteHeader } from "@/components/site-header";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";

const DEFAULT_CHANNEL = "latest";

/** A preview and the origin it was read from, so an answer for a channel no
 * longer selected is never shown as the current one. */
type Reading = {
  key: string;
  preview: PluginPreview | null;
  error: string | null;
  refused: boolean;
  conflicts: HeldLexicon[] | null;
};

export default function CataloguePlugin() {
  // The `[id]` segment carries the URL-encoded plugin id, which contains dots.
  const id = decodeURIComponent(
    usePathname().split("/").filter(Boolean).pop() ?? "",
  );
  const search = useSearchParams();
  const router = useRouter();
  const { byId, loading: catalogueLoading } = useOfficialPlugins();

  const [chosenChannel, setChosenChannel] = useState<string | null>(null);
  const [reading, setReading] = useState<Reading | null>(null);
  const [installing, setInstalling] = useState(false);
  const [installed, setInstalled] = useState(false);
  const [updates, setUpdates] = useState<ReadonlySet<string>>(new Set());
  const [installError, setInstallError] = useState<string | null>(null);
  const [previewRun, setPreviewRun] = useState(0);

  const entry = id === URL_PLUGIN_ID ? undefined : byId.get(id);
  const pastedUrl = search.get("manifest");
  const retired = entry?.lifecycle_state === "retired";
  // A catalogue entry is installed by its registry project; only a pasted
  // URL is installed from a URL.
  const byProject = Boolean(entry?.publisher_did) && !pastedUrl;

  const channelNames = useMemo(
    () => (entry ? orderedChannels(Object.keys(entry.channels)) : []),
    [entry],
  );
  // `latest` unless the project doesn't publish one; a choice wins.
  const channel =
    chosenChannel ??
    (channelNames.includes(DEFAULT_CHANNEL)
      ? DEFAULT_CHANNEL
      : (channelNames[0] ?? DEFAULT_CHANNEL));
  const head = entry?.channels[channel];
  const headRelease = entry?.releases.find((r) => r.version === head?.version);
  const headOk = headInstallable(head, entry?.releases);

  // Serialized so the preview effect runs when the origin changes, not each
  // time the catalogue poll hands back an equal entry.
  const originKey = useMemo(() => {
    let origin: PluginOrigin | null = null;
    if (pastedUrl) {
      origin = { url: pastedUrl };
    } else if (entry?.publisher_did && !retired && headOk) {
      // The server refuses to preview a version that may not be installed.
      origin = {
        registry: { did: entry.publisher_did, name: entry.id, channel },
      };
    }
    return origin ? JSON.stringify(origin) : null;
  }, [pastedUrl, entry, retired, headOk, channel]);

  useEffect(() => {
    if (!originKey) return;
    const origin = JSON.parse(originKey) as PluginOrigin;
    const controller = new AbortController();
    void previewPlugin(origin, controller.signal)
      .then((preview) =>
        setReading({
          key: originKey,
          preview,
          error: null,
          refused: false,
          conflicts: null,
        }),
      )
      .catch((e: unknown) => {
        if (controller.signal.aborted) return;
        setReading({
          key: originKey,
          preview: null,
          error: e instanceof Error ? e.message : String(e),
          refused: e instanceof ApiError && e.code === NOT_INSTALLABLE_HERE,
          conflicts:
            e instanceof ApiError ? (e.lexiconConflicts ?? null) : null,
        });
      });
    return () => controller.abort();
  }, [originKey, previewRun]);

  const current = reading && reading.key === originKey ? reading : null;
  const preview = current?.preview ?? null;
  // Derived rather than held: a `loading` flag the effect sets would render
  // once with the wrong value before correcting itself.
  const loadingPreview = originKey !== null && current === null;
  const conflicts = current?.conflicts ?? null;
  const error = installError ?? (conflicts ? null : (current?.error ?? null));

  useEffect(() => {
    if (!preview) return;
    void getPlugins()
      .then((r) => setInstalled(r.plugins.some((p) => p.id === preview.id)))
      // Not knowing costs an Install button that answers "already installed"
      // on click, which the server refuses safely.
      .catch(() => setInstalled(false));
  }, [preview]);

  const view: PluginView | null = useMemo(() => {
    if (!preview) return null;
    const registry = preview.registry;
    return {
      id: preview.id,
      name: preview.name,
      version: preview.version,
      description: preview.description,
      iconUrl: preview.icon_url ?? entry?.icon_url ?? null,
      // The preview reads the manifest, which has no banner field; the
      // catalogue is the only place one is published.
      bannerUrl: entry?.banner_url ?? null,
      type: preview.plugin_type,
      namespace: preview.namespace,
      capabilities: preview.capabilities,
      lexicons: preview.lexicons,
      dependencies: preview.dependencies,
      allowedHosts: preview.allowed_hosts,
      requiredSecrets: preview.required_secrets,
      sha256: preview.sha256,
      source: { kind: "url", url: preview.manifest_url },
      installed,
      updateAvailable: false,
      latestVersion: null,
      releases: entry?.releases ?? [],
      sections: entry?.sections ?? {},
      registry: registry
        ? {
            did: registry.did,
            channel: registry.channel,
            state: registry.state,
            reason:
              entry?.releases.find(
                (r) => r.version_uri === registry.version_uri,
              )?.reason ?? null,
            unresolved: false,
          }
        : null,
    };
  }, [preview, entry, installed]);

  const install = useCallback(async () => {
    if (!preview || !originKey) return;
    const origin = JSON.parse(originKey) as PluginOrigin;
    setInstalling(true);
    setInstallError(null);
    const accepted = {
      ...acceptance(preview.capabilities, preview.lexicons),
      update_lexicons: preview.lexicons
        .filter((l) => l.updatable && updates.has(l.id))
        .map((l) => l.id),
    };
    try {
      await addPlugin(
        "registry" in origin
          ? {
              registry: {
                ...origin.registry,
                expected_version: previewedVersion(preview),
              },
              ...accepted,
              preview_digest: preview.preview_digest,
            }
          : {
              url: preview.manifest_url,
              sha256: preview.sha256,
              ...accepted,
              preview_digest: preview.preview_digest,
            },
      );
      router.push(installedPluginHref(preview.id));
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        setInstallError(
          "The plugin changed since this page loaded. Review the updated details, then install again.",
        );
        setPreviewRun((n) => n + 1);
      } else {
        setInstallError(e instanceof Error ? e.message : String(e));
      }
      setInstalling(false);
    }
  }, [preview, originKey, router, updates]);

  const channelPicker =
    byProject && !retired && channelNames.length > 0 ? (
      <div className="flex flex-wrap items-center gap-3">
        <Label htmlFor="plugin-channel">Channel</Label>
        <ChannelSelect
          id="plugin-channel"
          channels={entry?.channels ?? null}
          releases={entry?.releases}
          value={channel}
          onValueChange={(next) => {
            setChosenChannel(next);
            setInstallError(null);
          }}
          disabled={installing}
        />
        {head ? (
          <ReleaseStateBadge state={head.state} installable={headOk} />
        ) : null}
      </div>
    ) : null;

  // What stops an install, if anything does. Each keeps the channel picker
  // beside it, so another channel is one choice away.
  const blocked = retired ? (
    <LifecycleNotice
      tone="danger"
      title="This plugin is retired by its publisher"
    >
      It can no longer be installed from the registry.
    </LifecycleNotice>
  ) : byProject && channelNames.length === 0 ? (
    <LifecycleNotice
      tone="warning"
      title="The registry lists no channels for this plugin"
    >
      There is no version to install yet.
    </LifecycleNotice>
  ) : byProject && head && !headOk ? (
    <LifecycleNotice
      tone={head.state === "retired" ? "danger" : "warning"}
      title={unavailableChannelCopy(channel, head.state)}
    >
      {headRelease?.reason ??
        (channelNames.length > 1
          ? "Pick another channel to install from."
          : "There is no version to install from it.")}
    </LifecycleNotice>
  ) : null;

  // Installable, but the publisher has said something an operator should
  // read before choosing it. The project and the version are deprecated
  // separately, and each notice says its own.
  const projectDeprecated = entry?.lifecycle_state === "deprecated";
  const versionDeprecated = byProject && headOk && head?.state === "deprecated";
  const caution =
    projectDeprecated || versionDeprecated ? (
      <div className="flex flex-col gap-3">
        {projectDeprecated ? (
          <LifecycleNotice
            tone="warning"
            title="This plugin is deprecated by its publisher"
          />
        ) : null}
        {versionDeprecated ? (
          <LifecycleNotice
            tone="warning"
            title={
              headRelease?.reason
                ? `Deprecated: ${headRelease.reason}`
                : "This version is deprecated by its publisher"
            }
          >
            It still installs, but its publisher recommends against it.
          </LifecycleNotice>
        ) : null}
      </div>
    ) : null;

  return (
    <>
      <SiteHeader title="Add plugin" />
      <PageBreadcrumbs
        crumbs={[
          { label: "Plugins", href: "/dashboard/settings/plugins" },
          { label: "Add plugin", href: "/dashboard/settings/plugins/add" },
          { label: preview?.name ?? entry?.name ?? "Plugin" },
        ]}
      />
      <div className="flex flex-1 flex-col gap-4 p-4 md:p-6">
        {error ? (
          <p
            role="alert"
            className="rounded-md border border-destructive/50 bg-destructive/10 p-3 text-sm text-destructive"
          >
            {error}
          </p>
        ) : null}

        {catalogueLoading ? null : channelPicker}
        {catalogueLoading || blocked ? null : caution}

        {catalogueLoading || loadingPreview ? (
          <div className="flex flex-col gap-4">
            <Skeleton className="h-24 w-full rounded-lg" />
            <Skeleton className="h-40 w-full rounded-lg" />
          </div>
        ) : blocked ? (
          <div className="flex flex-col items-start gap-4">
            {blocked}
            <Button variant="outline" size="sm" asChild>
              <Link href="/dashboard/settings/plugins/add">Find a plugin</Link>
            </Button>
          </div>
        ) : conflicts ? (
          <LexiconConflictNotice lexicons={conflicts} />
        ) : !view ? (
          <div className="flex flex-col items-start gap-3 rounded-lg border border-dashed p-8">
            <p className="text-sm font-medium">
              {current?.refused
                ? "This plugin can't be installed here"
                : pastedUrl
                  ? "Couldn't read that manifest"
                  : entry
                    ? "Couldn't read this plugin from the registry"
                    : "The registry doesn't list that plugin"}
            </p>
            <Button variant="outline" size="sm" asChild>
              <Link href="/dashboard/settings/plugins/add">Find a plugin</Link>
            </Button>
          </div>
        ) : (
          <PluginDetail
            plugin={view}
            lexiconUpdates={
              installed
                ? undefined
                : {
                    chosen: updates,
                    onChange: (id, update) =>
                      setUpdates((current) => {
                        const next = new Set(current);
                        if (update) next.add(id);
                        else next.delete(id);
                        return next;
                      }),
                  }
            }
            actions={
              <InstallAction
                installed={installed}
                installing={installing}
                onInstall={() => void install()}
              />
            }
          />
        )}
      </div>
    </>
  );
}
