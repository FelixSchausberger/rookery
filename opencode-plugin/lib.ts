import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";

export type PrState = "open" | "merged" | "closed";

export type TaskAdded = {
  readonly id: string;
  readonly parent: string | null;
};

export type CreatedWorkspace = {
  readonly workspace: string;
  readonly dir: string;
};

export type GhPrView = {
  readonly state: PrState;
  readonly url: string;
};

export type WorkspaceRow = {
  readonly task?: unknown;
  readonly workspace?: unknown;
  readonly path?: unknown;
  readonly [key: string]: unknown;
};

export type SeatContext = {
  readonly task: string;
  readonly workspace: string;
  readonly reportPath: string;
  readonly ownerSessionID: string;
};

export type RookerySessionMetadata = {
  readonly owner?: string;
  readonly task?: string;
  readonly workspace?: string;
};

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const nonemptyString = (value: unknown, max?: number): string | undefined =>
  typeof value === "string" &&
  value.length > 0 &&
  (max === undefined || value.length <= max)
    ? value
    : undefined;

export const readRookeryMetadata = (
  metadata: unknown,
): RookerySessionMetadata | undefined => {
  if (!isRecord(metadata)) return undefined;
  const rookery = metadata.rookery;
  if (!isRecord(rookery)) return undefined;
  const owner = nonemptyString(rookery.owner, 256);
  const task = nonemptyString(rookery.task);
  const workspace = nonemptyString(rookery.workspace);
  if (!owner && !task && !workspace) return undefined;
  return {
    ...(owner ? { owner } : {}),
    ...(task ? { task } : {}),
    ...(workspace ? { workspace } : {}),
  };
};

export const metadataOwner = (metadata: unknown): string | undefined =>
  readRookeryMetadata(metadata)?.owner;

export const metadataMatches = (
  metadata: unknown,
  task: string,
  workspace: string,
): boolean => {
  const meta = readRookeryMetadata(metadata);
  return meta?.task === task && meta?.workspace === workspace;
};

export const activeSessionIDs = (
  active: unknown,
  excluded: ReadonlySet<string> = new Set(),
): string[] => {
  if (!active || typeof active !== "object") return [];
  const ids = Array.isArray(active)
    ? active
    : Object.keys(active as Record<string, unknown>);
  return ids
    .filter(
      (value): value is string => nonemptyString(value, 256) !== undefined,
    )
    .filter((sessionID) => !excluded.has(sessionID));
};

export const countOwnedWorkers = (
  active: ReadonlySet<string>,
  owners: ReadonlyMap<string, string | undefined>,
  root: string | undefined,
): number | undefined => {
  if (!root) return 0;
  let count = 0;
  for (const sessionID of active) {
    if (!owners.has(sessionID)) return undefined;
    if (owners.get(sessionID) === root) count += 1;
  }
  return count;
};

const parseJson = (body: string, label: string): unknown => {
  try {
    return JSON.parse(body);
  } catch {
    throw new Error(`${label}: malformed JSON output`);
  }
};

export const mapGhState = (value: string): PrState | undefined => {
  switch (value.trim()) {
    case "OPEN":
      return "open";
    case "MERGED":
      return "merged";
    case "CLOSED":
      return "closed";
    default:
      return undefined;
  }
};

export const parseTaskAdd = (stdout: string): TaskAdded => {
  const value = parseJson(stdout.trim(), "rookery task add");
  if (!isRecord(value))
    throw new Error("rookery task add: expected a JSON object");
  const { id, parent } = value;
  if (typeof id !== "string" || id.length === 0) {
    throw new Error("rookery task add: missing task id");
  }
  if (parent !== null && (typeof parent !== "string" || parent.length === 0)) {
    throw new Error("rookery task add: missing parent field");
  }
  return { id, parent };
};

