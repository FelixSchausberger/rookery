import assert from "node:assert/strict";
import test from "node:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  activeSessionIDs,
  cleanApplyArgs,
  cleanupBlockers,
  composeBrief,
  countOwnedWorkers,
  createArgs,
  defaultWorkersDir,
  ghPrViewArgs,
  mapGhState,
  metadataMatches,
  metadataOwner,
  parseCreate,
  parseGhPrView,
  parseTaskAdd,
  parseWorkspaceList,
  readRookeryMetadata,
  resolveWorkspace,
  seatContextBlock,
  taskAddArgs,
  taskDoneArgs,
  taskFactPrArgs,
  taskFactReportArgs,
  workspaceListArgs,
} from "./lib.ts";
import {
  createToolHandlers,
  type SessionInfo,
  type ToolContext,
} from "./tools.ts";

type FakeInvocation = {
  args: string[];
  cwd: string;
  taskAssign?: string | null;
};

const fakeScript = (prefix: string): string => `#!${process.execPath}
const fs = require("node:fs")
const args = process.argv.slice(2)
const log = process.env["${prefix}_LOG"]
if (log) {
  fs.appendFileSync(
    log,
    JSON.stringify({
      args,
      cwd: process.cwd(),
      taskAssign: process.env.ROOKERY_TASK_ASSIGN || null,
    }) + "\\n",
  )
}
const controlPath = process.env["${prefix}_CONTROL"]
const routes = controlPath ? JSON.parse(fs.readFileSync(controlPath, "utf8")) : []
const route = (Array.isArray(routes) ? routes : [routes]).find((entry) =>
  Array.isArray(entry.match) && entry.match.every((part, index) => args[index] === part),
)
if (!route) {
  process.stderr.write("fake ${prefix.toLowerCase()}: no route for " + JSON.stringify(args) + "\\n")
  process.exit(2)
}
if (route.stdout) process.stdout.write(route.stdout)
if (route.stderr) process.stderr.write(route.stderr)
process.exit(route.exitCode ?? 0)
`;

type Fixture = {
  root: string;
  bin: string;
  canonical: string;
  workersDir: string;
  rookery: string;
  gh: string;
  emptyBin: string;
  options: { rookery: string; workersDir: string; cwd: string };
  setRookery: (routes: unknown) => Promise<void>;
  setGh: (routes: unknown) => Promise<void>;
  rookeryLog: () => Promise<FakeInvocation[]>;
  ghLog: () => Promise<FakeInvocation[]>;
  cleanup: () => Promise<void>;
};

const makeFixture = async (): Promise<Fixture> => {
  const root = await mkdtemp(join(tmpdir(), "rookery-opencode-"));
  const bin = join(root, "bin");
  const emptyBin = join(root, "empty-bin");
  const canonical = join(root, "repo");
  const workersDir = join(root, "workers");
  await mkdir(bin, { recursive: true });
  await mkdir(emptyBin, { recursive: true });
  await mkdir(canonical, { recursive: true });
  const rookery = join(bin, "rookery");
  const gh = join(bin, "gh");
  await writeFile(rookery, fakeScript("FAKE_ROOKERY"));
  await writeFile(gh, fakeScript("FAKE_GH"));
  await chmod(rookery, 0o755);
  await chmod(gh, 0o755);

  const rookeryControl = join(root, "rookery-control.json");
  const rookeryLogPath = join(root, "rookery.log");
  const ghControl = join(root, "gh-control.json");
  const ghLogPath = join(root, "gh.log");
  const previous: Record<string, string | undefined> = {
    PATH: process.env.PATH,
    FAKE_ROOKERY_CONTROL: process.env.FAKE_ROOKERY_CONTROL,
    FAKE_ROOKERY_LOG: process.env.FAKE_ROOKERY_LOG,
    FAKE_GH_CONTROL: process.env.FAKE_GH_CONTROL,
    FAKE_GH_LOG: process.env.FAKE_GH_LOG,
  };
  process.env.PATH = `${bin}:${previous.PATH ?? ""}`;
  process.env.FAKE_ROOKERY_CONTROL = rookeryControl;
  process.env.FAKE_ROOKERY_LOG = rookeryLogPath;
  process.env.FAKE_GH_CONTROL = ghControl;
  process.env.FAKE_GH_LOG = ghLogPath;

  const readLog = async (path: string): Promise<FakeInvocation[]> => {
    try {
      const body = await readFile(path, "utf8");
      return body
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line) as FakeInvocation);
    } catch {
      return [];
    }
  };

  return {
    root,
    bin,
    canonical,
    workersDir,
    rookery,
    gh,
    emptyBin,
    options: { rookery, workersDir, cwd: canonical },
    setRookery: (routes) => writeFile(rookeryControl, JSON.stringify(routes)),
    setGh: (routes) => writeFile(ghControl, JSON.stringify(routes)),
    rookeryLog: () => readLog(rookeryLogPath),
    ghLog: () => readLog(ghLogPath),
    cleanup: async () => {
      for (const [key, value] of Object.entries(previous)) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
      await rm(root, { recursive: true, force: true });
    },
  };
};

