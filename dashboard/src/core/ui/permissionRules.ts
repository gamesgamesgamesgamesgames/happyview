import type { Permission } from "../data/types";

/** The namespace of a permission key: `records` in `records:delete`. */
const namespaceOf = (key: string) => key.split(":")[0]!;
const isReadKey = (key: string) => /:(read|view)$/.test(key);

/**
 * A permission turned on or off, with the links HappyView's dashboard keeps:
 * turning on anything in a namespace turns on its read (or view) key;
 * turning that off turns off the whole namespace; deleting a collection
 * needs deleting records.
 */
export function togglePermission(
  current: Set<string>,
  key: string,
  on: boolean,
  catalog: Permission[],
  grantable: (key: string) => boolean = () => true,
): Set<string> {
  const next = new Set(current);
  const ns = namespaceOf(key);
  const read = catalog.find((p) => namespaceOf(p.key) === ns && isReadKey(p.key))?.key;
  // A linked key moves only if the viewer could move it by hand.
  const add = (k: string) => grantable(k) && next.add(k);
  const drop = (k: string) => grantable(k) && next.delete(k);
  if (on) {
    next.add(key);
    if (read && !isReadKey(key)) add(read);
    if (key === "records:delete-collection") add("records:delete");
  } else {
    next.delete(key);
    if (isReadKey(key)) for (const p of catalog) if (namespaceOf(p.key) === ns && p.key !== key) drop(p.key);
    if (key === "records:delete") drop("records:delete-collection");
  }
  return next;
}

/** The permission another needs: its namespace's read (or view) key, or deleting records for deleting a collection. */
export function parentOf(key: string, catalog: Permission[]): string | undefined {
  if (key === "records:delete-collection" && catalog.some((p) => p.key === "records:delete")) return "records:delete";
  if (isReadKey(key)) return undefined;
  const ns = namespaceOf(key);
  return catalog.find((p) => namespaceOf(p.key) === ns && isReadKey(p.key))?.key;
}

export type PermissionNode = { permission: Permission; children: PermissionNode[] };

/** Permissions as a tree, each under the one it needs if that's listed. */
export function permissionTree(list: Permission[], catalog: Permission[]): PermissionNode[] {
  const nodes = new Map(list.map((p) => [p.key, { permission: p, children: [] } as PermissionNode]));
  const roots: PermissionNode[] = [];
  for (const node of nodes.values()) {
    const parent = nodes.get(parentOf(node.permission.key, catalog) ?? "");
    (parent ? parent.children : roots).push(node);
  }
  return roots;
}

export type GroupState = "on" | "off" | "mixed";

/** All on, all off or mixed, counting only what the viewer can change when there's any. */
export function groupState(keys: string[], value: Set<string>, grantable: (key: string) => boolean = () => true): GroupState {
  const changeable = keys.filter(grantable);
  const counted = changeable.length ? changeable : keys;
  const on = counted.filter((k) => value.has(k)).length;
  return on === 0 ? "off" : on === counted.length ? "on" : "mixed";
}

/** Every key the viewer can change turned on or off, links kept. */
export function setAll(
  current: Set<string>,
  keys: string[],
  on: boolean,
  catalog: Permission[],
  grantable: (key: string) => boolean = () => true,
): Set<string> {
  return keys.filter(grantable).reduce((next, key) => togglePermission(next, key, on, catalog, grantable), current);
}

/** Whether a permission matches every word of a search, in its name, description, category or key. */
export function matchesSearch(p: Permission, query: string): boolean {
  const haystack = `${p.name} ${p.description} ${p.category} ${p.key}`.toLowerCase();
  return query
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((term) => haystack.includes(term));
}

/** What changed against what's saved: added and removed keys. */
export function permissionDiff(saved: Iterable<string>, pending: Set<string>): { added: string[]; removed: string[] } {
  const before = new Set(saved);
  return { added: [...pending].filter((k) => !before.has(k)), removed: [...before].filter((k) => !pending.has(k)) };
}