export const parseCreate = (stdout: string): CreatedWorkspace => {
  const value = parseJson(stdout.trim(), "rookery create");
  if (!isRecord(value))
    throw new Error("rookery create: expected a JSON object");
  const { workspace, dir } = value;
  if (typeof workspace !== "string" || workspace.length === 0) {
    throw new Error("rookery create: missing workspace name");
  }
  if (typeof dir !== "string" || dir.length === 0 || !isAbsolute(dir)) {
    throw new Error("rookery create: missing absolute workspace directory");
  }
  return { workspace, dir };
};

export const parseGhPrView = (stdout: string): GhPrView => {
  const value = parseJson(stdout.trim(), "gh pr view");
  if (!isRecord(value)) throw new Error("gh pr view: expected a JSON object");
  const { state, url } = value;
  if (
    typeof state !== "string" ||
    typeof url !== "string" ||
    url.length === 0
  ) {
    throw new Error("gh pr view: missing state or url");
  }
  const mapped = mapGhState(state);
  if (!mapped) throw new Error(`gh pr view: unsupported PR state '${state}'`);
  return { state: mapped, url };
};

export const parseWorkspaceList = (stdout: string): WorkspaceRow[] => {
  const rows: WorkspaceRow[] = [];
  for (const line of stdout.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const value = parseJson(trimmed, "rookery ls");
    if (!isRecord(value))
      throw new Error("rookery ls: expected a JSON object per line");
    if (typeof value.workspace !== "string" || typeof value.path !== "string") {
      throw new Error("rookery ls: missing workspace or path");
    }
    rows.push(value);
  }
  return rows;
};

export const resolveWorkspace = (
  rows: readonly WorkspaceRow[],
  task: string,
): WorkspaceRow => {
  const byTask = rows.filter((row) => row.task === task);
  const candidates =
    byTask.length > 0 ? byTask : rows.filter((row) => row.workspace === task);
  if (candidates.length !== 1) {
    throw new Error(
      `rookery_send: expected exactly one workspace for task '${task}', found ${candidates.length}`,
    );
  }
  const row = candidates[0];
  if (
    typeof row.path !== "string" ||
    !isAbsolute(row.path) ||
    typeof row.workspace !== "string"
  ) {
    throw new Error(
      `rookery_send: workspace for task '${task}' has no absolute path`,
    );
  }
  return row;
};

export const ghPrViewArgs = (pr: string): string[] => [
  "pr",
  "view",
  pr,
  "--json",
  "state,url",
];

export const taskAddArgs = (title: string): string[] => [
  "task",
  "add",
  "--json",
  title,
];

export const createArgs = (workspace: string): string[] => [
  "create",
  workspace,
  "--json",
];

export const taskFactReportArgs = (
  task: string,
  reportPath: string,
): string[] => ["task", "fact", task, "--report", reportPath];

export const taskFactPrArgs = (
  task: string,
  url: string,
  state: PrState,
): string[] => ["task", "fact", task, "--pr", url, "--pr-state", state];

export const workspaceListArgs = (): string[] => ["ls", "--json"];

export const taskDoneArgs = (task: string): string[] => ["task", "done", task];

export const cleanApplyArgs = (): string[] => ["clean", "--apply"];

export const cleanupBlockers = (output: string): string[] =>
  output
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.startsWith("rookery clean: keeping "));

export const seatContextBlock = (input: SeatContext): string =>
  [
    "Rookery seat context (generated; include in your report):",
    `- task: ${input.task}`,
    `- workspace: ${input.workspace}`,
    `- report: ${input.reportPath}`,
    `- owner session: ${input.ownerSessionID}`,
  ].join("\n");

export const composeBrief = (brief: string, block: string): string =>
  `${brief.replace(/\s+$/, "")}\n\n${block}\n`;

export const defaultWorkersDir = (
  env: NodeJS.ProcessEnv = process.env,
): string => {
  const home = env.HOME && env.HOME.length > 0 ? env.HOME : homedir();
  const stateHome =
    env.XDG_STATE_HOME && env.XDG_STATE_HOME.length > 0
      ? env.XDG_STATE_HOME
      : join(home, ".local", "state");
  return join(stateHome, "opencode", "workers");
};