type HostOptions = {
  canonical: string;
  sessions?: SessionInfo[];
};

const makeHost = (input: HostOptions) => {
  const calls = {
    created: [] as Array<Record<string, unknown>>,
    prompts: [] as Array<{ sessionID: string; text: string; delivery: string }>,
    list: [] as Array<Record<string, unknown>>,
  };
  const sessions = new Map<string, SessionInfo>();
  sessions.set("ses_orchestrator", {
    id: "ses_orchestrator",
    agent: "orchestrator",
  });
  for (const session of input.sessions ?? []) sessions.set(session.id, session);
  let created = 0;
  const ctx = {
    location: {
      directory: input.canonical,
      project: { canonical: input.canonical },
    },
    session: {
      get: async ({ sessionID }: { sessionID: string }) =>
        sessions.get(sessionID) ?? null,
      list: async (filter: {
        directory?: string;
        parentID?: string | null;
        limit?: number;
        cursor?: string;
      }) => {
        calls.list.push(filter as Record<string, unknown>);
        const data = [...sessions.values()].filter((session) => {
          if (
            filter.directory &&
            session.location?.directory !== filter.directory
          )
            return false;
          if (filter.parentID === null) return !session.parentID;
          if (filter.parentID !== undefined)
            return session.parentID === filter.parentID;
          return true;
        });
        return { data, cursor: {} };
      },
      create: async (request: Record<string, unknown>) => {
        calls.created.push(request);
        created += 1;
        const id = `ses_worker_${created}`;
        const info: SessionInfo = {
          id,
          agent: String(request.agent ?? ""),
          title: String(request.title ?? ""),
          location: request.location as { directory?: string },
          metadata: request.metadata as Record<string, unknown>,
        };
        sessions.set(id, info);
        return info;
      },
      prompt: async (request: {
        sessionID: string;
        text: string;
        delivery: string;
      }) => {
        calls.prompts.push(request);
        return { id: "msg" };
      },
    },
  };
  return { ctx, calls, sessions };
};

const orchestrator: ToolContext = {
  sessionID: "ses_orchestrator",
  agent: "orchestrator",
};

