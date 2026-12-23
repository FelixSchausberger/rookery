import { Plugin } from "@opencode/plugin";
import { Schema } from "effect";
import { isAbsolute, resolve } from "node:path";
import { defaultWorkersDir } from "./lib.ts";
import { createToolHandlers } from "./tools.ts";

type RookeryPluginOptions = {
  readonly rookery?: unknown;
  readonly workersDir?: unknown;
};

export default Plugin.define({
  id: "fleet.rookery",
  async setup(ctx) {
    const options = (ctx.options ?? {}) as RookeryPluginOptions;
    const rookery =
      typeof options.rookery === "string" ? options.rookery.trim() : "";
    if (!rookery) {
      throw new Error(
        "rookery plugin: options.rookery must be the absolute path to the rookery binary",
      );
    }
    if (!isAbsolute(rookery)) {
      throw new Error(
        "rookery plugin: options.rookery must be an absolute path",
      );
    }
    if (
      options.workersDir !== undefined &&
      typeof options.workersDir !== "string"
    ) {
      throw new Error(
        "rookery plugin: options.workersDir must be a string when set",
      );
    }
    const canonical = ctx.location.project.canonical;
    const workersDir =
      typeof options.workersDir === "string" && options.workersDir.length > 0
        ? resolve(canonical, options.workersDir)
        : defaultWorkersDir();

    const handlers = createToolHandlers(ctx, {
      rookery,
      workersDir,
      cwd: canonical,
    });

    await ctx.tool.transform((tools) => {
      tools.add({
        name: "rookery_delegate",
        description:
          "Delegate a task to a new Rookery worker seat: allocate a task id, create its jj workspace, record its report path and queue the brief plus generated seat context to a new worker session. Orchestrator root sessions only.",
        options: { codemode: false },
        input: Schema.Struct({ title: Schema.String, brief: Schema.String }),
        execute: async (input, context) => handlers.delegate(input, context),
      });
      tools.add({
        name: "rookery_send",
        description:
          "Queue a follow-up or approval message to the single root worker session of a Rookery task. Orchestrator root sessions only.",
        options: { codemode: false },
        input: Schema.Struct({ task: Schema.String, message: Schema.String }),
        execute: async (input, context) => handlers.send(input, context),
      });
      tools.add({
        name: "rookery_cleanup",
        description:
          "Verify a task's PR is merged with gh, record the PR fact, then mark the task done and run rookery clean --apply. Refuses removal unless the PR state is merged. Orchestrator root sessions only.",
        options: { codemode: false },
        input: Schema.Struct({ task: Schema.String, pr: Schema.String }),
        execute: async (input, context) => handlers.cleanup(input, context),
      });
    });
  },
});
