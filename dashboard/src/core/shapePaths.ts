import { corePaths } from "./routes";

/** Sample paths of each of core's page shapes, for the shape tests. */
export const CORE_PATHS: [string, string][] = [
  [corePaths.lexicons(), "/lexicons"],
  [corePaths.newLexicon(), "/lexicons/new"],
  [corePaths.newNetworkLexicon(), "/lexicons/new/network"],
  [corePaths.lexicon("a.b.c"), "/lexicons/_"],
  [corePaths.lexicon("a.b.c", "records"), "/lexicons/_/_"],
  [corePaths.editor("a.b.c"), "/lexicons/_/_"],
  [corePaths.record("a.b.c", "did:plc:x", "3k"), "/lexicons/_/records/_/_"],
  [corePaths.scriptsTab("env"), "/scripts/_"],
  [corePaths.script("record.create:a.b.c"), "/scripts/_"],
  [corePaths.newScript(), "/scripts/new"],
  [corePaths.newScript("record.create:a.b.c"), "/scripts/new/_"],
  [corePaths.editScript("record.create:a.b.c"), "/scripts/_/edit"],
  [corePaths.job("j1"), "/jobs/_"],
  [corePaths.observability("events"), "/observability/_"],
  [corePaths.space("s1", "hosting"), "/spaces/_/_"],
  [corePaths.spaceAccount("did:plc:x"), "/spaces/_/_"],
  [corePaths.serviceIdentity("domains"), "/service-identity/_"],
  [corePaths.general("feature-flags"), "/general/_"],
  [corePaths.pluginCatalogue(), "/plugins/add"],
  [corePaths.pluginInstall("did:plc:x", "p"), "/plugins/add/_/_"],
  [corePaths.pluginInstallUrl("https://x"), "/plugins/url/_"],
  [corePaths.plugin("p1"), "/plugins/_"],
  [corePaths.api("keys"), "/api/_"],
];

/** The file a shape's page is built to. */
export const shell = (shape: string) => `${shape === "/" ? "" : shape}/index.html`;