test("pure mapping and argument construction", () => {
  assert.equal(mapGhState("OPEN"), "open");
  assert.equal(mapGhState("MERGED"), "merged");
  assert.equal(mapGhState("CLOSED"), "closed");
  assert.equal(mapGhState("DRAFT"), undefined);
  assert.equal(mapGhState(" MERGED "), "merged");

  assert.deepEqual(parseTaskAdd('{"id":"task-1","parent":null}\n'), {
    id: "task-1",
    parent: null,
  });
  assert.deepEqual(parseTaskAdd('{"id":"task-2","parent":"task-1"}'), {
    id: "task-2",
    parent: "task-1",
  });
  assert.throws(() => parseTaskAdd("not json"));
  assert.throws(() => parseTaskAdd('{"id":"","parent":null}'));
  assert.throws(() => parseTaskAdd('{"id":"task"}'));

  assert.deepEqual(
    parseCreate('{"workspace":"task-1","dir":"/tmp/workspaces/task-1"}'),
    { workspace: "task-1", dir: "/tmp/workspaces/task-1" },
  );
  assert.throws(() =>
    parseCreate('{"workspace":"task-1","dir":"relative/path"}'),
  );
  assert.throws(() => parseCreate('{"workspace":"task-1"}'));

  assert.deepEqual(
    parseGhPrView('{"state":"MERGED","url":"https://example.invalid/pr/1"}'),
    { state: "merged", url: "https://example.invalid/pr/1" },
  );
  assert.throws(() =>
    parseGhPrView('{"state":"DRAFT","url":"https://example.invalid/pr/1"}'),
  );
  assert.throws(() => parseGhPrView('{"state":"MERGED"}'));
  assert.throws(() => parseGhPrView("nope"));

  const url = "https://example.invalid/pr/1";
  assert.deepEqual(ghPrViewArgs(url), [
    "pr",
    "view",
    url,
    "--json",
    "state,url",
  ]);
  assert.deepEqual(taskAddArgs('Fix; $(touch pwned) "quoted"'), [
    "task",
    "add",
    "--json",
    'Fix; $(touch pwned) "quoted"',
  ]);
  assert.deepEqual(createArgs("task-1"), ["create", "task-1", "--json"]);
  assert.deepEqual(taskFactReportArgs("task-1", "/tmp/task-1.md"), [
    "task",
    "fact",
    "task-1",
    "--report",
    "/tmp/task-1.md",
  ]);
  assert.deepEqual(taskFactPrArgs("task-1", url, "merged"), [
    "task",
    "fact",
    "task-1",
    "--pr",
    url,
    "--pr-state",
    "merged",
  ]);
  assert.deepEqual(workspaceListArgs(), ["ls", "--json"]);
  assert.deepEqual(taskDoneArgs("task-1"), ["task", "done", "task-1"]);
  assert.deepEqual(cleanApplyArgs(), ["clean", "--apply"]);

  const block = seatContextBlock({
    task: "task-1",
    workspace: "task-1",
    reportPath: "/tmp/workers/task-1.md",
    ownerSessionID: "ses_orchestrator",
  });
  assert.match(block, /task-1/);
  assert.match(block, /\/tmp\/workers\/task-1\.md/);
  assert.match(block, /ses_orchestrator/);
  const brief = composeBrief("  Do the work.\n", block);
  assert.ok(brief.startsWith("  Do the work.\n\n"));
  assert.ok(brief.includes(block));
  assert.ok(brief.endsWith("\n"));

  const rows = parseWorkspaceList(
    [
      '{"task":"task-1","workspace":"task-1","path":"/tmp/ws/task-1"}',
      "",
      '{"task":null,"workspace":"other","path":"/tmp/ws/other"}',
    ].join("\n"),
  );
  assert.equal(resolveWorkspace(rows, "task-1").workspace, "task-1");
  assert.equal(resolveWorkspace(rows, "other").workspace, "other");
  assert.throws(() => resolveWorkspace(rows, "missing"), /found 0/);
  assert.throws(
    () =>
      resolveWorkspace(
        [
          { task: "dup", workspace: "a", path: "/tmp/a" },
          { task: "dup", workspace: "b", path: "/tmp/b" },
        ],
        "dup",
      ),
    /found 2/,
  );
  assert.deepEqual(
    cleanupBlockers("ok\nrookery clean: keeping 'a' (unpushed)\n"),
    ["rookery clean: keeping 'a' (unpushed)"],
  );

  assert.equal(
    defaultWorkersDir({ HOME: "/home/test", XDG_STATE_HOME: "" }),
    "/home/test/.local/state/opencode/workers",
  );
  assert.equal(
    defaultWorkersDir({ HOME: "/home/test", XDG_STATE_HOME: "/state" }),
    "/state/opencode/workers",
  );
});

