"use client";

import { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  Copy,
  CopyPlus,
  Check,
  KeyRound,
  LockKeyhole,
  RefreshCw,
  ShieldAlert,
  Trash2,
  ExternalLink,
} from "lucide-react";
import { toast } from "sonner";

import { useConfig } from "@/lib/config-context";
import { useCurrentUser } from "@/hooks/use-current-user";
import { toastError } from "@/lib/format";
import { docsUrl } from "@/lib/docs";
import {
  ApiError,
  getApiClients,
  createApiClient,
  updateApiClient,
  deleteApiClient,
  getApiClientAuthKey,
  provisionApiClientAuthKey,
  recheckApiClientAuthKey,
  rotateApiClientAuthKey,
  listApiClientAuthKeys,
  revokeApiClientAuthKey,
  revokeAllApiClientAuthKeys,
  listApiClientSecrets,
  createApiClientSecret,
  revokeApiClientSecret,
} from "@/lib/api";
import type {
  ApiClientSummary,
  CreateApiClientResponse,
  ApiClientAuthKey,
  ApiClientAuthProbe,
  ApiClientAuthKeyListEntry,
  ApiClientSecret,
  CreatedApiClientSecret,
} from "@/types/api-clients";
import { SiteHeader } from "@/components/site-header";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { MultiInput } from "@/components/ui/multi-input";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { Switch } from "@/components/ui/switch";
import {
  Sheet,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
} from "@/components/ui/sheet";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

function parseRedirectUris(uris: string[]): string[] {
  return uris.length > 0 ? [...uris, ""] : [""];
}

// Parse existing scopes: separate "atproto" from user-added ones
function parseScopes(scopeStr: string): string[] {
  const parts = scopeStr.split(/\s+/).filter((s) => s && s !== "atproto");
  return parts.length > 0 ? [...parts, ""] : [""];
}

function parseAllowedOrigins(origins: string[] | null): string[] {
  if (!origins || origins.length === 0) return [""];
  return [...origins, ""];
}

/**
 * The values a Create sheet opens with. Given a `source` it describes a
 * duplicate of that client: every field mirrors it except the Client ID URL,
 * which is unique per client and so has to be supplied fresh.
 */
function initialClientForm(
  source: ApiClientSummary | undefined,
  config: {
    default_rate_limit_capacity: number;
    default_rate_limit_refill_rate: number;
  },
) {
  return {
    clientType: (source?.client_type === "public"
      ? "public"
      : "confidential") as "confidential" | "public",
    name: source ? `${source.name} (copy)` : "",
    clientIdUrl: "",
    clientUri: source?.client_uri ?? "",
    redirectUris: parseRedirectUris(source?.redirect_uris ?? []),
    allowedOrigins: parseAllowedOrigins(source?.allowed_origins ?? null),
    scopes: parseScopes(source?.scopes ?? ""),
    rateLimitEnabled: source
      ? source.rate_limit_capacity != null &&
        source.rate_limit_refill_rate != null
      : true,
    rateLimitCapacity: String(
      source?.rate_limit_capacity ?? config.default_rate_limit_capacity,
    ),
    rateLimitRefillRate: String(
      source?.rate_limit_refill_rate ?? config.default_rate_limit_refill_rate,
    ),
    // No default: whoever registers the client says whose app it is.
    ownApp: (source ? !source.require_space_consent : null) as boolean | null,
  };
}

/**
 * Whose app a new client is, chosen explicitly when it is registered: there
 * is no default, because the answer decides whether its users consent before
 * it reaches the spaces HappyView holds for them.
 */
function OwnAppChoice({
  ownApp,
  onChange,
}: {
  ownApp: boolean | null;
  onChange: (ownApp: boolean) => void;
}) {
  return (
    <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
      <legend className="text-sm font-medium px-1">Whose app is this?</legend>
      <RadioGroup
        value={ownApp === null ? "" : ownApp ? "own" : "third-party"}
        onValueChange={(v) => onChange(v === "own")}
        className="flex flex-col gap-3"
      >
        <div className="flex items-start gap-3">
          <RadioGroupItem value="own" id="owner-own" className="mt-0.5" />
          <div className="flex flex-col gap-0.5">
            <Label htmlFor="owner-own" className="cursor-pointer font-medium">
              My own app
            </Label>
            <p className="text-muted-foreground text-xs">
              It reaches the spaces this instance holds for its users without
              their separate consent.
            </p>
          </div>
        </div>
        <div className="flex items-start gap-3">
          <RadioGroupItem
            value="third-party"
            id="owner-third-party"
            className="mt-0.5"
          />
          <div className="flex flex-col gap-0.5">
            <Label
              htmlFor="owner-third-party"
              className="cursor-pointer font-medium"
            >
              Someone else&apos;s app
            </Label>
            <p className="text-muted-foreground text-xs">
              Its users approve access to the spaces this instance holds for
              them, through the{" "}
              <a
                href={docsUrl("/docs/guides/spaces/polyfill-consent")}
                target="_blank"
                rel="noopener noreferrer"
                className="underline"
              >
                polyfill permission set
              </a>
              , when their PDS doesn&apos;t support spaces yet.
            </p>
          </div>
        </div>
      </RadioGroup>
    </fieldset>
  );
}

/**
 * The question asked of every client: whether it is the operator's own app.
 * Someone else's app needs its users' consent before it reaches the spaces
 * HappyView holds for them while their PDS can't grant space access.
 */
function OwnAppField({
  id,
  ownApp,
  onChange,
  warnOnRequire,
}: {
  id: string;
  ownApp: boolean;
  onChange: (ownApp: boolean) => void;
  warnOnRequire?: boolean;
}) {
  return (
    <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
      <legend className="text-sm font-medium px-1">
        Spaces HappyView holds
      </legend>
      <div className="flex items-center gap-3">
        <Switch
          id={id}
          checked={!ownApp}
          onCheckedChange={(require) => onChange(!require)}
        />
        <Label htmlFor={id} className="cursor-pointer">
          Require user consent for HappyView-held spaces
        </Label>
      </div>
      <p className="text-muted-foreground text-xs">
        Leave this off for your own app. Turn it on for someone else&apos;s: its
        users then approve access to the spaces this instance holds for them,
        through the{" "}
        <a
          href={docsUrl("/docs/guides/spaces/polyfill-consent")}
          target="_blank"
          rel="noopener noreferrer"
          className="underline"
        >
          polyfill permission set
        </a>
        , when their PDS doesn&apos;t support spaces yet.
      </p>
      {warnOnRequire && !ownApp && (
        <p className="text-sm text-amber-600 dark:text-amber-400">
          This app&apos;s existing sessions lose access to the spaces HappyView
          holds for their users until those users sign in again with the
          polyfill permission set. The app is told with a{" "}
          <code>SpaceConsentRequired</code> error.
        </p>
      )}
    </fieldset>
  );
}

