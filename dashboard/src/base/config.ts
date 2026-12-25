import { at } from "./root";

/**
 * Where the dashboard finds its HappyView instance. Read at runtime from
 * `/dashboard.json`, which headful HappyView serves and a separate host
 * writes at deploy, so one build runs anywhere. The build's environment fills
 * any gap, which is how local development runs.
 */
export type DashboardConfig = {
  instanceUrl: string;
  clientKey: string;
  /** The https URL of this app's client metadata document. */
  clientId: string;
};

type Fields = { [K in keyof DashboardConfig]?: unknown };

const text = (value: unknown): string | undefined => (typeof value === "string" && value !== "" ? value : undefined);

export function resolveConfig(file: Fields, env: Fields, origin: string): DashboardConfig | string {
  const instanceUrl = text(file.instanceUrl) ?? text(env.instanceUrl) ?? origin;
  const clientKey = text(file.clientKey) ?? text(env.clientKey);
  const clientId = text(file.clientId) ?? text(env.clientId) ?? `${origin}/client-metadata.json`;
  if (!clientKey) return "No API client key is configured. Set clientKey in /dashboard.json.";
  try {
    new URL(instanceUrl);
  } catch {
    return `The instance URL "${instanceUrl}" isn't a URL.`;
  }
  return { instanceUrl, clientKey, clientId };
}

async function readFields(): Promise<{ file: Fields; env: Fields }> {
  let file: Fields = {};
  try {
    const response = await fetch(at("/dashboard.json"), { cache: "no-cache" });
    if (response.ok) file = (await response.json()) as Fields;
  } catch {
    // No file: the build's environment is the configuration.
  }
  const env: Fields = {
    instanceUrl: import.meta.env.VITE_HAPPYVIEW_INSTANCE_URL,
    clientKey: import.meta.env.VITE_HAPPYVIEW_CLIENT_KEY,
    clientId: import.meta.env.VITE_HAPPYVIEW_CLIENT_ID,
  };
  return { file, env };
}

export async function loadConfig(): Promise<DashboardConfig | string> {
  const { file, env } = await readFields();
  return resolveConfig(file, env, window.location.origin);
}

/** The instance alone, for the pages anyone may open, which never sign in. */
export async function loadInstanceUrl(): Promise<string> {
  const { file, env } = await readFields();
  return text(file.instanceUrl) ?? text(env.instanceUrl) ?? window.location.origin;
}
