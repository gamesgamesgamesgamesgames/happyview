import { Badge } from "@/components/ui/badge";
import { Checkbox } from "@/components/ui/checkbox";
import { changeText } from "@/lib/lexicon-changes";
import type {
  CapabilityEntry,
  CapabilityRisk,
  LexiconHolder,
  LexiconMatch,
  ShippedLexicon,
} from "@/types/plugins";

import {
  acceptance,
  newCapabilities,
  newLexicons,
  visibleCapabilities,
} from "@/lib/plugin-capabilities";

export { acceptance, newCapabilities, newLexicons, visibleCapabilities };

const RISK_LABEL: Record<CapabilityRisk, string> = {
  low: "Low risk",
  medium: "Medium risk",
  high: "High risk",
  critical: "Critical",
};

const RISK_VARIANT: Record<
  CapabilityRisk,
  "secondary" | "outline" | "default" | "destructive"
> = {
  low: "secondary",
  medium: "outline",
  high: "default",
  critical: "destructive",
};

export function PluginCapabilities({
  entries,
  allowedHosts,
}: {
  entries: CapabilityEntry[];
  allowedHosts?: string[];
}) {
  if (entries.length === 0) {
    return (
      <p className="text-sm text-muted-foreground">
        This plugin asks for no permissions beyond logging.
      </p>
    );
  }
  const sorted = [...entries].sort((a, b) => rank(b.risk) - rank(a.risk));
  return (
    <ul className="space-y-2">
      {sorted.map((entry) => (
        <li
          key={entry.name}
          className="flex flex-col gap-1 rounded-md border p-2"
        >
          <div className="flex items-center gap-2">
            <code className="text-xs">{entry.name}</code>
            <Badge variant={RISK_VARIANT[entry.risk]}>
              {RISK_LABEL[entry.risk]}
            </Badge>
          </div>
          <p className="text-sm text-muted-foreground">{entry.description}</p>
          {entry.name === "network:request" && (
            <HostList hosts={entry.hosts ?? allowedHosts} />
          )}
          {entry.collections && entry.collections.length > 0 && (
            <p className="text-xs text-muted-foreground">
              Collections: {entry.collections.join(", ")}
            </p>
          )}
          {entry.name === "network:request:defined" && (
            <p className="text-xs text-muted-foreground">
              {allowedHosts && allowedHosts.length > 0
                ? `Hosts: ${allowedHosts.join(", ")}`
                : "no hosts configured yet"}
            </p>
          )}
        </li>
      ))}
    </ul>
  );
}

function HostList({ hosts }: { hosts?: string[] }) {
  if (!hosts || hosts.length === 0) return null;
  return (
    <p className="text-xs text-muted-foreground">Hosts: {hosts.join(", ")}</p>
  );
}

function sharedBadge(
  holder: LexiconHolder | null | undefined,
  match: LexiconMatch | undefined,
): string {
  const from = (() => {
    switch (holder?.kind) {
      case "plugin":
        return `Shared with ${holder.id}`;
      case "manual":
        return "Shared, added by hand";
      case "network":
        return "Shared, from the network";
      case "project":
        return "Shared, from the project";
      default:
        return "Shared";
    }
  })();
  switch (match) {
    case "extends":
      return `${from}, this instance's copy is older`;
    case "extended_by":
      return `${from}, this instance's copy is newer`;
    case "equivalent":
      return `${from}, worded differently`;
    default:
      return from;
  }
}

function lexiconBadge(lexicon: ShippedLexicon): string | null {
  switch (lexicon.status) {
    case "held_elsewhere":
      return "Already on this instance";
    case "shared":
      return sharedBadge(lexicon.held_by, lexicon.match);
    case "owned":
      return lexicon.indexes ? "Installed and indexed" : "Installed";
    case "adds":
      if (lexicon.backfills) return "Indexed and backfilled";
      return lexicon.indexes ? "Indexed" : null;
  }
}

/** The lexicons a plugin ships, and what installing each does here. With
 * `updates`, the operator can choose to update a copy of their own that the
 * plugin's extends. */
export function PluginLexicons({
  lexicons,
  updates,
}: {
  lexicons: ShippedLexicon[];
  updates?: {
    chosen: ReadonlySet<string>;
    onChange: (id: string, update: boolean) => void;
  };
}) {
  if (lexicons.length === 0) return null;
  return (
    <div className="flex flex-col gap-2">
      <h3 className="text-sm font-medium">Lexicons</h3>
      <ul className="space-y-2">
        {lexicons.map((lexicon) => {
          const badge = lexiconBadge(lexicon);
          return (
            <li
              key={lexicon.id}
              className="flex flex-wrap items-center gap-2 rounded-md border p-2"
            >
              <code className="text-xs">{lexicon.id}</code>
              {lexicon.lexicon_type && (
                <span className="text-xs text-muted-foreground">
                  {lexicon.lexicon_type}
                </span>
              )}
              {badge && (
                <Badge variant={lexicon.backfills ? "default" : "outline"}>
                  {badge}
                </Badge>
              )}
              {lexicon.updatable && updates && (
                <label className="flex w-full items-center gap-2 text-xs">
                  <Checkbox
                    checked={updates.chosen.has(lexicon.id)}
                    onCheckedChange={(checked) =>
                      updates.onChange(lexicon.id, checked === true)
                    }
                  />
                  Update this instance&apos;s copy to the plugin&apos;s version?
                </label>
              )}
              {lexicon.changes && lexicon.changes.length > 0 && (
                <ul className="w-full text-xs text-muted-foreground">
                  {lexicon.changes.map((change) => (
                    <li key={changeText(change)}>{changeText(change)}</li>
                  ))}
                </ul>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/**
 * Asks for consent to what a new version adds. The reload names everything
 * the new version declares and ships, so the server grants no more than was
 * shown here; with nothing new there is nothing to ask.
 */
export function CapabilityConsent({
  id,
  entries,
  lexicons = [],
  allowedHosts,
  accepted,
  onAcceptedChange,
  disabled,
}: {
  id: string;
  entries: CapabilityEntry[];
  lexicons?: ShippedLexicon[];
  allowedHosts?: string[];
  accepted: boolean;
  onAcceptedChange: (accepted: boolean) => void;
  disabled?: boolean;
}) {
  if (entries.length === 0 && lexicons.length === 0) return null;
  return (
    <div className="flex flex-col gap-3 rounded-lg border p-4">
      <p className="text-sm font-medium">
        This version asks for new permissions
      </p>
      {entries.length > 0 && (
        <PluginCapabilities entries={entries} allowedHosts={allowedHosts} />
      )}
      <PluginLexicons lexicons={lexicons} />
      <label htmlFor={id} className="flex items-center gap-2 text-sm">
        <Checkbox
          id={id}
          checked={accepted}
          onCheckedChange={(v) => onAcceptedChange(v === true)}
          disabled={disabled}
        />
        Allow these permissions
      </label>
    </div>
  );
}

function rank(risk: CapabilityRisk): number {
  return { low: 0, medium: 1, high: 2, critical: 3 }[risk];
}
