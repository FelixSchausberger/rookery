import { execFile } from "node:child_process";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import {
  cleanApplyArgs,
  cleanupBlockers,
  composeBrief,
  createArgs,
  ghPrViewArgs,
  metadataMatches,
  parseCreate,
  parseGhPrView,
  parseTaskAdd,
  parseWorkspaceList,
  resolveWorkspace,
  seatContextBlock,
  taskAddArgs,
  taskDoneArgs,
  taskFactPrArgs,
  taskFactReportArgs,
  workspaceListArgs,
} from "./lib.ts";

export type ToolOptions = {
  readonly rookery: string;
  readonly workersDir: string;
  readonly cwd: string;
};

export type ToolContext = {
  readonly sessionID: string;
  readonly agent: string;
};

export type ToolResult = {
  readonly content: string;
  readonly metadata: Record<string, unknown>;
};

export type SessionInfo = {
  readonly id: string;
  readonly parentID?: string | null;
  readonly agent?: string;
  readonly title?: string;
  readonly location?: { readonly directory?: string };
  readonly metadata?: Record<string, unknown>;
};

export type SessionCreateInput = {
  readonly location: { readonly directory: string };
  readonly agent: string;
  readonly title: string;
  readonly metadata: Record<string, unknown>;
};

export type SessionPage = {
  readonly data?: readonly SessionInfo[];
  readonly cursor?: { readonly next?: string };
};

export type HostContext = {
  readonly location: {
    readonly directory: string;
    readonly project: { readonly canonical: string };
  };
  readonly session: {
    get(input: {
      readonly sessionID: string;
    }): Promise<SessionInfo | null | undefined>;
    list(input: {
      readonly directory?: string;
      readonly parentID?: string | null;
      readonly limit?: number;
      readonly cursor?: string;
    }): Promise<SessionPage>;
    create(input: SessionCreateInput): Promise<SessionInfo>;
    prompt(input: {
      readonly sessionID: string;
      readonly text: string;
      readonly delivery: "queue" | "steer";
    }): Promise<unknown>;
  };
};

type RunResult = {
  readonly ok: boolean;
  readonly stdout: string;
  readonly stderr: string;
  readonly exitCode: number | null;
  readonly signal: string | null;
  readonly error?: string;
};

const EXEC_TIMEOUT_MS = 60000;
const GH_TIMEOUT_MS = 20000;
const MAX_BUFFER = 8 * 1024 * 1024;
const MAX_SESSION_PAGES = 100;

const run = (
  command: string,
  args: readonly string[],
  options: {
    readonly cwd: string;
    readonly timeout?: number;
    readonly env?: NodeJS.ProcessEnv;
  },
): Promise<RunResult> =>
  new Promise((resolvePromise) => {
    execFile(
      command,
      [...args],
      {
        cwd: options.cwd,
        env: options.env,
        timeout: options.timeout ?? EXEC_TIMEOUT_MS,
        encoding: "utf8",
        maxBuffer: MAX_BUFFER,
      },
      (error, stdout, stderr) => {
        const out = typeof stdout === "string" ? stdout : "";
        const err = typeof stderr === "string" ? stderr : "";
        if (!error) {
          resolvePromise({
            ok: true,
            stdout: out,
            stderr: err,
            exitCode: 0,
            signal: null,
          });
          return;
        }
        const info = error as NodeJS.ErrnoException & {
          readonly signal?: NodeJS.Signals | null;
        };
        resolvePromise({
          ok: false,
          stdout: out,
          stderr: err,
          exitCode: typeof info.code === "number" ? info.code : null,
          signal: info.signal ?? null,
          error: info.message,
        });
      },
    );
  });

const failure = (label: string, result: RunResult): string => {
  const detail = (result.stderr || "").trim() || (result.error || "").trim();
  const out = (result.stdout || "").trim();
  const parts = [detail, out].filter(Boolean);
  if (parts.length > 0) return `${label}: ${parts.join("\n")}`;
  if (result.signal) return `${label}: killed by ${result.signal}`;
  if (result.exitCode !== null) return `${label}: exited ${result.exitCode}`;
  return `${label}: failed`;
};

const errorMessage = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

const runRookery = (
  options: ToolOptions,
  args: readonly string[],
  extraEnv?: Record<string, string>,
): Promise<RunResult> => {
  const env = extraEnv ? { ...process.env, ...extraEnv } : undefined;
  return run(options.rookery, args, { cwd: options.cwd, env });
};