export default function ApiClientsPage() {
  const { hasPermission } = useCurrentUser();
  const [clients, setClients] = useState<ApiClientSummary[]>([]);

  const load = useCallback(() => {
    getApiClients()
      .then(setClients)
      .catch((e) => toastError("Failed to load API clients", e));
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  return (
    <>
      <SiteHeader title="API Clients" />
      <div className="flex flex-1 flex-col gap-4 p-4 md:p-6">
        <div className="flex items-center justify-between">
          <div>
            <h2 className="text-lg font-semibold">API Clients</h2>
            <p className="text-muted-foreground text-sm">
              Registered applications that authenticate through this AppView.
            </p>
          </div>
          {hasPermission("api-clients:create") && (
            <CreateApiClientDialog onSuccess={load} />
          )}
        </div>

        <div className="overflow-clip rounded-lg border">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Type</TableHead>
                <TableHead>Client Key</TableHead>
                <TableHead>Client ID URL</TableHead>
                <TableHead>Scopes</TableHead>
                <TableHead>Status</TableHead>
                <TableHead>Created</TableHead>
                <TableHead>Parent Client</TableHead>
                <TableHead>Owner</TableHead>
                <TableHead className="w-10 sticky right-0 z-[1] bg-background group-hover/row:bg-muted" />
              </TableRow>
            </TableHeader>
            <TableBody>
              {clients.length === 0 && (
                <TableRow>
                  <TableCell
                    colSpan={10}
                    className="text-muted-foreground text-center"
                  >
                    No API clients yet. Register an application to enable OAuth
                    authentication through this AppView.
                  </TableCell>
                </TableRow>
              )}
              {clients.map((client) => (
                <TableRow
                  key={client.id}
                  className={!client.is_active ? "opacity-50" : undefined}
                >
                  <TableCell className="font-medium">{client.name}</TableCell>
                  <TableCell>
                    <div className="flex flex-wrap gap-1">
                      <Badge variant="outline">
                        {client.client_type === "public"
                          ? "Public"
                          : "Confidential"}
                      </Badge>
                      <Badge
                        variant={
                          client.require_space_consent ? "secondary" : "outline"
                        }
                        title={
                          client.require_space_consent
                            ? "Users consent before it reaches the spaces HappyView holds for them"
                            : "Your own app: reaches the spaces HappyView holds for its users without their separate consent"
                        }
                      >
                        {client.require_space_consent
                          ? "Needs consent"
                          : "Own app"}
                      </Badge>
                    </div>
                  </TableCell>
                  <TableCell className="font-mono text-sm">
                    {client.client_key}
                  </TableCell>
                  <TableCell className="max-w-48 truncate text-sm">
                    {client.client_id_url}
                  </TableCell>
                  <TableCell>
                    <div className="flex min-w-48 max-w-80 flex-wrap gap-1">
                      {client.scopes
                        .split(/\s+/)
                        .filter(Boolean)
                        .map((scope) => (
                          <Badge
                            key={scope}
                            variant="secondary"
                            className="max-w-full"
                            title={scope}
                          >
                            <span className="truncate">{scope}</span>
                          </Badge>
                        ))}
                    </div>
                  </TableCell>
                  <TableCell>
                    <Badge variant={client.is_active ? "default" : "outline"}>
                      {client.is_active ? "Active" : "Inactive"}
                    </Badge>
                  </TableCell>
                  <TableCell>
                    {new Date(client.created_at).toLocaleString()}
                  </TableCell>
                  <TableCell className="text-sm">
                    {client.parent_client_id
                      ? (clients.find((c) => c.id === client.parent_client_id)
                          ?.name ?? client.parent_client_id)
                      : "—"}
                  </TableCell>
                  <TableCell className="text-sm max-w-48 truncate">
                    {client.owner_did ?? "—"}
                  </TableCell>
                  <TableCell className="w-10 sticky right-0 z-[1] bg-background group-hover/row:bg-muted">
                    <div className="flex gap-1">
                      {client.client_type === "confidential" &&
                        hasPermission("api-clients:view") && (
                          <ApiClientSecretsDialog
                            client={client}
                            canEdit={hasPermission("api-clients:edit")}
                          />
                        )}
                      {hasPermission("api-clients:edit") && (
                        <ApiClientAuthDialog client={client} />
                      )}
                      {hasPermission("api-clients:edit") && (
                        <EditApiClientDialog client={client} onSuccess={load} />
                      )}
                      {hasPermission("api-clients:create") && (
                        <CreateApiClientDialog
                          source={client}
                          onSuccess={load}
                        />
                      )}
                      {hasPermission("api-clients:delete") && (
                        <DeleteApiClientDialog
                          client={client}
                          onSuccess={load}
                        />
                      )}
                    </div>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
      </div>
    </>
  );
}

function CreateApiClientDialog({
  onSuccess,
  source,
}: {
  onSuccess: () => void;
  source?: ApiClientSummary;
}) {
  const config = useConfig();
  const initial = initialClientForm(source, config);

  const [clientType, setClientType] = useState(initial.clientType);
  const [name, setName] = useState(initial.name);
  const [clientIdUrl, setClientIdUrl] = useState(initial.clientIdUrl);
  const [clientUri, setClientUri] = useState(initial.clientUri);
  const [redirectUris, setRedirectUris] = useState(initial.redirectUris);
  const [allowedOrigins, setAllowedOrigins] = useState(initial.allowedOrigins);
  const [scopes, setScopes] = useState(initial.scopes);
  const [rateLimitEnabled, setRateLimitEnabled] = useState(
    initial.rateLimitEnabled,
  );
  const [rateLimitCapacity, setRateLimitCapacity] = useState(
    initial.rateLimitCapacity,
  );
  const [rateLimitRefillRate, setRateLimitRefillRate] = useState(
    initial.rateLimitRefillRate,
  );
  const [ownApp, setOwnApp] = useState(initial.ownApp);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [created, setCreated] = useState<CreateApiClientResponse | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  function handleOpenChange(nextOpen: boolean) {
    setOpen(nextOpen);

    const next = initialClientForm(source, config);
    setClientType(next.clientType);
    setName(next.name);
    setClientIdUrl(next.clientIdUrl);
    setClientUri(next.clientUri);
    setRedirectUris(next.redirectUris);
    setAllowedOrigins(next.allowedOrigins);
    setScopes(next.scopes);
    setRateLimitEnabled(next.rateLimitEnabled);
    setRateLimitCapacity(next.rateLimitCapacity);
    setRateLimitRefillRate(next.rateLimitRefillRate);
    setOwnApp(next.ownApp);
    setError(null);

    if (!nextOpen && created) {
      setCreated(null);
      onSuccess();
    }
  }

  async function handleCopy(value: string, field: string) {
    await navigator.clipboard.writeText(value);
    setCopiedField(field);
    setTimeout(() => setCopiedField(null), 2000);
  }

  async function handleCreate() {
    setError(null);
    const allUris = redirectUris.map((u) => u.trim()).filter(Boolean);
    const extraScopes = scopes.map((s) => s.trim()).filter(Boolean);
    const allScopes = ["atproto", ...extraScopes].join(" ");

    if (!name.trim() || !clientIdUrl.trim() || !clientUri.trim()) {
      setError("Name, Client ID URL, and Client URI are required.");
      return;
    }
    if (rateLimitEnabled && (!rateLimitCapacity || !rateLimitRefillRate)) {
      setError("Rate limit capacity and refill rate are required.");
      return;
    }
    if (ownApp === null) {
      setError("Choose whether this is your own app or someone else's.");
      return;
    }
    try {
      const filteredOrigins = allowedOrigins
        .map((o) => o.trim())
        .filter(Boolean);
      const result = await createApiClient({
        name: name.trim(),
        client_id_url: clientIdUrl.trim(),
        client_uri: clientUri.trim(),
        redirect_uris: allUris,
        scopes: allScopes,
        client_type: clientType,
        allowed_origins:
          clientType === "public" && filteredOrigins.length > 0
            ? filteredOrigins
            : undefined,
        rate_limit_capacity: rateLimitEnabled
          ? Number(rateLimitCapacity)
          : null,
        rate_limit_refill_rate: rateLimitEnabled
          ? Number(rateLimitRefillRate)
          : null,
        require_space_consent: !ownApp,
      });
      setCreated(result);
    } catch (e: unknown) {
      toastError("Failed to create API client", e);
    }
  }

  return (
    <Sheet open={open} onOpenChange={handleOpenChange}>
      <SheetTrigger asChild>
        {source ? (
          <Button
            variant="outline"
            size="icon"
            className="size-8"
            title="Duplicate"
          >
            <CopyPlus className="size-4" />
          </Button>
        ) : (
          <Button>Create API Client</Button>
        )}
      </SheetTrigger>
      <SheetContent className="sm:max-w-xl flex flex-col overflow-hidden">
        <SheetHeader>
          <SheetTitle>
            {created
              ? "API Client Created"
              : source
                ? "Duplicate API Client"
                : "Create API Client"}
          </SheetTitle>
          <SheetDescription>
            {created
              ? created.client_type === "public"
                ? "Your public client has been created. Use PKCE for authentication."
                : "Save the credentials below. The secret will not be shown again."
              : source
                ? `Copied from “${source.name}”. Client ID URLs are unique, so enter a new one.`
                : "Register a new application that authenticates through this AppView."}
          </SheetDescription>
        </SheetHeader>

        {created ? (
          <div className="flex flex-col gap-4 flex-1 min-h-0 overflow-y-auto px-4 pb-4">
            <div className="flex flex-col gap-2">
              <Label>Client Key</Label>
              <div className="flex gap-2">
                <Input
                  readOnly
                  value={created.client_key}
                  className="font-mono text-sm"
                />
                <Button
                  variant="outline"
                  size="icon"
                  onClick={() => handleCopy(created.client_key, "key")}
                  title="Copy to clipboard"
                >
                  {copiedField === "key" ? (
                    <Check className="size-4" />
                  ) : (
                    <Copy className="size-4" />
                  )}
                </Button>
              </div>
              <p className="text-muted-foreground text-xs">
                Public identifier. Send as the{" "}
                <code className="bg-muted px-1 rounded">X-Client-Key</code>{" "}
                header or{" "}
                <code className="bg-muted px-1 rounded">client_key</code> query
                parameter.
              </p>
            </div>
            {created.client_secret ? (
              <div className="flex flex-col gap-2">
                <Label>Client Secret</Label>
                <div className="flex gap-2">
                  <Input
                    readOnly
                    value={created.client_secret}
                    className="font-mono text-sm"
                  />
                  <Button
                    variant="outline"
                    size="icon"
                    onClick={() => handleCopy(created.client_secret!, "secret")}
                    title="Copy to clipboard"
                  >
                    {copiedField === "secret" ? (
                      <Check className="size-4" />
                    ) : (
                      <Copy className="size-4" />
                    )}
                  </Button>
                </div>
                <p className="text-muted-foreground text-xs">
                  Keep this secret. Send as the{" "}
                  <code className="bg-muted px-1 rounded">X-Client-Secret</code>{" "}
                  header for server-to-server requests. Browser requests are
                  validated by Origin instead.
                </p>
              </div>
            ) : (
              <div className="flex flex-col gap-2 rounded-lg border p-4 bg-muted/50">
                <p className="text-sm">
                  This is a public client. Authenticate using PKCE instead of a
                  client secret.
                </p>
                <a
                  href={docsUrl(
                    "/docs/reference/authentication#api-clients-confidential-vs-public",
                  )}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1 text-sm text-primary hover:underline"
                >
                  PKCE authentication docs
                  <ExternalLink className="size-3" />
                </a>
              </div>
            )}
          </div>
        ) : (
          <div className="flex flex-col gap-4 flex-1 min-h-0 overflow-y-auto px-4 pb-4">
            {error && <p className="text-destructive text-sm">{error}</p>}
            <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
              <legend className="text-sm font-medium px-1">Client Type</legend>
              <RadioGroup
                value={clientType}
                onValueChange={(v) =>
                  setClientType(v as "confidential" | "public")
                }
                className="flex flex-col gap-3"
              >
                <div className="flex items-start gap-3">
                  <RadioGroupItem
                    value="confidential"
                    id="type-confidential"
                    className="mt-0.5"
                  />
                  <div className="flex flex-col gap-0.5">
                    <Label
                      htmlFor="type-confidential"
                      className="cursor-pointer font-medium"
                    >
                      Confidential
                    </Label>
                    <p className="text-muted-foreground text-xs">
                      Server-side applications that can securely store a client
                      secret.
                    </p>
                  </div>
                </div>
                <div className="flex items-start gap-3">
                  <RadioGroupItem
                    value="public"
                    id="type-public"
                    className="mt-0.5"
                  />
                  <div className="flex flex-col gap-0.5">
                    <Label
                      htmlFor="type-public"
                      className="cursor-pointer font-medium"
                    >
                      Public
                    </Label>
                    <p className="text-muted-foreground text-xs">
                      Browser or native apps that authenticate using PKCE (no
                      secret).
                    </p>
                  </div>
                </div>
              </RadioGroup>
            </fieldset>
            <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
              <legend className="text-sm font-medium px-1">Application</legend>
              <div className="flex flex-col gap-2">
                <Label htmlFor="client-name">Name</Label>
                <Input
                  id="client-name"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="My App"
                />
              </div>
              <div className="flex flex-col gap-2">
                <Label htmlFor="client-id-url">Client ID URL</Label>
                <Input
                  id="client-id-url"
                  value={clientIdUrl}
                  onChange={(e) => setClientIdUrl(e.target.value)}
                  placeholder="https://example.com/oauth-client-metadata.json"
                  className="font-mono text-sm"
                />
                <p className="text-muted-foreground text-xs">
                  The URL where the client metadata JSON is served.
                </p>
              </div>
              <div className="flex flex-col gap-2">
                <Label htmlFor="client-uri">Client URI</Label>
                <Input
                  id="client-uri"
                  value={clientUri}
                  onChange={(e) => setClientUri(e.target.value)}
                  placeholder="https://example.com"
                  className="font-mono text-sm"
                />
              </div>
            </fieldset>
            <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
              <legend className="text-sm font-medium px-1">
                Redirect URIs
              </legend>
              <p className="text-muted-foreground text-xs">
                The AppView callback is always included.
              </p>
              <MultiInput
                id="redirect-uris"
                values={redirectUris}
                onChange={setRedirectUris}
                placeholder="https://example.com/auth/callback"
              />
            </fieldset>
            {clientType === "public" && (
              <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
                <legend className="text-sm font-medium px-1">
                  Allowed Origins
                </legend>
                <p className="text-muted-foreground text-xs">
                  Requests from unlisted origins will be rejected. Leave empty
                  to allow any origin.
                </p>
                <MultiInput
                  id="allowed-origins"
                  values={allowedOrigins}
                  onChange={setAllowedOrigins}
                  placeholder="https://myapp.com"
                />
              </fieldset>
            )}
            <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
              <legend className="text-sm font-medium px-1">Scopes</legend>
              <p className="text-muted-foreground text-xs">
                OAuth scopes this client is allowed to request. The{" "}
                <code className="bg-muted px-1 rounded">atproto</code> scope is
                always required.
              </p>
              <MultiInput
                id="scopes"
                values={scopes}
                onChange={setScopes}
                placeholder="scope.name"
                readonlyValues={["atproto"]}
              />
              {scopes.some((s) => s.trim() === "transition:generic") && (
                <div className="flex items-start gap-3 rounded-lg border border-amber-500/50 bg-amber-500/10 p-3">
                  <AlertTriangle className="size-4 text-amber-500 shrink-0 mt-0.5" />
                  <p className="text-xs text-amber-500">
                    <code>transition:generic</code> grants broad write access to
                    any collection. Prefer specific scopes or{" "}
                    <a
                      href={docsUrl("/docs/guides/api-clients#permission-sets")}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="underline"
                    >
                      permission sets
                    </a>
                    .
                  </p>
                </div>
              )}
            </fieldset>
            <OwnAppChoice ownApp={ownApp} onChange={setOwnApp} />
            <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
              <legend className="text-sm font-medium px-1">
                Rate Limiting
              </legend>
              <div className="flex items-center gap-3">
                <Switch
                  id="rl-enabled"
                  checked={rateLimitEnabled}
                  onCheckedChange={setRateLimitEnabled}
                />
                <Label htmlFor="rl-enabled" className="cursor-pointer">
                  Enabled
                </Label>
              </div>
              <p className="text-muted-foreground text-xs">
                Each client gets a token bucket. Requests consume tokens and the
                bucket refills over time. When the bucket is empty, requests are
                rejected until tokens replenish.
              </p>
              <div className="grid grid-cols-2 gap-4">
                <div className="flex flex-col gap-2">
                  <Label htmlFor="rl-capacity">Bucket Size</Label>
                  <Input
                    id="rl-capacity"
                    type="number"
                    min={1}
                    value={rateLimitCapacity}
                    onChange={(e) => setRateLimitCapacity(e.target.value)}
                    disabled={!rateLimitEnabled}
                  />
                  <p className="text-muted-foreground text-xs">
                    Maximum number of tokens. This is the burst limit.
                  </p>
                </div>
                <div className="flex flex-col gap-2">
                  <Label htmlFor="rl-refill">Refill Rate</Label>
                  <Input
                    id="rl-refill"
                    type="number"
                    min={0.01}
                    step="any"
                    value={rateLimitRefillRate}
                    onChange={(e) => setRateLimitRefillRate(e.target.value)}
                    disabled={!rateLimitEnabled}
                  />
                  <p className="text-muted-foreground text-xs">
                    Tokens added per second.
                  </p>
                </div>
              </div>
            </fieldset>
          </div>
        )}

        <SheetFooter className="border-t flex-row justify-end gap-2">
          <SheetClose asChild>
            <Button variant={created ? "default" : "outline"}>
              {created ? "Done" : "Cancel"}
            </Button>
          </SheetClose>
          {!created && (
            <Button onClick={handleCreate} disabled={!name.trim()}>
              Create
            </Button>
          )}
        </SheetFooter>
      </SheetContent>
    </Sheet>
  );
}

function EditApiClientDialog({
  client,
  onSuccess,
}: {
  client: ApiClientSummary;
  onSuccess: () => void;
}) {
  const config = useConfig();

  const [name, setName] = useState(client.name);
  const [redirectUris, setRedirectUris] = useState<string[]>(
    parseRedirectUris(client.redirect_uris),
  );
  const [allowedOrigins, setAllowedOrigins] = useState<string[]>(
    parseAllowedOrigins(client.allowed_origins),
  );
  const [scopes, setScopes] = useState<string[]>(parseScopes(client.scopes));
  const [isActive, setIsActive] = useState(client.is_active);
  const [ownApp, setOwnApp] = useState(!client.require_space_consent);
  const [rateLimitEnabled, setRateLimitEnabled] = useState(
    client.rate_limit_capacity != null && client.rate_limit_refill_rate != null,
  );
  const [rateLimitCapacity, setRateLimitCapacity] = useState(
    String(client.rate_limit_capacity ?? config.default_rate_limit_capacity),
  );
  const [rateLimitRefillRate, setRateLimitRefillRate] = useState(
    String(
      client.rate_limit_refill_rate ?? config.default_rate_limit_refill_rate,
    ),
  );
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);

  function handleOpenChange(nextOpen: boolean) {
    setOpen(nextOpen);
    if (nextOpen) {
      setName(client.name);
      setRedirectUris(parseRedirectUris(client.redirect_uris));
      setAllowedOrigins(parseAllowedOrigins(client.allowed_origins));
      setScopes(parseScopes(client.scopes));
      setIsActive(client.is_active);
      setOwnApp(!client.require_space_consent);
      setRateLimitEnabled(
        client.rate_limit_capacity != null &&
          client.rate_limit_refill_rate != null,
      );
      setRateLimitCapacity(
        String(
          client.rate_limit_capacity ?? config.default_rate_limit_capacity,
        ),
      );
      setRateLimitRefillRate(
        String(
          client.rate_limit_refill_rate ??
            config.default_rate_limit_refill_rate,
        ),
      );
      setError(null);
    }
  }

  async function handleSave() {
    setError(null);
    if (rateLimitEnabled && (!rateLimitCapacity || !rateLimitRefillRate)) {
      setError("Rate limit capacity and refill rate are required.");
      return;
    }
    setSaving(true);
    try {
      const allUris = redirectUris.map((u) => u.trim()).filter(Boolean);
      const extraScopes = scopes.map((s) => s.trim()).filter(Boolean);
      const allScopes = ["atproto", ...extraScopes].join(" ");

      const filteredOrigins = allowedOrigins
        .map((o) => o.trim())
        .filter(Boolean);
      await updateApiClient(client.id, {
        name: name.trim() || undefined,
        redirect_uris: allUris,
        scopes: allScopes,
        allowed_origins:
          client.client_type === "public"
            ? filteredOrigins.length > 0
              ? filteredOrigins
              : null
            : undefined,
        is_active: isActive,
        require_space_consent: !ownApp,
        rate_limit_capacity: rateLimitEnabled
          ? Number(rateLimitCapacity)
          : null,
        rate_limit_refill_rate: rateLimitEnabled
          ? Number(rateLimitRefillRate)
          : null,
      });
      toast.success("API client updated");
      setOpen(false);
      onSuccess();
    } catch (e: unknown) {
      toastError("Failed to update API client", e);
    } finally {
      setSaving(false);
    }
  }

  return (
    <Sheet open={open} onOpenChange={handleOpenChange}>
      <SheetTrigger asChild>
        <Button variant="outline" size="sm">
          Edit
        </Button>
      </SheetTrigger>
      <SheetContent className="sm:max-w-xl flex flex-col overflow-hidden">
        <SheetHeader>
          <SheetTitle>Edit API Client</SheetTitle>
          <SheetDescription>
            Update settings for &ldquo;{client.name}&rdquo;.
          </SheetDescription>
        </SheetHeader>
        <div className="flex flex-col gap-4 flex-1 min-h-0 overflow-y-auto px-4 pb-4">
          {error && <p className="text-destructive text-sm">{error}</p>}
          <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
            <legend className="text-sm font-medium px-1">Application</legend>
            <div className="flex flex-col gap-2">
              <Label htmlFor="edit-name">Name</Label>
              <Input
                id="edit-name"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
            </div>
            <div className="flex items-center gap-3">
              <Switch
                id="edit-active"
                checked={isActive}
                onCheckedChange={setIsActive}
              />
              <Label htmlFor="edit-active" className="cursor-pointer">
                Active
              </Label>
            </div>
          </fieldset>
          <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
            <legend className="text-sm font-medium px-1">Redirect URIs</legend>
            <p className="text-muted-foreground text-xs">
              The AppView callback is always included.
            </p>
            <MultiInput
              id="edit-redirect-uris"
              values={redirectUris}
              onChange={setRedirectUris}
              placeholder="https://example.com/auth/callback"
            />
          </fieldset>
          {client.client_type === "public" && (
            <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
              <legend className="text-sm font-medium px-1">
                Allowed Origins
              </legend>
              <p className="text-muted-foreground text-xs">
                Requests from unlisted origins will be rejected. Leave empty to
                allow any origin.
              </p>
              <MultiInput
                id="edit-allowed-origins"
                values={allowedOrigins}
                onChange={setAllowedOrigins}
                placeholder="https://myapp.com"
              />
            </fieldset>
          )}
          <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
            <legend className="text-sm font-medium px-1">Scopes</legend>
            <p className="text-muted-foreground text-xs">
              OAuth scopes this client is allowed to request. The{" "}
              <code className="bg-muted px-1 rounded">atproto</code> scope is
              always required.
            </p>
            <MultiInput
              id="edit-scopes"
              values={scopes}
              onChange={setScopes}
              placeholder="scope.name"
              readonlyValues={["atproto"]}
            />
            {scopes.some((s) => s.trim() === "transition:generic") && (
              <div className="flex items-start gap-3 rounded-lg border border-amber-500/50 bg-amber-500/10 p-3">
                <AlertTriangle className="size-4 text-amber-500 shrink-0 mt-0.5" />
                <p className="text-xs text-amber-500">
                  <span className="font-medium">transition:generic</span> grants
                  broad write access to any collection. Prefer specific scopes
                  or{" "}
                  <a
                    href={docsUrl("/docs/guides/api-clients#permission-sets")}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="underline"
                  >
                    permission sets
                  </a>
                  .
                </p>
              </div>
            )}
          </fieldset>
          <OwnAppField
            id="edit-own-app"
            ownApp={ownApp}
            onChange={setOwnApp}
            warnOnRequire={!client.require_space_consent}
          />
          <fieldset className="flex flex-col gap-3 rounded-lg border p-4">
            <legend className="text-sm font-medium px-1">Rate Limiting</legend>
            <div className="flex items-center gap-3">
              <Switch
                id="edit-rl-enabled"
                checked={rateLimitEnabled}
                onCheckedChange={setRateLimitEnabled}
              />
              <Label htmlFor="edit-rl-enabled" className="cursor-pointer">
                Enabled
              </Label>
            </div>
            <p className="text-muted-foreground text-xs">
              Each client gets a token bucket. Requests consume tokens and the
              bucket refills over time. When the bucket is empty, requests are
              rejected until tokens replenish.
            </p>
            <div className="grid grid-cols-2 gap-4">
              <div className="flex flex-col gap-2">
                <Label htmlFor="edit-rl-capacity">Bucket Size</Label>
                <Input
                  id="edit-rl-capacity"
                  type="number"
                  min={1}
                  value={rateLimitCapacity}
                  onChange={(e) => setRateLimitCapacity(e.target.value)}
                  disabled={!rateLimitEnabled}
                />
                <p className="text-muted-foreground text-xs">
                  Maximum number of tokens. This is the burst limit.
                </p>
              </div>
              <div className="flex flex-col gap-2">
                <Label htmlFor="edit-rl-refill">Refill Rate</Label>
                <Input
                  id="edit-rl-refill"
                  type="number"
                  min={0.01}
                  step="any"
                  value={rateLimitRefillRate}
                  onChange={(e) => setRateLimitRefillRate(e.target.value)}
                  disabled={!rateLimitEnabled}
                />
                <p className="text-muted-foreground text-xs">
                  Tokens added per second.
                </p>
              </div>
            </div>
          </fieldset>
        </div>
        <SheetFooter className="border-t flex-row justify-end gap-2">
          <SheetClose asChild>
            <Button variant="outline">Cancel</Button>
          </SheetClose>
          <Button onClick={handleSave} disabled={saving}>
            {saving ? "Saving..." : "Save"}
          </Button>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  );
}

/**
 * "AT Protocol client auth" — lets a client's owner delegate its AT Protocol
 * OAuth signing key to HappyView, so it can authenticate as a confidential
 * client to a user's PDS (long-lived sessions) instead of a public one.
 *
 * There is no client-side flag for "is this client confidential" — that is
 * decided by the authorization server reading the published `client_id_url`
 * document, and this dialog only ever displays what `/auth-key` and
 * `/auth-key/recheck` report about that document. The `reason` string from
 * the probe is rendered verbatim; it is authored copy, not something this
 * component should summarise or reword.
 */
function ApiClientSecretsDialog({
  client,
  canEdit,
}: {
  client: ApiClientSummary;
  canEdit: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [secrets, setSecrets] = useState<ApiClientSecret[]>([]);
  const [loading, setLoading] = useState(false);
  const [label, setLabel] = useState("");
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<CreatedApiClientSecret | null>(null);
  const [copied, setCopied] = useState(false);
  const [revokeTarget, setRevokeTarget] = useState<ApiClientSecret | null>(
    null,
  );
  const [revoking, setRevoking] = useState(false);

  const load = useCallback(() => {
    setLoading(true);
    listApiClientSecrets(client.id)
      .then((res) => setSecrets(res.secrets))
      .catch((e: unknown) => toastError("Failed to load client secrets", e))
      .finally(() => setLoading(false));
  }, [client.id]);

  function handleOpenChange(nextOpen: boolean) {
    setOpen(nextOpen);
    if (nextOpen) {
      setCreated(null);
      setLabel("");
      load();
    }
  }

  async function handleCreate() {
    setCreating(true);
    try {
      const secret = await createApiClientSecret(client.id, label);
      setCreated(secret);
      setLabel("");
      load();
    } catch (e: unknown) {
      toastError("Failed to add secret", e);
    } finally {
      setCreating(false);
    }
  }

  async function handleRevoke() {
    if (!revokeTarget) return;
    setRevoking(true);
    try {
      const result = await revokeApiClientSecret(client.id, revokeTarget.id);
      setRevokeTarget(null);
      toast.success(`Revoked “${revokeTarget.label}”`, {
        description:
          result.active_secrets === 0
            ? `“${client.name}” has no working secret left. Add one before anything needs to authenticate.`
            : `${result.active_secrets} other secret${result.active_secrets === 1 ? "" : "s"} still work${result.active_secrets === 1 ? "s" : ""}.`,
      });
      load();
    } catch (e: unknown) {
      toastError("Failed to revoke secret", e);
    } finally {
      setRevoking(false);
    }
  }

  async function handleCopy(value: string) {
    await navigator.clipboard.writeText(value);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  }

  const activeCount = secrets.filter((s) => !s.revoked_at).length;

  return (
    <>
      <Sheet open={open} onOpenChange={handleOpenChange}>
        <SheetTrigger asChild>
          <Button
            variant="outline"
            size="icon"
            className="size-8"
            title="Client secrets"
            aria-label={`Client secrets for ${client.name}`}
          >
            <LockKeyhole className="size-4" />
          </Button>
        </SheetTrigger>
        <SheetContent className="sm:max-w-xl flex flex-col overflow-hidden">
          <SheetHeader>
            <SheetTitle>Client Secrets</SheetTitle>
            <SheetDescription>
              Every secret here authenticates &ldquo;{client.name}&rdquo; on its
              own. Give each place it runs its own secret. To rotate one, add a
              new secret, move to it, then revoke the old one.
            </SheetDescription>
          </SheetHeader>

          <div className="flex flex-col gap-4 flex-1 min-h-0 overflow-y-auto px-4 pb-4">
            {created && (
              <div className="flex flex-col gap-2 rounded-lg border p-4 bg-muted/50">
                <Label htmlFor="created-secret">
                  New secret &ldquo;{created.label}&rdquo;
                </Label>
                <div className="flex gap-2">
                  <Input
                    id="created-secret"
                    readOnly
                    value={created.client_secret}
                    className="font-mono text-sm"
                  />
                  <Button
                    variant="outline"
                    size="icon"
                    onClick={() => handleCopy(created.client_secret)}
                    title="Copy to clipboard"
                    aria-label="Copy the new secret"
                  >
                    {copied ? (
                      <Check className="size-4" />
                    ) : (
                      <Copy className="size-4" />
                    )}
                  </Button>
                </div>
                <p className="text-muted-foreground text-xs">
                  Copy it now. It isn&apos;t shown again, and HappyView keeps
                  only a hash of it.
                </p>
              </div>
            )}

            {canEdit && (
              <form
                className="flex flex-col gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  if (label.trim()) handleCreate();
                }}
              >
                <Label htmlFor={`secret-label-${client.id}`}>
                  Add a secret
                </Label>
                <div className="flex gap-2">
                  <Input
                    id={`secret-label-${client.id}`}
                    placeholder="Where it's used, like staging"
                    maxLength={100}
                    value={label}
                    onChange={(e) => setLabel(e.target.value)}
                  />
                  <Button type="submit" disabled={creating || !label.trim()}>
                    {creating ? "Adding..." : "Add"}
                  </Button>
                </div>
              </form>
            )}

            {loading && secrets.length === 0 ? (
              <p className="text-muted-foreground text-sm">Loading…</p>
            ) : secrets.length === 0 ? (
              <p className="text-muted-foreground text-sm">
                This client has no secrets.
              </p>
            ) : (
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>Label</TableHead>
                    <TableHead>Created</TableHead>
                    <TableHead>Last used</TableHead>
                    <TableHead>Status</TableHead>
                    {canEdit && <TableHead className="w-10" />}
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {secrets.map((secret) => (
                    <TableRow
                      key={secret.id}
                      className={secret.revoked_at ? "opacity-50" : undefined}
                    >
                      <TableCell className="font-medium">
                        {secret.label}
                      </TableCell>
                      <TableCell className="text-sm">
                        {new Date(secret.created_at).toLocaleDateString()}
                      </TableCell>
                      <TableCell className="text-sm">
                        {secret.last_used_at
                          ? new Date(secret.last_used_at).toLocaleString()
                          : "Never"}
                      </TableCell>
                      <TableCell>
                        {secret.revoked_at ? (
                          <Badge variant="outline">Revoked</Badge>
                        ) : (
                          <Badge>Active</Badge>
                        )}
                      </TableCell>
                      {canEdit && (
                        <TableCell>
                          {!secret.revoked_at && (
                            <Button
                              variant="ghost"
                              size="icon"
                              className="size-8"
                              title="Revoke"
                              aria-label={`Revoke ${secret.label}`}
                              onClick={() => setRevokeTarget(secret)}
                            >
                              <Trash2 className="size-4" />
                            </Button>
                          )}
                        </TableCell>
                      )}
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            )}
          </div>
        </SheetContent>
      </Sheet>

      <AlertDialog
        open={revokeTarget !== null}
        onOpenChange={(next) => {
          if (!next) setRevokeTarget(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              Revoke &ldquo;{revokeTarget?.label}&rdquo;?
            </AlertDialogTitle>
            <AlertDialogDescription>
              Anything still sending this secret is refused from its next
              request.{" "}
              {activeCount <= 1
                ? `It is the only working secret, so “${client.name}” can't authenticate with a secret until you add another.`
                : "The client's other secrets keep working."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={revoking}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={revoking}
              onClick={(e) => {
                e.preventDefault();
                handleRevoke();
              }}
            >
              {revoking ? "Revoking..." : "Revoke"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
}

function ApiClientAuthDialog({ client }: { client: ApiClientSummary }) {
  const [open, setOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [authKey, setAuthKey] = useState<ApiClientAuthKey | null>(null);
  const [generating, setGenerating] = useState(false);
  const [probe, setProbe] = useState<ApiClientAuthProbe | null>(null);
  const [rechecking, setRechecking] = useState(false);
  const [recheckFailed, setRecheckFailed] = useState(false);
  const [copiedField, setCopiedField] = useState<string | null>(null);
  const [rotating, setRotating] = useState(false);
  const [rotateConfirmOpen, setRotateConfirmOpen] = useState(false);

  const [keys, setKeys] = useState<ApiClientAuthKeyListEntry[]>([]);
  const [keysLoading, setKeysLoading] = useState(false);
  const [keysError, setKeysError] = useState<string | null>(null);
  const [revokeTarget, setRevokeTarget] =
    useState<ApiClientAuthKeyListEntry | null>(null);
  const [revoking, setRevoking] = useState(false);

  const [removeAllOpen, setRemoveAllOpen] = useState(false);
  const [removingAll, setRemovingAll] = useState(false);

  const loadKeys = useCallback(() => {
    setKeysLoading(true);
    setKeysError(null);
    listApiClientAuthKeys(client.id)
      .then((res) => {
        setKeys(res.keys);
        setKeysLoading(false);
      })
      .catch((e: unknown) => {
        setKeysError(
          e instanceof ApiError && e.status === 403
            ? "You do not have permission to view this client's signing keys."
            : "Could not load this client's signing keys.",
        );
        setKeysLoading(false);
        toastError("Failed to load client authentication keys", e);
      });
  }, [client.id]);

  const loadAuthKey = useCallback(async () => {
    setLoading(true);
    try {
      const key = await getApiClientAuthKey(client.id);
      setAuthKey(key);
    } catch (e: unknown) {
      // No key provisioned yet is expected, not an error to surface.
      if (!(e instanceof ApiError && e.status === 404)) {
        toastError("Failed to load client authentication key", e);
      }
      setAuthKey(null);
    } finally {
      setLoading(false);
    }
  }, [client.id]);

  const runRecheck = useCallback(async () => {
    setRechecking(true);
    setRecheckFailed(false);
    try {
      const result = await recheckApiClientAuthKey(client.id);
      setProbe(result);
    } catch (e: unknown) {
      // Includes the known "deleted client id returns 500" edge — either
      // way, this must land as a retryable state, not a stuck spinner.
      setRecheckFailed(true);
      toastError("Re-check failed", e);
    } finally {
      setRechecking(false);
    }
  }, [client.id]);

  function handleOpenChange(nextOpen: boolean) {
    setOpen(nextOpen);
    if (nextOpen) {
      setProbe(null);
      setRecheckFailed(false);
      loadAuthKey();
      loadKeys();
    }
  }

  // Once a key exists, run an initial check so the status line reflects the
  // published document on open rather than sitting blank until the operator
  // clicks Re-check themselves. The server-side probe is cached for 60s, so
  // this doesn't hit the developer's site on every open.
  useEffect(() => {
    if (open && authKey && probe === null && !rechecking && !recheckFailed) {
      runRecheck();
    }
  }, [open, authKey, probe, rechecking, recheckFailed, runRecheck]);

  async function handleGenerate() {
    setGenerating(true);
    try {
      const key = await provisionApiClientAuthKey(client.id);
      setAuthKey(key);
      loadKeys();
      toast.success("Authentication key generated");
    } catch (e: unknown) {
      toastError("Failed to generate authentication key", e);
    } finally {
      setGenerating(false);
    }
  }

  async function handleRotate(immediate: boolean) {
    setRotating(true);
    try {
      const result = await rotateApiClientAuthKey(client.id, immediate);
      // A staged key signs nothing yet; the key shown is the one signing.
      if (result.status === "current") {
        setAuthKey((prev) => (prev ? { ...prev, kid: result.kid } : prev));
        setProbe(null);
      }
      setRotateConfirmOpen(false);
      const title =
        result.status === "pending"
          ? `Published a new key (${result.kid.slice(0, 8)}…); it takes over ${result.activates_at ? `at ${new Date(result.activates_at).toLocaleString()}` : "shortly"}`
          : `Rotated to a new key (${result.kid.slice(0, 8)}…)`;
      if (result.orphaned_sessions > 0) {
        toast.success(title, {
          description: `${result.orphaned_sessions} session${result.orphaned_sessions === 1 ? "" : "s"} predate key pinning and cannot be protected by this or any future rotation.`,
        });
      } else {
        toast.success(title);
      }
      loadKeys();
    } catch (e: unknown) {
      toastError("Failed to rotate authentication key", e);
    } finally {
      setRotating(false);
    }
  }

  async function handleRevoke() {
    if (!revokeTarget) return;
    setRevoking(true);
    try {
      const result = await revokeApiClientAuthKey(client.id, revokeTarget.kid);
      setRevokeTarget(null);
      toast.success("Revoked authentication key", {
        description:
          result.sessions_destroyed > 0
            ? `${result.sessions_destroyed} session${result.sessions_destroyed === 1 ? "" : "s"} pinned to this key ${result.sessions_destroyed === 1 ? "was" : "were"} destroyed.`
            : "No sessions were pinned to this key.",
      });
      loadKeys();
    } catch (e: unknown) {
      toastError("Failed to revoke authentication key", e);
    } finally {
      setRevoking(false);
    }
  }

  async function handleRemoveAll() {
    setRemovingAll(true);
    try {
      const result = await revokeAllApiClientAuthKeys(client.id);
      setRemoveAllOpen(false);
      setAuthKey(null);
      setProbe(null);
      toast.success("Removed every authentication key", {
        description:
          (result.sessions_destroyed > 0
            ? `${result.sessions_destroyed} session${result.sessions_destroyed === 1 ? "" : "s"} pinned to these keys ${result.sessions_destroyed === 1 ? "was" : "were"} destroyed. `
            : "No sessions were pinned to these keys. ") +
          `"${client.name}" is no longer a confidential OAuth client. Remove token_endpoint_auth_method, token_endpoint_auth_signing_alg, and jwks_uri from its published document, or it will fail to authenticate.`,
      });
      loadKeys();
    } catch (e: unknown) {
      toastError("Failed to remove authentication keys", e);
    } finally {
      setRemovingAll(false);
    }
  }

  function keyStatusBadge(status: ApiClientAuthKeyListEntry["status"]) {
    switch (status) {
      case "pending":
        return <Badge variant="secondary">Pending</Badge>;
      case "current":
        return <Badge>Current</Badge>;
      case "retiring":
        return <Badge variant="secondary">Retiring</Badge>;
      case "revoked":
        return <Badge variant="outline">Revoked</Badge>;
    }
  }

  // Copies the exact string the endpoint returned — no trimming, no
  // formatting, nothing appended. The probe compares jwks_uri as a literal
  // string, so anything this control adds becomes an unexplained mismatch
  // later.
  async function handleCopy(value: string, field: string) {
    await navigator.clipboard.writeText(value);
    setCopiedField(field);
    setTimeout(() => setCopiedField(null), 2000);
  }

  const snippet = authKey
    ? JSON.stringify(
        {
          token_endpoint_auth_method: "private_key_jwt",
          token_endpoint_auth_signing_alg: "ES256",
          jwks_uri: authKey.jwks_uri,
        },
        null,
        2,
      )
    : "";

  const liveKeys = keys.filter((k) => k.status !== "revoked");
  const liveKeyCount = liveKeys.length;
  const liveSessionCount = liveKeys.reduce(
    (sum, k) => sum + k.session_count,
    0,
  );

  return (
    <>
      <Sheet open={open} onOpenChange={handleOpenChange}>
        <SheetTrigger asChild>
          <Button
            variant="outline"
            size="icon"
            className="size-8"
            title="AT Protocol client auth"
            aria-label={`AT Protocol client auth for ${client.name}`}
          >
            <KeyRound className="size-4" />
          </Button>
        </SheetTrigger>
        <SheetContent className="sm:max-w-xl flex flex-col overflow-hidden">
          <SheetHeader>
            <SheetTitle>AT Protocol Client Auth</SheetTitle>
            <SheetDescription>
              Let HappyView hold &ldquo;{client.name}&rdquo;&apos;s signing key
              so it can authenticate as a confidential OAuth client to
              users&apos; PDSes, instead of a public one.
            </SheetDescription>
          </SheetHeader>

          <div className="flex flex-col gap-4 flex-1 min-h-0 overflow-y-auto px-4 pb-4">
            {loading ? (
              <p className="text-muted-foreground text-sm">Loading…</p>
            ) : !authKey ? (
              <div className="flex flex-col gap-3 rounded-lg border p-4 bg-muted/50">
                <p className="text-sm">
                  No AT Protocol client authentication key has been generated
                  for this client yet.
                </p>
                <Button
                  onClick={handleGenerate}
                  disabled={generating}
                  className="w-fit"
                >
                  {generating ? "Generating..." : "Generate"}
                </Button>
              </div>
            ) : (
              <>
                <div className="flex flex-col gap-2">
                  <div className="flex items-center justify-between">
                    <Label>Key ID</Label>
                    <AlertDialog
                      open={rotateConfirmOpen}
                      onOpenChange={setRotateConfirmOpen}
                    >
                      <AlertDialogTrigger asChild>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          disabled={rotating}
                        >
                          <RefreshCw
                            className={`size-3.5 ${rotating ? "animate-spin" : ""}`}
                          />
                          {rotating ? "Rotating..." : "Rotate"}
                        </Button>
                      </AlertDialogTrigger>
                      <AlertDialogContent>
                        <AlertDialogHeader>
                          <AlertDialogTitle>
                            Generate a new signing key?
                          </AlertDialogTitle>
                          <AlertDialogDescription>
                            This costs nothing: the new key is published now and
                            takes over new logins and refreshes for &ldquo;
                            {client.name}&rdquo; in about 75 minutes, once
                            authorization servers&rsquo; cached copies of its
                            keys include it. The current key keeps signing every
                            session already established with it, and stays
                            published until nothing references it any longer.
                          </AlertDialogDescription>
                          <AlertDialogDescription>
                            If the current key has leaked, switch now instead.
                            Sign-ins through a PDS that cached the old keys can
                            fail for up to an hour.
                          </AlertDialogDescription>
                        </AlertDialogHeader>
                        <AlertDialogFooter>
                          <AlertDialogCancel disabled={rotating}>
                            Cancel
                          </AlertDialogCancel>
                          <Button
                            variant="outline"
                            disabled={rotating}
                            onClick={() => handleRotate(true)}
                          >
                            Switch now
                          </Button>
                          <AlertDialogAction
                            disabled={rotating}
                            onClick={() => handleRotate(false)}
                          >
                            {rotating ? "Rotating..." : "Generate new key"}
                          </AlertDialogAction>
                        </AlertDialogFooter>
                      </AlertDialogContent>
                    </AlertDialog>
                  </div>
                  <Input
                    readOnly
                    value={authKey.kid}
                    className="font-mono text-sm"
                  />
                </div>

                <div className="flex flex-col gap-2">
                  <Label>jwks_uri</Label>
                  <div className="flex gap-2">
                    <Input
                      readOnly
                      value={authKey.jwks_uri}
                      className="font-mono text-sm"
                    />
                    <Button
                      variant="outline"
                      size="icon"
                      onClick={() => handleCopy(authKey.jwks_uri, "jwks_uri")}
                      title="Copy to clipboard"
                    >
                      {copiedField === "jwks_uri" ? (
                        <Check className="size-4" />
                      ) : (
                        <Copy className="size-4" />
                      )}
                    </Button>
                  </div>
                  <p className="text-muted-foreground text-xs">
                    Publish this exact value as{" "}
                    <code className="bg-muted px-1 rounded">jwks_uri</code> in
                    the client metadata document served at this client&apos;s
                    Client ID URL.
                  </p>
                </div>

                <div className="flex flex-col gap-2">
                  <div className="flex items-center justify-between">
                    <Label>Fields to publish</Label>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => handleCopy(snippet, "snippet")}
                    >
                      {copiedField === "snippet" ? (
                        <Check className="size-3.5" />
                      ) : (
                        <Copy className="size-3.5" />
                      )}
                      Copy
                    </Button>
                  </div>
                  <pre className="rounded-lg border bg-muted/50 p-3 text-xs font-mono overflow-x-auto">
                    {snippet}
                  </pre>
                  <p className="text-muted-foreground text-xs break-all">
                    Add these three fields to the document served at{" "}
                    <span className="font-mono">{client.client_id_url}</span>.
                  </p>
                </div>

                <div className="flex flex-col gap-2 rounded-lg border p-4">
                  <div className="flex items-center justify-between">
                    <Label>Status</Label>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      onClick={runRecheck}
                      disabled={rechecking}
                    >
                      <RefreshCw
                        className={`size-3.5 ${rechecking ? "animate-spin" : ""}`}
                      />
                      {rechecking ? "Checking..." : "Re-check"}
                    </Button>
                  </div>
                  {recheckFailed ? (
                    <p className="text-destructive text-sm">
                      Re-check failed — HappyView couldn&apos;t complete the
                      check. Try again.
                    </p>
                  ) : rechecking && !probe ? (
                    <p className="text-muted-foreground text-sm">Checking…</p>
                  ) : probe ? (
                    <div className="flex flex-col gap-1.5">
                      <Badge
                        variant={probe.confidential ? "default" : "outline"}
                        className="w-fit"
                      >
                        {probe.confidential
                          ? "Confidential"
                          : "Not confidential"}
                      </Badge>
                      <p className="text-sm whitespace-pre-wrap break-words">
                        {probe.reason}
                      </p>
                      <p className="text-muted-foreground text-xs">
                        Checked {new Date(probe.checked_at).toLocaleString()}
                      </p>
                    </div>
                  ) : (
                    <p className="text-muted-foreground text-sm">
                      Not checked yet.
                    </p>
                  )}
                </div>

                <div className="flex flex-col gap-2">
                  <Label>Retiring and revoked keys</Label>
                  <p className="text-muted-foreground text-xs">
                    To contain a leaked key: rotate and choose{" "}
                    <em>Switch now</em> (the leaked one becomes retiring, so the
                    client keeps working), then revoke the retiring key below.
                    Revoking is immediate and destroys every session pinned to
                    that key — it is the correct response to a leak, not routine
                    cleanup.
                  </p>

                  {keysLoading && (
                    <p className="text-sm text-muted-foreground">
                      Loading keys...
                    </p>
                  )}

                  {!keysLoading && keysError && (
                    <div className="flex items-center justify-between gap-3">
                      <p className="text-destructive text-sm">{keysError}</p>
                      <Button variant="outline" size="sm" onClick={loadKeys}>
                        Retry
                      </Button>
                    </div>
                  )}

                  {!keysLoading && !keysError && keys.length === 0 && (
                    <p className="text-sm text-muted-foreground">
                      No signing keys yet.
                    </p>
                  )}

                  {!keysLoading &&
                    !keysError &&
                    keys.map((key) => (
                      <div
                        key={key.kid}
                        className="flex flex-col gap-1.5 rounded-lg border p-3 sm:flex-row sm:items-center sm:justify-between"
                      >
                        <div className="flex flex-col gap-1.5">
                          <div className="flex items-center gap-2">
                            {keyStatusBadge(key.status)}
                            <span className="font-mono text-sm">{key.kid}</span>
                          </div>
                          <p className="text-xs text-muted-foreground">
                            Created {new Date(key.created_at).toLocaleString()}{" "}
                            ·{" "}
                            {key.status === "pending" ? (
                              <>
                                Takes over{" "}
                                {key.activates_at
                                  ? `at ${new Date(key.activates_at).toLocaleString()}`
                                  : "shortly"}
                              </>
                            ) : key.status === "revoked" ? (
                              <>
                                {key.session_count} session
                                {key.session_count === 1 ? "" : "s"} destroyed
                                when this key was revoked
                              </>
                            ) : (
                              <>
                                {key.session_count} live session
                                {key.session_count === 1 ? "" : "s"}
                              </>
                            )}
                          </p>
                        </div>

                        {key.status === "retiring" && (
                          <AlertDialog
                            open={revokeTarget?.kid === key.kid}
                            onOpenChange={(o) => !o && setRevokeTarget(null)}
                          >
                            <AlertDialogTrigger asChild>
                              <Button
                                variant="destructive"
                                size="sm"
                                onClick={() => setRevokeTarget(key)}
                                className="w-fit"
                              >
                                <ShieldAlert className="size-4" />
                                Revoke now
                              </Button>
                            </AlertDialogTrigger>
                            <AlertDialogContent>
                              <AlertDialogHeader>
                                <AlertDialogTitle>
                                  Revoke this key immediately?
                                </AlertDialogTitle>
                                <AlertDialogDescription asChild>
                                  <div className="flex flex-col gap-2 text-sm text-muted-foreground">
                                    <p>
                                      This is the response to a leaked or
                                      compromised key, not routine cleanup.
                                      Revoking removes{" "}
                                      <span className="font-mono">
                                        {key.kid}
                                      </span>{" "}
                                      from the published JWKS immediately.
                                    </p>
                                    <p className="font-medium text-foreground">
                                      {key.session_count > 0
                                        ? `${key.session_count} live session${key.session_count === 1 ? "" : "s"} pinned to this key will be destroyed and their users signed out.`
                                        : "No live sessions are pinned to this key, so revoking it is free."}
                                    </p>
                                    <p>This cannot be undone.</p>
                                  </div>
                                </AlertDialogDescription>
                              </AlertDialogHeader>
                              <AlertDialogFooter>
                                <AlertDialogCancel disabled={revoking}>
                                  Cancel
                                </AlertDialogCancel>
                                <AlertDialogAction
                                  variant="destructive"
                                  disabled={revoking}
                                  onClick={handleRevoke}
                                >
                                  {revoking ? "Revoking..." : "Revoke now"}
                                </AlertDialogAction>
                              </AlertDialogFooter>
                            </AlertDialogContent>
                          </AlertDialog>
                        )}
                      </div>
                    ))}
                </div>
              </>
            )}
          </div>

          <SheetFooter className="border-t flex-row items-center justify-between gap-2">
            <div>
              {liveKeyCount > 0 && (
                <Button
                  type="button"
                  variant="destructive"
                  size="sm"
                  disabled={removingAll}
                  onClick={() => setRemoveAllOpen(true)}
                >
                  <ShieldAlert className="size-4" />
                  Remove key
                </Button>
              )}
            </div>
            <SheetClose asChild>
              <Button variant="outline">Close</Button>
            </SheetClose>
          </SheetFooter>
        </SheetContent>
      </Sheet>

      <RemoveKeySheet
        open={removeAllOpen}
        onOpenChange={setRemoveAllOpen}
        client={client}
        liveKeyCount={liveKeyCount}
        liveSessionCount={liveSessionCount}
        removing={removingAll}
        onConfirm={handleRemoveAll}
      />
    </>
  );
}

function RemoveKeySheet({
  open,
  onOpenChange,
  client,
  liveKeyCount,
  liveSessionCount,
  removing,
  onConfirm,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  client: ApiClientSummary;
  liveKeyCount: number;
  liveSessionCount: number;
  removing: boolean;
  onConfirm: () => void;
}) {
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="sm:max-w-lg flex flex-col overflow-hidden">
        <SheetHeader>
          <SheetTitle>Remove every signing key?</SheetTitle>
          <SheetDescription>
            This is the response to a leaked or compromised key, not routine
            cleanup.
          </SheetDescription>
        </SheetHeader>

        <div className="flex flex-col gap-4 flex-1 min-h-0 overflow-y-auto px-4 pb-4 text-sm text-muted-foreground">
          <p>
            This removes{" "}
            {liveKeyCount === 1 ? "the only key" : `all ${liveKeyCount} keys`}{" "}
            held by &ldquo;{client.name}
            &rdquo; — including the <span className="font-mono">
              current
            </span>{" "}
            one — from the published JWKS immediately. &ldquo;{client.name}
            &rdquo; stops being a confidential OAuth client.
          </p>

          <p className="font-medium text-foreground">
            {liveSessionCount > 0
              ? `${liveSessionCount} live session${liveSessionCount === 1 ? "" : "s"} pinned to these keys will be destroyed and their users signed out.`
              : "No live sessions are pinned to these keys, so removing them is free."}
          </p>

          <div className="flex flex-col gap-2 rounded-lg border p-4">
            <p className="font-medium text-foreground">
              This does not gracefully downgrade the app to a public client.
            </p>
            <p>
              As long as the document at{" "}
              <span className="font-mono break-all">
                {client.client_id_url}
              </span>{" "}
              still advertises
            </p>
            <ul className="flex flex-col gap-1 pl-4 list-disc font-mono text-xs">
              <li>token_endpoint_auth_method</li>
              <li>token_endpoint_auth_signing_alg</li>
              <li>jwks_uri</li>
            </ul>
            <p>
              an authorization server will fetch an empty key set and reject the
              client outright, and{" "}
              <span className="font-mono">/oauth/client-assertion</span> will
              start returning 400.
            </p>
            <p className="font-semibold text-foreground">
              The app will be broken, not downgraded, until those three fields
              are removed from that document too.
            </p>
          </div>

          <p>
            This cannot be undone. A new key can be provisioned afterward, but
            it will be a different key, and every session pinned to these ones
            is gone.
          </p>
        </div>

        <SheetFooter className="border-t flex-row justify-end gap-2">
          <SheetClose asChild>
            <Button variant="outline" disabled={removing}>
              Cancel
            </Button>
          </SheetClose>
          <Button variant="destructive" disabled={removing} onClick={onConfirm}>
            <ShieldAlert className="size-4" />
            {removing ? "Removing..." : "Remove key"}
          </Button>
        </SheetFooter>
      </SheetContent>
    </Sheet>
  );
}

function DeleteApiClientDialog({
  client,
  onSuccess,
}: {
  client: ApiClientSummary;
  onSuccess: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [deleting, setDeleting] = useState(false);

  async function handleConfirm() {
    setDeleting(true);
    try {
      await deleteApiClient(client.id);
      toast.success("API client deleted");
      setOpen(false);
      onSuccess();
    } catch (e: unknown) {
      toastError("Failed to delete API client", e);
    } finally {
      setDeleting(false);
    }
  }

  return (
    <AlertDialog open={open} onOpenChange={setOpen}>
      <AlertDialogTrigger asChild>
        <Button
          variant="ghost"
          size="icon"
          className="size-8 text-muted-foreground hover:text-destructive"
          title="Delete"
          aria-label="Delete"
        >
          <Trash2 className="size-4" />
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete API client?</AlertDialogTitle>
          <AlertDialogDescription>
            This will permanently delete &ldquo;{client.name}&rdquo; and revoke
            its OAuth identity. Any applications using this client will lose the
            ability to authenticate.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            disabled={deleting}
            onClick={handleConfirm}
          >
            {deleting ? "Deleting..." : "Delete"}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