test("worker count helpers match active owned workers", () => {
  assert.deepEqual(
    readRookeryMetadata({
      rookery: { owner: "ses_root", task: "t", workspace: "w" },
    }),
    { owner: "ses_root", task: "t", workspace: "w" },
  );
  assert.equal(metadataOwner({ rookery: { owner: "ses_root" } }), "ses_root");
  assert.equal(metadataOwner({ rookery: { owner: "" } }), undefined);
  assert.equal(
    metadataOwner({ rookery: { owner: "x".repeat(257) } }),
    undefined,
  );
  assert.equal(metadataOwner({ workmux: { owner: "ses_old" } }), undefined);
  assert.equal(readRookeryMetadata(undefined), undefined);
  assert.equal(
    metadataMatches({ rookery: { task: "t", workspace: "w" } }, "t", "w"),
    true,
  );
  assert.equal(
    metadataMatches({ rookery: { task: "t", workspace: "other" } }, "t", "w"),
    false,
  );

  assert.deepEqual(
    activeSessionIDs(
      { ses_a: { type: "running" }, ses_b: { type: "running" }, "": {} },
      new Set(["ses_b"]),
    ),
    ["ses_a"],
  );
  assert.deepEqual(activeSessionIDs(["ses_a", "ses_b"]), ["ses_a", "ses_b"]);
  assert.deepEqual(activeSessionIDs(null), []);

  const owners = new Map<string, string | undefined>([
    ["worker_a", "ses_root"],
    ["worker_b", "ses_other"],
    ["worker_c", undefined],
  ]);
  assert.equal(
    countOwnedWorkers(
      new Set(["worker_a", "worker_b", "worker_c"]),
      owners,
      "ses_root",
    ),
    1,
  );
  assert.equal(countOwnedWorkers(new Set(["worker_a"]), owners, undefined), 0);
  assert.equal(
    countOwnedWorkers(new Set(["missing"]), owners, "ses_root"),
    undefined,
  );
});

test("package exposes the TUI part", async () => {
  const manifest = JSON.parse(
    await readFile(new URL("./package.json", import.meta.url), "utf8"),
  ) as { exports?: Record<string, string> };
  assert.equal(manifest.exports?.["./server"], "./index.ts");
  assert.equal(manifest.exports?.["./tui"], "./tui.tsx");
  const tui = await readFile(new URL("./tui.tsx", import.meta.url), "utf8");
  assert.match(tui, /append: "prompt\.footer"/);
  assert.match(tui, /metadataOwner/);
  assert.match(tui, /context\.client\.session\.active/);
});

test("delegate creates a seat, records the report and queues a worker session", async () => {
  const fixture = await makeFixture();
  try {
    const workspaceDir = join(fixture.root, "ws", "delegate-task");
    await fixture.setRookery([
      {
        match: ["task", "add"],
        stdout: '{"id":"delegate-task","parent":null}\n',
      },
      {
        match: ["create", "delegate-task"],
        stdout: `${JSON.stringify({ workspace: "delegate-task", dir: workspaceDir })}\n`,
      },
      {
        match: ["task", "fact"],
        stdout: "rookery: task 'delegate-task' facts updated\n",
      },
    ]);
    const host = makeHost({ canonical: fixture.canonical });
    const handlers = createToolHandlers(host.ctx, fixture.options);
    const title = 'Deploy; $(touch pwned) "quoted" ; rm -rf /tmp/none';
    const result = await handlers.delegate(
      { title, brief: "Do the thing.\n" },
      orchestrator,
    );

    const report = join(fixture.workersDir, "delegate-task.md");
    assert.equal(result.metadata.task, "delegate-task");
    assert.equal(result.metadata.workspace, "delegate-task");
    assert.equal(result.metadata.dir, workspaceDir);
    assert.equal(result.metadata.report, report);
    assert.equal(result.metadata.session, "ses_worker_1");
    assert.equal(result.metadata.owner, "ses_orchestrator");
    assert.ok(existsSync(fixture.workersDir));
    assert.equal(existsSync(join(fixture.canonical, "pwned")), false);

    assert.deepEqual(host.calls.created, [
      {
        location: { directory: workspaceDir },
        agent: "worker",
        title: "delegate-task",
        metadata: {
          rookery: {
            owner: "ses_orchestrator",
            task: "delegate-task",
            workspace: "delegate-task",
          },
        },
      },
    ]);
    assert.equal(host.calls.prompts.length, 1);
    assert.equal(host.calls.prompts[0].sessionID, "ses_worker_1");
    assert.equal(host.calls.prompts[0].delivery, "queue");
    assert.ok(host.calls.prompts[0].text.includes("Do the thing."));
    assert.ok(host.calls.prompts[0].text.includes("delegate-task"));
    assert.ok(host.calls.prompts[0].text.includes(report));
    assert.ok(host.calls.prompts[0].text.includes("ses_orchestrator"));

    const logs = await fixture.rookeryLog();
    assert.deepEqual(logs[0].args, ["task", "add", "--json", title]);
    assert.equal(logs[0].cwd, fixture.canonical);
    assert.deepEqual(logs[1].args, ["create", "delegate-task", "--json"]);
    assert.equal(logs[1].taskAssign, "delegate-task");
    assert.equal(logs[1].cwd, fixture.canonical);
    assert.deepEqual(logs[2].args, [
      "task",
      "fact",
      "delegate-task",
      "--report",
      report,
    ]);
    assert.equal(logs[2].cwd, fixture.canonical);
    for (const log of logs) {
      assert.ok(!log.args.includes("--force"));
      assert.ok(!log.args.includes("rm"));
      assert.ok(!log.args.includes("workmux"));
    }
  } finally {
    await fixture.cleanup();
  }
});