const checked = async (
  options: ToolOptions,
  args: readonly string[],
  label: string,
  extraEnv?: Record<string, string>,
): Promise<string> => {
  const result = await runRookery(options, args, extraEnv);
  if (!result.ok) throw new Error(failure(label, result));
  return result.stdout;
};

const requireOrchestrator = async (
  ctx: HostContext,
  context: ToolContext,
  tool: string,
): Promise<string> => {
  const caller = context.sessionID;
  if (!caller) throw new Error(`${tool}: refused: missing calling session id`);
  if (context.agent !== "orchestrator") {
    throw new Error(
      `${tool}: refused: only the orchestrator agent may call this tool`,
    );
  }
  const session = await ctx.session.get({ sessionID: caller });
  if (!session) throw new Error(`${tool}: refused: calling session not found`);
  if (session.parentID) {
    throw new Error(
      `${tool}: refused: only a root orchestrator session may call this tool`,
    );
  }
  return caller;
};

const listRootSessions = async (
  ctx: HostContext,
  directory: string,
): Promise<SessionInfo[]> => {
  const sessions: SessionInfo[] = [];
  const seen = new Set<string>();
  let cursor: string | undefined;
  for (let page = 0; page < MAX_SESSION_PAGES; page += 1) {
    const result = await ctx.session.list({
      directory,
      parentID: null,
      limit: 100,
      ...(cursor ? { cursor } : {}),
    });
    for (const session of result.data ?? []) sessions.push(session);
    const next = result.cursor?.next;
    if (!next || next === cursor || seen.has(next)) break;
    seen.add(next);
    cursor = next;
  }
  return sessions;
};

export type ToolHandlers = {
  readonly delegate: (
    input: { readonly title: string; readonly brief: string },
    context: ToolContext,
  ) => Promise<ToolResult>;
  readonly send: (
    input: { readonly task: string; readonly message: string },
    context: ToolContext,
  ) => Promise<ToolResult>;
  readonly cleanup: (
    input: { readonly task: string; readonly pr: string },
    context: ToolContext,
  ) => Promise<ToolResult>;
};

