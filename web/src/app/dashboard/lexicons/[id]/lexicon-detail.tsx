"use client";

import { useCallback, useEffect, useState } from "react";
import { IconPlus, IconScript, IconScriptX } from "@tabler/icons-react";
import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";

import { useCurrentUser } from "@/hooks/use-current-user";
import { CodePanels } from "@/components/code-panels";
import { LexiconServicesSheet } from "@/components/lexicon-services-sheet";
import { PublishingPanel } from "@/components/lexicon-publishing/publishing-panel";
import { DeleteLexiconDialog } from "@/components/lexicons/delete-lexicon-dialog";
import {
  addNetworkLexicon,
  deleteLexicon,
  deleteNetworkLexicon,
  getLexicon,
  getScripts,
  uploadLexicon,
} from "@/lib/api";
import type { LexiconDetail, LexiconSummary } from "@/types/lexicons";
import type { Script, TriggerKind } from "@/types/scripts";
import { BackfillHint } from "@/components/backfill-hint";
import { LifecycleNotice } from "@/components/plugin-lifecycle";
import { SiteHeader } from "@/components/site-header";
import { EditedSinceDeploy } from "@/components/project/edited-since-deploy";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";

export default function LexiconDetailPage() {
  const pathname = usePathname();
  const id = decodeURIComponent(
    pathname.split("/").filter(Boolean).pop() ?? "",
  );
  const { hasPermission } = useCurrentUser();
  const router = useRouter();
  const [lexicon, setLexicon] = useState<LexiconDetail | null>(null);
  // All scripts in the system — we filter to those targeting this
  // lexicon's id below. Best-effort: render an empty panel if the
  // scripts call fails so the rest of the page still works.
  const [scripts, setScripts] = useState<Script[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [savingIndexed, setSavingIndexed] = useState(false);
  const [servicesSheetOpen, setServicesSheetOpen] = useState(false);

  const [jsonText, setJsonText] = useState("");
  const [originalJson, setOriginalJson] = useState("");
  const [tokenCost, setTokenCost] = useState("");
  const [originalTokenCost, setOriginalTokenCost] = useState("");

  const load = useCallback(() => {
    // Fire both requests in parallel; the scripts list is best-effort.
    getScripts({ suffix: id })
      .then(setScripts)
      .catch(() => setScripts([]));
    getLexicon(id)
      .then((lex) => {
        setLexicon(lex);
        const json = JSON.stringify(lex.lexicon_json, null, 2);
        setJsonText(json);
        setOriginalJson(json);
        setTokenCost(lex.token_cost != null ? String(lex.token_cost) : "");
        setOriginalTokenCost(
          lex.token_cost != null ? String(lex.token_cost) : "",
        );
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, [id]);

  useEffect(() => {
    load();
  }, [load]);

  const isDirty = jsonText !== originalJson || tokenCost !== originalTokenCost;

  async function handleSave() {
    if (!lexicon) return;
    setSaving(true);
    setError(null);
    try {
      const lexiconJson = JSON.parse(jsonText);
      await uploadLexicon({
        lexicon_json: lexiconJson,
        backfill: lexicon.backfill,
        indexed: lexicon.indexed,
        token_cost: tokenCost ? Number(tokenCost) : null,
      });
      load();
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  // Changing one setting writes the lexicon again with every other setting
  // as stored. A network lexicon is written by tracking it again, which
  // fetches its current version; a manual one keeps its stored document, so
  // unsaved edits in the editor are neither sent nor discarded.
  async function handleIndexedChange(indexed: boolean) {
    if (!lexicon) return;
    setSavingIndexed(true);
    setError(null);
    try {
      if (lexicon.source === "network") {
        await addNetworkLexicon({
          nsid: lexicon.id,
          backfill: lexicon.backfill,
          indexed,
        });
        load();
      } else {
        await uploadLexicon({
          lexicon_json: lexicon.lexicon_json,
          backfill: lexicon.backfill,
          indexed,
          token_cost: lexicon.token_cost,
        });
        setLexicon(await getLexicon(id));
      }
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSavingIndexed(false);
    }
  }

  async function handleDelete(
    _lexicon: LexiconSummary,
    deleteRecords: boolean,
  ) {
    if (!lexicon) return;
    setDeleting(true);
    try {
      if (lexicon.source === "network") {
        await deleteNetworkLexicon(lexicon.id, deleteRecords);
      } else {
        await deleteLexicon(lexicon.id, deleteRecords);
      }
      router.push("/dashboard/lexicons");
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
      setDeleting(false);
    }
  }

  if (error && !lexicon) {
    return (
      <>
        <SiteHeader title="Lexicon" backHref="/dashboard/lexicons" />
        <div className="p-4 md:p-6">
          <p className="text-destructive text-sm">{error}</p>
        </div>
      </>
    );
  }

  if (!lexicon) {
    return (
      <>
        <SiteHeader title="Lexicon" backHref="/dashboard/lexicons" />
        <div className="p-4 md:p-6">
          <p className="text-muted-foreground text-sm">Loading...</p>
        </div>
      </>
    );
  }

  const isNetwork = lexicon.source === "network";
  const isRecord = lexicon.lexicon_type === "record";
  const projectPath = lexicon.layer === "project" ? lexicon.path : null;
  // A file on the instance's own disk owns this lexicon: it changes by
  // editing that file. A deployed project's lexicons are edited here.
  const locked = lexicon.locked;
  const pluginId = lexicon.layer === "plugin" ? lexicon.plugin_id : undefined;
  const readOnly = isNetwork || locked || pluginId !== undefined;

  // Triggers that target this lexicon's id, given its type.
  //
  // Record-type lexicons get the four `record.*` slots (the cascade
  // wildcard `record.index` listed first as the most common starting
  // point, then the three action-specific slots), plus `labeler.apply`
  // for "react to labels arriving on records of this type."
  // XRPC lexicons get the matching `xrpc.{query,procedure}` slot only.
  const targetingTriggers: { kind: TriggerKind; label: string }[] = isRecord
    ? [
        { kind: "record.index", label: "Default handler (any action)" },
        { kind: "record.create", label: "On create" },
        { kind: "record.update", label: "On update" },
        { kind: "record.delete", label: "On delete" },
        { kind: "labeler.apply", label: "On label applied" },
      ]
    : lexicon.lexicon_type === "query"
      ? [{ kind: "xrpc.query", label: "Query handler" }]
      : lexicon.lexicon_type === "procedure"
        ? [{ kind: "xrpc.procedure", label: "Procedure handler" }]
        : [];

  return (
    <div className="flex flex-col h-full max-h-screen md:max-h-[calc(100vh-((var(--spacing)*2)*2))] overflow-hidden">
      <SiteHeader title={lexicon.id} backHref="/dashboard/lexicons" />
      <div className="flex flex-col flex-1 min-h-0 gap-6 items-stretch overflow-hidden">
        <div className="p-4 md:p-6">
          {error && <p className="text-destructive text-sm mb-4">{error}</p>}

          <div className="empty:hidden mb-4">
            <BackfillHint />
          </div>

          {pluginId && lexicon.plugin_dropped_at ? (
            <div className="mb-4">
              <LifecycleNotice
                tone="warning"
                title={`The ${pluginId} plugin no longer ships this lexicon`}
              >
                It stays in use until you keep or remove it on the{" "}
                <Link
                  href={`/dashboard/settings/plugins/${encodeURIComponent(pluginId)}`}
                  className="underline"
                >
                  plugin&apos;s page
                </Link>
                .
              </LifecycleNotice>
            </div>
          ) : null}

          {/* Metadata */}
          <div className="grid grid-cols-2 gap-x-8 gap-y-3 sm:grid-cols-3 lg:grid-cols-4">
            <div>
              <Label className="text-muted-foreground">Type</Label>
              <div className="mt-1">
                <Badge variant="outline">{lexicon.lexicon_type}</Badge>
              </div>
            </div>
            <div>
              <Label className="text-muted-foreground">Source</Label>
              <div className="mt-1">
                <Badge variant={isNetwork ? "secondary" : "outline"}>
                  {lexicon.source}
                </Badge>
              </div>
            </div>
            <div>
              <Label className="text-muted-foreground">Revision</Label>
              <p className="mt-1 tabular-nums">{lexicon.revision}</p>
            </div>
            {lexicon.lexicon_type === "record" && (
              <div>
                {!locked && hasPermission("lexicons:create") ? (
                  <>
                    <Label htmlFor="indexed" className="text-muted-foreground">
                      Indexed
                    </Label>
                    <Switch
                      id="indexed"
                      className="mt-2"
                      checked={lexicon.indexed}
                      disabled={savingIndexed}
                      onCheckedChange={handleIndexedChange}
                    />
                  </>
                ) : (
                  <>
                    <Label className="text-muted-foreground">Indexed</Label>
                    <p className="mt-1">{lexicon.indexed ? "Yes" : "No"}</p>
                  </>
                )}
              </div>
            )}
            {lexicon.lexicon_type === "record" && (
              <div>
                <Label className="text-muted-foreground">Backfill</Label>
                <p className="mt-1">{lexicon.backfill ? "Yes" : "No"}</p>
              </div>
            )}
            {projectPath && (
              <div className="col-span-2">
                <Label className="text-muted-foreground">File</Label>
                <div className="mt-1 flex flex-wrap items-center gap-2">
                  <span className="font-mono text-sm break-all">
                    {projectPath}
                  </span>
                  <EditedSinceDeploy mark={lexicon.edited_since_deploy} />
                </div>
              </div>
            )}
            {lexicon.authority_did && (
              <div className="col-span-2">
                <Label className="text-muted-foreground">Authority DID</Label>
                <p className="mt-1 font-mono text-sm break-all">
                  {lexicon.authority_did}
                </p>
              </div>
            )}
            {projectPath && lexicon.shadows_stored && (
              <p className="text-muted-foreground text-xs">
                A stored version of this lexicon is kept and answers again if
                the file is removed.
              </p>
            )}
            {lexicon.created_at && (
              <div>
                <Label className="text-muted-foreground">Created</Label>
                <p className="mt-1 text-sm">
                  {new Date(lexicon.created_at).toLocaleString()}
                </p>
              </div>
            )}
            {lexicon.updated_at && (
              <div>
                <Label className="text-muted-foreground">Updated</Label>
                <p className="mt-1 text-sm">
                  {new Date(lexicon.updated_at).toLocaleString()}
                </p>
              </div>
            )}
            {lexicon.last_fetched_at && (
              <div>
                <Label className="text-muted-foreground">Last Fetched</Label>
                <p className="mt-1 text-sm">
                  {new Date(lexicon.last_fetched_at).toLocaleString()}
                </p>
              </div>
            )}
            {(lexicon.lexicon_type === "query" ||
              lexicon.lexicon_type === "procedure") && (
              <div>
                <Label htmlFor="token-cost" className="text-muted-foreground">
                  Token Cost
                </Label>
                <Input
                  id="token-cost"
                  type="number"
                  min={0}
                  className="mt-1 w-24"
                  placeholder="default"
                  value={tokenCost}
                  onChange={(e) => setTokenCost(e.target.value)}
                  disabled={locked || !hasPermission("lexicons:create")}
                />
              </div>
            )}
          </div>
        </div>

        <div className="flex flex-col md:flex-row flex-1 min-h-0 gap-6 px-4 md:px-6 overflow-auto">
          <CodePanels
            className="flex-1 min-h-0"
            jsonValue={jsonText}
            onJsonChange={readOnly ? undefined : setJsonText}
            jsonReadOnly={readOnly}
          />

          {(targetingTriggers.length > 0 || !isNetwork) && (
            <div className="flex flex-col gap-6 md:w-80 md:flex-shrink-0 lg:w-96">
              {!isNetwork && (
                <PublishingPanel
                  nsid={lexicon.id}
                  revision={lexicon.revision}
                  canPublish={hasPermission("lexicons:publish")}
                />
              )}
              {targetingTriggers.length > 0 && (
                <ScriptsTargetingPanel
                  lexiconId={lexicon.id}
                  scripts={scripts}
                  entries={targetingTriggers}
                  canManage={hasPermission("scripts:manage")}
                />
              )}
            </div>
          )}
        </div>

        <LexiconServicesSheet
          lexiconId={id}
          open={servicesSheetOpen}
          onOpenChange={setServicesSheetOpen}
        />

        {/* Actions */}
        <footer className="bg-sidebar-accent flex justify-between gap-2 ps-4 py-2 md:px-6 md:py-4 rounded-b-md">
          {locked ? (
            <p className="text-muted-foreground text-sm self-center">
              Defined by <span className="font-mono">{projectPath}</span>. Edit
              that file to change this lexicon.
            </p>
          ) : pluginId && lexicon.plugin_dropped_at ? null : pluginId ? (
            <p className="text-muted-foreground text-sm self-center">
              Installed by the <span className="font-mono">{pluginId}</span>{" "}
              plugin. Remove the plugin to delete it.
            </p>
          ) : lexicon.declared ? (
            <p className="text-muted-foreground text-sm self-center">
              Declared in <span className="font-mono">happyview.toml</span>.
              Remove it from the file to stop tracking it.
            </p>
          ) : (
            hasPermission("lexicons:delete") && (
              <DeleteLexiconDialog
                lexicon={lexicon}
                canDeleteRecords={hasPermission("records:delete-collection")}
                onConfirm={handleDelete}
                trigger={
                  <Button variant="destructive" disabled={deleting}>
                    {deleting ? "Deleting..." : "Delete Lexicon"}
                  </Button>
                }
              />
            )
          )}

          <div className="flex gap-2">
            {(lexicon.lexicon_type === "query" ||
              lexicon.lexicon_type === "procedure") && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => setServicesSheetOpen(true)}
              >
                Services
              </Button>
            )}
            {!locked && hasPermission("lexicons:create") && (
              <Button onClick={handleSave} disabled={!isDirty || saving}>
                {saving ? "Saving..." : "Save"}
              </Button>
            )}
          </div>
        </footer>
      </div>
    </div>
  );
}

function ScriptsTargetingPanel({
  lexiconId,
  scripts,
  entries,
  canManage,
}: {
  lexiconId: string;
  scripts: Script[];
  entries: { kind: TriggerKind; label: string }[];
  canManage: boolean;
}) {
  const byId = new Map(scripts.map((s) => [s.id, s]));
  const slots = entries.map((e) => {
    const triggerId = `${e.kind}:${lexiconId}`;
    const script = byId.get(triggerId);
    return { ...e, triggerId, script };
  });

  return (
    <div>
      <Label className="text-muted-foreground mb-3 block">Scripts</Label>

      <ul className="flex flex-col gap-2">
        {slots.map(({ kind, label, triggerId, script }) => (
          <li key={kind}>
            {script ? (
              <Link
                href={`/dashboard/settings/scripts/${encodeURIComponent(triggerId)}?lexicon=${encodeURIComponent(lexiconId)}`}
                className="group flex items-start gap-3 rounded-md border p-3 transition-colors hover:bg-accent/50"
              >
                <IconScript className="text-muted-foreground mt-0.5 size-4 flex-shrink-0" />
                <div className="flex-1 min-w-0">
                  <div className="text-sm font-medium group-hover:underline">
                    {label}
                  </div>
                  {script.description && (
                    <div className="text-muted-foreground text-xs mt-0.5">
                      {script.description}
                    </div>
                  )}
                </div>
              </Link>
            ) : canManage ? (
              <Link
                href={`/dashboard/settings/scripts/new?id=${encodeURIComponent(triggerId)}&lexicon=${encodeURIComponent(lexiconId)}`}
                className="group flex items-start gap-3 rounded-md border border-dashed p-3 transition-colors hover:bg-accent/50"
              >
                <IconPlus className="text-muted-foreground mt-0.5 size-4 flex-shrink-0" />
                <div className="text-muted-foreground text-sm group-hover:text-foreground group-hover:underline">
                  {label}
                </div>
              </Link>
            ) : (
              <div className="flex items-start gap-3 rounded-md border border-dashed p-3 opacity-50">
                <IconScriptX className="text-muted-foreground mt-0.5 size-4 flex-shrink-0" />
                <div className="text-muted-foreground text-sm">{label}</div>
              </div>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}