test("delegate returns ids and error on partial failure without deleting anything", async () => {
  const fixture = await makeFixture();
  try {
    const workspaceDir = join(fixture.root, "ws", "partial-task");
    await fixture.setRookery([
      {
        match: ["task", "add"],
        stdout: '{"id":"partial-task","parent":null}\n',
      },
      {
        match: ["create", "partial-task"],
        stdout: `${JSON.stringify({ workspace: "partial-task", dir: workspaceDir })}\n`,
      },
      { match: ["task", "fact"], exitCode: 1, stderr: "fact failed\n" },
    ]);
    const host = makeHost({ canonical: fixture.canonical });
    const handlers = createToolHandlers(host.ctx, fixture.options);
    const result = await handlers.delegate(
      { title: "Partial task", brief: "Do it." },
      orchestrator,
    );
    assert.equal(result.metadata.task, "partial-task");
    assert.equal(result.metadata.workspace, "partial-task");
    assert.equal(result.metadata.dir, workspaceDir);
    assert.match(String(result.metadata.error), /fact failed/);
    assert.equal(result.metadata.session, undefined);
    assert.equal(host.calls.created.length, 0);
    assert.equal(host.calls.prompts.length, 0);
    const logs = await fixture.rookeryLog();
    assert.equal(logs.length, 3);
    for (const log of logs) {
      assert.ok(!log.args.includes("rm"));
      assert.ok(!log.args.includes("done"));
      assert.ok(!log.args.includes("clean"));
    }
  } finally {
    await fixture.cleanup();
  }
});

test("non-orchestrator and child callers are refused before side effects", async () => {
  const fixture = await makeFixture();
  try {
    await fixture.setRookery([
      { match: ["task", "add"], stdout: '{"id":"never","parent":null}\n' },
    ]);
    const host = makeHost({
      canonical: fixture.canonical,
      sessions: [
        { id: "ses_worker", agent: "worker" },
        {
          id: "ses_child",
          agent: "orchestrator",
          parentID: "ses_orchestrator",
        },
      ],
    });
    const handlers = createToolHandlers(host.ctx, fixture.options);
    await assert.rejects(
      () =>
        handlers.delegate(
          { title: "No", brief: "No" },
          { sessionID: "ses_worker", agent: "worker" },
        ),
      /only the orchestrator agent/,
    );
    await assert.rejects(
      () =>
        handlers.delegate(
          { title: "No", brief: "No" },
          { sessionID: "ses_child", agent: "orchestrator" },
        ),
      /only a root orchestrator session/,
    );
    await assert.rejects(
      () =>
        handlers.send(
          { task: "x", message: "y" },
          { sessionID: "ses_child", agent: "orchestrator" },
        ),
      /only a root orchestrator session/,
    );
    await assert.rejects(
      () =>
        handlers.cleanup(
          { task: "x", pr: "https://example.invalid/pr/1" },
          { sessionID: "ses_worker", agent: "worker" },
        ),
      /only the orchestrator agent/,
    );
    await assert.rejects(
      () => handlers.delegate({ title: " ", brief: "brief" }, orchestrator),
      /title is required/,
    );
    await assert.rejects(
      () => handlers.delegate({ title: "task", brief: " " }, orchestrator),
      /brief is required/,
    );
    await assert.rejects(
      () => handlers.send({ task: " ", message: "follow up" }, orchestrator),
      /task is required/,
    );
    await assert.rejects(
      () => handlers.send({ task: "task", message: " " }, orchestrator),
      /message is required/,
    );
    await assert.rejects(
      () =>
        handlers.cleanup(
          { task: " ", pr: "https://example.invalid/pr/1" },
          orchestrator,
        ),
      /task is required/,
    );
    await assert.rejects(
      () => handlers.cleanup({ task: "task", pr: " " }, orchestrator),
      /pr is required/,
    );
    assert.equal((await fixture.rookeryLog()).length, 0);
    assert.equal((await fixture.ghLog()).length, 0);
    assert.equal(host.calls.created.length, 0);
    assert.equal(host.calls.prompts.length, 0);
  } finally {
    await fixture.cleanup();
  }
});

