/**
 * Plain words for the OAuth scopes a linked-repo invite asks for, as
 * HappyView's /link/start says them (linked-repo-scopes.ts). `quiet` marks
 * what every grant carries, which isn't a permission to weigh.
 */
export type ScopeDescription = { raw: string; heading: string; target: string | null; quiet: boolean };
export type ScopeGroup = { heading: string; targets: string[] };

type Described = Pick<ScopeDescription, "heading" | "target">;

function splitOnce(value: string, separator: string): [string, string | null] {
  const at = value.indexOf(separator);
  return at === -1 ? [value, null] : [value.slice(0, at), value.slice(at + 1)];
}

function joinActions(actions: string[]): string {
  const verbs = actions.map((action, i) => (i === 0 ? action.charAt(0).toUpperCase() + action.slice(1) : action));
  if (verbs.length <= 1) return verbs[0] ? `${verbs[0]} only` : "";
  if (verbs.length === 2) return `${verbs[0]} and ${verbs[1]}`;
  return `${verbs.slice(0, -1).join(", ")}, and ${verbs[verbs.length - 1]}`;
}

function repoScope(rest: string): Described | null {
  const [collection, query] = splitOnce(rest, "?");
  const params = query === null ? null : new URLSearchParams(query);
  const actions = params?.has("action") ? params.getAll("action").filter(Boolean) : ["create", "update", "delete"];
  if (actions.length === 0) return null;
  return { heading: joinActions(actions), target: collection === "*" ? "every collection" : collection };
}

function blobScope(rest: string): Described {
  const [target] = splitOnce(rest, "?");
  const [type, subtype] = target.split("/");
  if (!type || !subtype) return { heading: "Upload files", target: rest };
  if (type === "*" && subtype === "*") return { heading: "Upload files", target: null };
  return { heading: "Upload files of type", target: subtype === "*" ? `${type}/*` : target };
}

function otherScope(prefix: string, rest: string): Described {
  switch (prefix) {
    case "rpc":
      return { heading: "Call API methods", target: rest };
    case "identity":
      return { heading: "Access identity info", target: rest };
    case "account":
      return { heading: "Access account info", target: rest };
    case "space": {
      const [positional, query] = splitOnce(rest, "?");
      const params = new URLSearchParams(query ?? "");
      const spaceType = positional || params.get("spaceType") || params.get("type");
      return { heading: "Use spaces", target: !spaceType || spaceType === "*" ? "every space type" : spaceType };
    }
    default:
      return { heading: prefix, target: rest || null };
  }
}

export function describeScope(scope: string): ScopeDescription {
  const quiet: ScopeDescription = { raw: scope, heading: "Basic account access", target: null, quiet: true };
  if (scope === "atproto") return quiet;
  const [prefix, rest] = splitOnce(scope, ":");
  if (rest === null) return { raw: scope, heading: scope, target: null, quiet: false };
  if ((prefix === "identity" || prefix === "rpc") && rest === "*") return quiet;
  const described = prefix === "repo" ? repoScope(rest) : prefix === "blob" ? blobScope(rest) : otherScope(prefix, rest);
  return { raw: scope, ...(described ?? { heading: scope, target: null }), quiet: false };
}

/** One heading per permission, with everything it applies to, in first-seen order. */
export function groupScopes(descriptions: ScopeDescription[]): ScopeGroup[] {
  const groups = new Map<string, ScopeGroup>();
  for (const { heading, target } of descriptions) {
    const group = groups.get(heading) ?? { heading, targets: [] };
    if (target !== null && !group.targets.includes(target)) group.targets.push(target);
    groups.set(heading, group);
  }
  return [...groups.values()];
}
