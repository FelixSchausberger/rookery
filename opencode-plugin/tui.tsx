import { Plugin } from "@opencode/plugin/tui";
import { Show, createSignal } from "solid-js";
import { activeSessionIDs, countOwnedWorkers, metadataOwner } from "./lib.ts";

const ROUTE_POLL_MS = 500;
const MAX_SESSION_OWNER_CACHE = 256;

const isMissingSession = (error: unknown, sessionID: string): boolean =>
  typeof error === "object" &&
  error !== null &&
  "_tag" in error &&
  error._tag === "SessionNotFoundError" &&
  "sessionID" in error &&
  error.sessionID === sessionID;

export default Plugin.define({
  id: "fleet.rookery.tui",
  setup(context) {
    const [workingWorkers, setWorkingWorkers] = createSignal(0);
    let closed = false;
    let visibleRoot: string | undefined;
    let activeSync = 0;
    const deleted = new Set<string>();
    const activeSessions = new Set<string>();
    const sessionOwners = new Map<string, string | undefined>();

    const routeRoot = (): string | undefined => {
      const route = context.ui.router.current();
      if (
        route.type !== "session" ||
        !route.sessionID ||
        route.sessionID === "dummy"
      ) {
        return undefined;
      }
      try {
        return context.data.session.root(route.sessionID);
      } catch {
        return route.sessionID;
      }
    };

    const currentRoot = (): string | undefined => {
      const root = routeRoot();
      if (root && !deleted.has(root)) return root;
      return visibleRoot && !deleted.has(visibleRoot) ? visibleRoot : undefined;
    };

    const publishWorkers = () => {
      const next = countOwnedWorkers(
        activeSessions,
        sessionOwners,
        currentRoot(),
      );
      if (next !== undefined) setWorkingWorkers(next);
    };

    const syncRoot = () => {
      const root = routeRoot();
      visibleRoot = root && !deleted.has(root) ? root : undefined;
      publishWorkers();
    };

    const rememberSession = (sessionID: string, info: unknown) => {
      const metadata = (info as { readonly metadata?: unknown } | undefined)
        ?.metadata;
      sessionOwners.delete(sessionID);
      sessionOwners.set(sessionID, metadataOwner(metadata));
      while (sessionOwners.size > MAX_SESSION_OWNER_CACHE) {
        const oldest = sessionOwners.keys().next().value;
        if (oldest === undefined) break;
        sessionOwners.delete(oldest);
      }
    };

    const refreshSessionOwner = async (sessionID: string) => {
      try {
        const info = await context.client.session.get({ sessionID });
        if (closed || !activeSessions.has(sessionID)) return;
        rememberSession(sessionID, info);
      } catch (error) {
        if (closed) return;
        if (isMissingSession(error, sessionID)) {
          activeSessions.delete(sessionID);
          sessionOwners.delete(sessionID);
        }
      }
      if (!closed) publishWorkers();
    };

    const syncActiveSessions = async () => {
      const generation = ++activeSync;
      try {
        const active = await context.client.session.active();
        if (closed || generation !== activeSync) return;
        activeSessions.clear();
        for (const sessionID of activeSessionIDs(active, deleted)) {
          activeSessions.add(sessionID);
        }
        for (const sessionID of [...sessionOwners.keys()]) {
          if (!activeSessions.has(sessionID)) sessionOwners.delete(sessionID);
        }
        const missing = [...activeSessions].filter(
          (sessionID) => !sessionOwners.has(sessionID),
        );
        await Promise.all(
          missing.map(async (sessionID) => {
            try {
              const info = await context.client.session.get({ sessionID });
              if (
                !closed &&
                generation === activeSync &&
                activeSessions.has(sessionID)
              ) {
                rememberSession(sessionID, info);
              }
            } catch (error) {
              if (
                !closed &&
                generation === activeSync &&
                isMissingSession(error, sessionID)
              ) {
                activeSessions.delete(sessionID);
                sessionOwners.delete(sessionID);
              }
            }
          }),
        );
        if (!closed && generation === activeSync) publishWorkers();
      } catch {
        // A disconnected server is resynced on the next server.connected event.
      }
    };

    const stop = context.data.listen(({ details: event }) => {
      if (closed) return;
      if (event.type === "server.connected") void syncActiveSessions();
      syncRoot();
      switch (event.type) {
        case "session.created":
          deleted.delete(event.data.sessionID);
          sessionOwners.delete(event.data.sessionID);
          activeSessions.delete(event.data.sessionID);
          break;
        case "session.execution.started":
          activeSessions.add(event.data.sessionID);
          if (!sessionOwners.has(event.data.sessionID)) {
            void refreshSessionOwner(event.data.sessionID);
          }
          break;
        case "session.execution.succeeded":
        case "session.execution.failed":
        case "session.execution.interrupted":
          activeSessions.delete(event.data.sessionID);
          sessionOwners.delete(event.data.sessionID);
          break;
        case "session.deleted":
          deleted.add(event.data.sessionID);
          activeSessions.delete(event.data.sessionID);
          sessionOwners.delete(event.data.sessionID);
          if (visibleRoot === event.data.sessionID) visibleRoot = undefined;
          break;
        default:
          return;
      }
      publishWorkers();
    });

    const unregister = context.ui.slot({
      append: "prompt.footer",
      render: () => (
        <Show when={workingWorkers() > 0}>
          <text fg={context.theme.text.muted} wrapMode="none" flexShrink={0}>
            {workingWorkers()} working
          </text>
        </Show>
      ),
    });

    void syncActiveSessions();
    syncRoot();
    const timer = setInterval(() => {
      if (!closed) syncRoot();
    }, ROUTE_POLL_MS);
    timer.unref?.();

    return () => {
      closed = true;
      clearInterval(timer);
      stop();
      unregister();
      activeSessions.clear();
      sessionOwners.clear();
    };
  },
});