test("send resolves the workspace and queues the single matching root worker", async () => {
  const fixture = await makeFixture();
  try {
    const workspaceDir = join(fixture.root, "ws", "send-task");
    await fixture.setRookery([
      {
        match: ["ls", "--json"],
        stdout: [
          JSON.stringify({
            task: "send-task",
            workspace: "send-task",
            path: workspaceDir,
            state: "unpushed",
          }),
          JSON.stringify({
            task: null,
            workspace: "other",
            path: "/tmp/ws/other",
          }),
          "",
        ].join("\n"),
      },
    ]);
    const worker: SessionInfo = {
      id: "ses_worker_one",
      agent: "worker",
      location: { directory: workspaceDir },
      metadata: {
        rookery: {
          owner: "ses_orchestrator",
          task: "send-task",
          workspace: "send-task",
        },
      },
    };
    const host = makeHost({
      canonical: fixture.canonical,
      sessions: [
        worker,
        {
          id: "ses_child_chat",
          parentID: "ses_worker_one",
          location: { directory: workspaceDir },
          metadata: {
            rookery: {
              owner: "ses_orchestrator",
              task: "send-task",
              workspace: "send-task",
            },
          },
        },
      ],
    });
    const handlers = createToolHandlers(host.ctx, fixture.options);
    const result = await handlers.send(
      { task: "send-task", message: "Address the review comments." },
      orchestrator,
    );
    assert.equal(result.metadata.task, "send-task");
    assert.equal(result.metadata.workspace, "send-task");
    assert.equal(result.metadata.dir, workspaceDir);
    assert.equal(result.metadata.session, "ses_worker_one");
    assert.deepEqual(host.calls.list[0].directory, workspaceDir);
    assert.equal(host.calls.list[0].parentID, null);
    assert.deepEqual(host.calls.prompts, [
      {
        sessionID: "ses_worker_one",
        text: "Address the review comments.",
        delivery: "queue",
      },
    ]);
    const logs = await fixture.rookeryLog();
    assert.deepEqual(logs[0].args, ["ls", "--json"]);
    assert.equal(logs[0].cwd, fixture.canonical);

    // Missing and ambiguous worker sessions refuse without queuing.
    const missingHost = makeHost({ canonical: fixture.canonical });
    const missingHandlers = createToolHandlers(
      missingHost.ctx,
      fixture.options,
    );
    await assert.rejects(
      () =>
        missingHandlers.send(
          { task: "send-task", message: "hi" },
          orchestrator,
        ),
      /found 0/,
    );
    assert.equal(missingHost.calls.prompts.length, 0);

    const ambiguousHost = makeHost({
      canonical: fixture.canonical,
      sessions: [worker, { ...worker, id: "ses_worker_two" }],
    });
    const ambiguousHandlers = createToolHandlers(
      ambiguousHost.ctx,
      fixture.options,
    );
    await assert.rejects(
      () =>
        ambiguousHandlers.send(
          { task: "send-task", message: "hi" },
          orchestrator,
        ),
      /found 2/,
    );
    assert.equal(ambiguousHost.calls.prompts.length, 0);
  } finally {
    await fixture.cleanup();
  }
});