export const createToolHandlers = (
  ctx: HostContext,
  options: ToolOptions,
): ToolHandlers => {
  const delegate: ToolHandlers["delegate"] = async (input, context) => {
    const owner = await requireOrchestrator(ctx, context, "rookery_delegate");
    const title = typeof input.title === "string" ? input.title.trim() : "";
    const brief = typeof input.brief === "string" ? input.brief : "";
    if (!title) throw new Error("rookery_delegate: title is required");
    if (!brief.trim()) throw new Error("rookery_delegate: brief is required");

    const metadata: Record<string, unknown> = { owner };
    try {
      const added = parseTaskAdd(
        await checked(options, taskAddArgs(title), "rookery task add"),
      );
      metadata.task = added.id;
      metadata.workspace = added.id;

      const created = parseCreate(
        await checked(options, createArgs(added.id), "rookery create", {
          ROOKERY_TASK_ASSIGN: added.id,
        }),
      );
      metadata.workspace = created.workspace;
      metadata.dir = created.dir;
      if (created.workspace !== added.id) {
        throw new Error(
          `rookery create returned workspace '${created.workspace}', expected '${added.id}'`,
        );
      }

      await mkdir(options.workersDir, { recursive: true });
      const reportPath = join(options.workersDir, `${added.id}.md`);
      metadata.report = reportPath;
      await checked(
        options,
        taskFactReportArgs(added.id, reportPath),
        "rookery task fact --report",
      );

      const session = await ctx.session.create({
        location: { directory: created.dir },
        agent: "worker",
        title: created.workspace,
        metadata: {
          rookery: { owner, task: added.id, workspace: created.workspace },
        },
      });
      if (
        !session ||
        typeof session.id !== "string" ||
        session.id.length === 0
      ) {
        throw new Error(
          "rookery_delegate: session create returned no session id",
        );
      }
      metadata.session = session.id;

      const text = composeBrief(
        brief,
        seatContextBlock({
          task: added.id,
          workspace: created.workspace,
          reportPath,
          ownerSessionID: owner,
        }),
      );
      await ctx.session.prompt({
        sessionID: session.id,
        text,
        delivery: "queue",
      });

      return {
        content:
          `Delegated task ${added.id}: workspace ${created.workspace} at ${created.dir}; ` +
          `report ${reportPath}; worker session ${session.id}`,
        metadata: { ...metadata, owner },
      };
    } catch (error) {
      const message = errorMessage(error);
      const kept = Object.entries(metadata)
        .map(([key, value]) => `${key}=${String(value)}`)
        .join(", ");
      return {
        content: `rookery_delegate failed: ${message}; kept ${kept}`,
        metadata: { ...metadata, error: message },
      };
    }
  };

  const send: ToolHandlers["send"] = async (input, context) => {
    await requireOrchestrator(ctx, context, "rookery_send");
    const task = typeof input.task === "string" ? input.task.trim() : "";
    const message = typeof input.message === "string" ? input.message : "";
    if (!task) throw new Error("rookery_send: task is required");
    if (!message.trim()) throw new Error("rookery_send: message is required");

    const rows = parseWorkspaceList(
      await checked(options, workspaceListArgs(), "rookery ls --json"),
    );
    const row = resolveWorkspace(rows, task);
    const workspace = String(row.workspace);
    const directory = String(row.path);
    const sessions = await listRootSessions(ctx, directory);
    const matches = sessions.filter(
      (session) =>
        !session.parentID && metadataMatches(session.metadata, task, workspace),
    );
    if (matches.length !== 1) {
      throw new Error(
        `rookery_send: expected exactly one root worker session for task '${task}' in ${directory}, found ${matches.length}`,
      );
    }
    const target = matches[0];
    await ctx.session.prompt({
      sessionID: target.id,
      text: message,
      delivery: "queue",
    });
    return {
      content: `Queued for task ${task} (workspace ${workspace}) in session ${target.id}`,
      metadata: { task, workspace, dir: directory, session: target.id },
    };
  };

  const cleanup: ToolHandlers["cleanup"] = async (input, context) => {
    await requireOrchestrator(ctx, context, "rookery_cleanup");
    const task = typeof input.task === "string" ? input.task.trim() : "";
    const pr = typeof input.pr === "string" ? input.pr.trim() : "";
    if (!task) throw new Error("rookery_cleanup: task is required");
    if (!pr) throw new Error("rookery_cleanup: pr is required");

    const viewed = await run("gh", ghPrViewArgs(pr), {
      cwd: options.cwd,
      timeout: GH_TIMEOUT_MS,
    });
    if (!viewed.ok)
      throw new Error(failure("rookery_cleanup: gh pr view", viewed));
    const view = parseGhPrView(viewed.stdout);

    await checked(
      options,
      taskFactPrArgs(task, view.url, view.state),
      "rookery_cleanup: rookery task fact",
    );

    if (view.state !== "merged") {
      return {
        content: `Cleanup refused for task ${task}: PR ${view.url} is ${view.state}, not merged`,
        metadata: { task, pr: view.url, state: view.state, cleaned: false },
      };
    }

    const done = await runRookery(options, taskDoneArgs(task));
    if (!done.ok) {
      const blocker = failure("rookery task done", done);
      return {
        content: `Cleanup refused for task ${task}: ${blocker}`,
        metadata: {
          task,
          pr: view.url,
          state: view.state,
          cleaned: false,
          done: false,
          blockers: [blocker],
          outputs: {
            taskDone: { stdout: done.stdout, stderr: done.stderr },
            clean: null,
          },
        },
      };
    }

    const clean = await runRookery(options, cleanApplyArgs());
    const blockers = cleanupBlockers(`${clean.stdout}\n${clean.stderr}`);
    if (!clean.ok) blockers.push(failure("rookery clean --apply", clean));
    const outputText = [done.stdout, done.stderr, clean.stdout, clean.stderr]
      .map((text) => text.trim())
      .filter(Boolean)
      .join("\n");
    return {
      content: [
        `Cleanup for task ${task}: PR ${view.url} verified merged.`,
        outputText,
        blockers.length > 0
          ? `Blockers:\n${blockers.join("\n")}`
          : "No cleanup blockers.",
      ]
        .filter(Boolean)
        .join("\n"),
      metadata: {
        task,
        pr: view.url,
        state: view.state,
        done: true,
        cleaned: clean.ok && blockers.length === 0,
        blockers,
        outputs: {
          taskDone: { stdout: done.stdout, stderr: done.stderr },
          clean: { stdout: clean.stdout, stderr: clean.stderr },
        },
      },
    };
  };

  return { delegate, send, cleanup };
};