test("cleanup maps gh states, records facts and refuses non-merged states", async () => {
  for (const [ghState, prState] of [
    ["OPEN", "open"],
    ["CLOSED", "closed"],
  ] as const) {
    const fixture = await makeFixture();
    try {
      const url = "https://example.invalid/pr/7";
      await fixture.setGh([
        {
          match: ["pr", "view"],
          stdout: `${JSON.stringify({ state: ghState, url })}\n`,
        },
      ]);
      await fixture.setRookery([
        {
          match: ["task", "fact"],
          stdout: "rookery: task 'cleanup-task' facts updated\n",
        },
        { match: ["task", "done"], stdout: "should not run\n" },
        { match: ["clean", "--apply"], stdout: "should not run\n" },
      ]);
      const host = makeHost({ canonical: fixture.canonical });
      const handlers = createToolHandlers(host.ctx, fixture.options);
      const result = await handlers.cleanup(
        { task: "cleanup-task", pr: url },
        orchestrator,
      );
      assert.equal(result.metadata.state, prState);
      assert.equal(result.metadata.cleaned, false);
      assert.match(result.content, /refused/i);
      assert.match(result.content, new RegExp(prState));

      const ghLogs = await fixture.ghLog();
      assert.deepEqual(ghLogs[0].args, [
        "pr",
        "view",
        url,
        "--json",
        "state,url",
      ]);
      assert.equal(ghLogs[0].cwd, fixture.canonical);
      const logs = await fixture.rookeryLog();
      assert.equal(logs.length, 1);
      assert.deepEqual(logs[0].args, [
        "task",
        "fact",
        "cleanup-task",
        "--pr",
        url,
        "--pr-state",
        prState,
      ]);
      assert.equal(logs[0].cwd, fixture.canonical);
      assert.ok(!logs.some((log) => log.args.includes("done")));
      assert.ok(!logs.some((log) => log.args.includes("clean")));
      assert.ok(!logs.some((log) => log.args.includes("--force")));
    } finally {
      await fixture.cleanup();
    }
  }
});

test("cleanup removes only after MERGED and returns outputs and blockers", async () => {
  const fixture = await makeFixture();
  try {
    const url = "https://example.invalid/pr/8";
    await fixture.setGh([
      {
        match: ["pr", "view"],
        stdout: `${JSON.stringify({ state: "MERGED", url })}\n`,
      },
    ]);
    await fixture.setRookery([
      {
        match: ["task", "fact"],
        stdout: "rookery: task 'merge-task' facts updated\n",
      },
      {
        match: ["task", "done", "merge-task"],
        stdout:
          "rookery: 'merge-task' marked for cleanup\nrookery: task 'merge-task' is done; run 'rookery clean --apply' to reclaim its workspaces\n",
      },
      {
        match: ["clean", "--apply"],
        stdout:
          "rookery clean: keeping 'merge-task' (unpushed)\nrookery clean: 0 removed, 1 kept\n",
      },
    ]);
    const host = makeHost({ canonical: fixture.canonical });
    const handlers = createToolHandlers(host.ctx, fixture.options);
    const result = await handlers.cleanup(
      { task: "merge-task", pr: url },
      orchestrator,
    );
    assert.equal(result.metadata.state, "merged");
    assert.equal(result.metadata.done, true);
    assert.equal(result.metadata.cleaned, false);
    assert.deepEqual(result.metadata.blockers, [
      "rookery clean: keeping 'merge-task' (unpushed)",
    ]);
    assert.match(result.content, /verified merged/);
    assert.match(result.content, /keeping 'merge-task'/);

    const logs = await fixture.rookeryLog();
    assert.deepEqual(
      logs.map((log) => log.args),
      [
        ["task", "fact", "merge-task", "--pr", url, "--pr-state", "merged"],
        ["task", "done", "merge-task"],
        ["clean", "--apply"],
      ],
    );
    for (const log of logs) {
      assert.equal(log.cwd, fixture.canonical);
      assert.ok(!log.args.includes("--force"));
      assert.ok(!log.args.includes("rm"));
      assert.ok(!log.args.includes("workmux"));
    }
  } finally {
    await fixture.cleanup();
  }
});

test("cleanup fails closed when gh or facts fail, and stops when task done refuses", async () => {
  const cases = [
    {
      name: "unknown state",
      gh: { state: "DRAFT" },
      fragment: /unsupported PR state/,
    },
    { name: "malformed output", rawGh: "not-json", fragment: /malformed JSON/ },
    { name: "gh failure", ghExit: 1, fragment: /gh pr view/ },
    {
      name: "missing key",
      gh: { url: "https://example.invalid/pr/9" },
      fragment: /missing state or url/,
    },
  ];
  for (const entry of cases) {
    const fixture = await makeFixture();
    try {
      const url = "https://example.invalid/pr/9";
      if ("ghExit" in entry) {
        await fixture.setGh([
          {
            match: ["pr", "view"],
            exitCode: entry.ghExit,
            stderr: "not found\n",
          },
        ]);
      } else if ("rawGh" in entry) {
        await fixture.setGh([{ match: ["pr", "view"], stdout: entry.rawGh }]);
      } else {
        await fixture.setGh([
          {
            match: ["pr", "view"],
            stdout: `${JSON.stringify({ ...entry.gh, url: entry.gh.url ?? url })}\n`,
          },
        ]);
      }
      await fixture.setRookery([
        { match: ["task", "fact"], stdout: "should not record\n" },
        { match: ["task", "done"], stdout: "should not run\n" },
        { match: ["clean", "--apply"], stdout: "should not run\n" },
      ]);
      const host = makeHost({ canonical: fixture.canonical });
      const handlers = createToolHandlers(host.ctx, fixture.options);
      await assert.rejects(
        () => handlers.cleanup({ task: "cleanup-task", pr: url }, orchestrator),
        entry.fragment,
      );
      assert.equal((await fixture.rookeryLog()).length, 0);
    } finally {
      await fixture.cleanup();
    }
  }

  // Missing gh on PATH fails closed and records nothing.
  {
    const fixture = await makeFixture();
    try {
      await fixture.setRookery([
        { match: ["task", "fact"], stdout: "should not record\n" },
      ]);
      const host = makeHost({ canonical: fixture.canonical });
      const handlers = createToolHandlers(host.ctx, fixture.options);
      const previousPath = process.env.PATH;
      process.env.PATH = fixture.emptyBin;
      try {
        await assert.rejects(
          () =>
            handlers.cleanup(
              { task: "cleanup-task", pr: "https://example.invalid/pr/9" },
              orchestrator,
            ),
          /gh pr view/,
        );
      } finally {
        process.env.PATH = previousPath;
      }
      assert.equal((await fixture.rookeryLog()).length, 0);
    } finally {
      await fixture.cleanup();
    }
  }

  // A merged PR whose fact cannot be recorded stops before task done/clean.
  {
    const fixture = await makeFixture();
    try {
      const url = "https://example.invalid/pr/10";
      await fixture.setGh([
        {
          match: ["pr", "view"],
          stdout: `${JSON.stringify({ state: "MERGED", url })}\n`,
        },
      ]);
      await fixture.setRookery([
        { match: ["task", "fact"], exitCode: 1, stderr: "store unreadable\n" },
        { match: ["task", "done"], stdout: "should not run\n" },
        { match: ["clean", "--apply"], stdout: "should not run\n" },
      ]);
      const host = makeHost({ canonical: fixture.canonical });
      const handlers = createToolHandlers(host.ctx, fixture.options);
      await assert.rejects(
        () => handlers.cleanup({ task: "cleanup-task", pr: url }, orchestrator),
        /store unreadable/,
      );
      const logs = await fixture.rookeryLog();
      assert.equal(logs.length, 1);
      assert.ok(logs[0].args.includes("fact"));
    } finally {
      await fixture.cleanup();
    }
  }

  // A refused task done reports blockers and never calls clean --apply.
  {
    const fixture = await makeFixture();
    try {
      const url = "https://example.invalid/pr/11";
      await fixture.setGh([
        {
          match: ["pr", "view"],
          stdout: `${JSON.stringify({ state: "MERGED", url })}\n`,
        },
      ]);
      await fixture.setRookery([
        {
          match: ["task", "fact"],
          stdout: "rookery: task 'blocked-task' facts updated\n",
        },
        {
          match: ["task", "done"],
          exitCode: 1,
          stderr: "still has open child tasks\n",
        },
        { match: ["clean", "--apply"], stdout: "should not run\n" },
      ]);
      const host = makeHost({ canonical: fixture.canonical });
      const handlers = createToolHandlers(host.ctx, fixture.options);
      const result = await handlers.cleanup(
        { task: "blocked-task", pr: url },
        orchestrator,
      );
      assert.equal(result.metadata.done, false);
      assert.equal(result.metadata.cleaned, false);
      assert.match(
        String((result.metadata.blockers as string[])[0]),
        /open child tasks/,
      );
      const logs = await fixture.rookeryLog();
      assert.equal(logs.length, 2);
      assert.ok(!logs.some((log) => log.args.includes("clean")));
    } finally {
      await fixture.cleanup();
    }
  }
});
