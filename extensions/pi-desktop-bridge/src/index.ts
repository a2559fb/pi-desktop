import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { computeAnalytics, type AnalyticsRange } from "./analytics.ts";
import { getAllConfigs, setConfig, setProjectTrust, type ConfigTarget } from "./config.ts";
import { getModelsCatalog, mutateModels } from "./models.ts";
import { parseBridgeArgs, sendError, sendResponse } from "./protocol.ts";
import { deleteSessionFile, listAllSessions, navigateSessionTree } from "./sessions.ts";
import { TelemetryTracker } from "./telemetry.ts";
import { installHarness } from "./harness/index.ts";
import { readHarness } from "./harness/config.ts";
import { createQuotaPoller, type QuotaPoller } from "./harness/quota.ts";

export default function piDesktopBridge(pi: ExtensionAPI): void {
  // Stay completely dormant unless explicitly launched by pi-desktop
  if (process.env.PI_DESKTOP_BRIDGE !== "1") {
    return;
  }

  const telemetry = new TelemetryTracker();
  let delayedModelSyncTimer: ReturnType<typeof setTimeout> | undefined;
  let quotaPoller: QuotaPoller | undefined;
  const ensureQuotaPoller = (): QuotaPoller => {
    if (!quotaPoller) {
      quotaPoller = createQuotaPoller({
        resolveProvider: (ctx) => {
          const routed = telemetry.orchestration?.(ctx)?.model;
          return routed?.split("/")[0];
        },
      });
    }
    return quotaPoller;
  };

  // Pi's native project trust flow honors saved decisions and uses RPC select.
  if (process.env.PI_DESKTOP_CONTROL !== "1") {
    let backgroundPoll = false;
    try {
      backgroundPoll = readHarness().models.mode === "adaptive";
    } catch {
      backgroundPoll = false;
    }
    const run = installHarness(pi, telemetry, { backgroundPoll });
    pi.registerCommand("desktop:workbench", {
      description: "Internal workbench actions",
      handler: async (args, ctx) => {
        if (ctx.mode !== "rpc") return;
        const { reqId, payload } = parseBridgeArgs(args);
        const reply = { hasUI: ctx.hasUI, ui: ctx.ui };
        try {
          const { action, input, chinese } = (payload ?? {}) as Record<string, unknown>;
          if (typeof action !== "string" || typeof input !== "string" || input.length > 20000) throw new Error("Invalid workbench request");
          sendResponse(reply, reqId, await run(ctx, action, input, chinese === true));
        } catch (error) { sendError(reply, reqId, error); }
      },
    });
  }

  pi.on("session_tree", (_, ctx) => {
    telemetry.onSessionStart(ctx, { preserveTps: true });
    telemetry.emit(pi, ctx, true);
  });

  pi.on("session_start", async (_event, ctx) => {
    telemetry.onSessionStart(ctx);
    telemetry.emit(pi, ctx, true);
    if (delayedModelSyncTimer) {
      clearTimeout(delayedModelSyncTimer);
    }
    delayedModelSyncTimer = setTimeout(() => {
      delayedModelSyncTimer = undefined;
      telemetry.emit(pi, ctx, false);
    }, 1500);
    delayedModelSyncTimer.unref?.();
  });

  pi.on("session_shutdown", () => {
    // Fork, clone and reload invalidate the old context, including its getters.
    clearTimeout(delayedModelSyncTimer);
    delayedModelSyncTimer = undefined;
    quotaPoller?.dispose();
    quotaPoller = undefined;
  });

  pi.on("model_select", async (_event, ctx) => {
    telemetry.onModelSelect(ctx);
    telemetry.emit(pi, ctx, true);
  });

  pi.on("thinking_level_select", async (_event, ctx) => {
    telemetry.emit(pi, ctx, true);
  });

  pi.on("turn_start", async (_event, ctx) => {
    telemetry.onTurnStart();
    telemetry.emit(pi, ctx, true);
  });

  pi.on("message_start", async (event, ctx) => {
    const msg = event.message as unknown as Record<string, unknown> | undefined;
    const role = typeof msg?.role === "string" ? msg.role : undefined;
    telemetry.onMessageStart(role, msg);
    if (role === "assistant") {
      telemetry.emit(pi, ctx, false);
    }
  });

  pi.on("message_update", async (event, ctx) => {
    if (event.message.role !== "assistant") return;
    telemetry.onMessageUpdate(
      event.message.usage as unknown as Record<string, unknown> | undefined,
      event.assistantMessageEvent as unknown as Record<string, unknown> | undefined,
      event.message as unknown as Record<string, unknown> | undefined,
    );
    telemetry.emit(pi, ctx, false);
  });

  pi.on("message_end", async (event, ctx) => {
    telemetry.onMessageEnd(event.message as unknown as Record<string, unknown>, ctx);
    telemetry.emit(pi, ctx, true);
  });

  pi.on("turn_end", async (_event, ctx) => {
    telemetry.onTurnEnd();
    telemetry.emit(pi, ctx, true);
  });

  pi.on("agent_settled", async (_event, ctx) => {
    telemetry.emit(pi, ctx, true);
  });

  pi.registerCommand("desktop:quota-refresh", {
    description: "Internal pi-desktop bridge quota refresh",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      const reply = { hasUI: ctx.hasUI, ui: ctx.ui };
      try {
        let cfg;
        try {
          cfg = readHarness();
        } catch {
          quotaPoller?.clear();
          sendResponse(reply, reqId, { quotas: [] });
          return;
        }
        if (!cfg.quota) {
          quotaPoller?.clear();
          sendResponse(reply, reqId, { quotas: [] });
          return;
        }
        const poller = ensureQuotaPoller();
        const force = (payload as { force?: unknown } | undefined)?.force === true;
        await poller.refresh(ctx, { config: cfg, force });
        sendResponse(reply, reqId, { quotas: poller.allSnapshots() });
      } catch (err) {
        sendError(reply, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:ping", {
    description: "Internal pi-desktop bridge health check",
    handler: async (args, ctx) => {
      const { reqId } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      sendResponse(ctx, reqId, {
        pong: true,
        bridgeVersion: "0.2.0",
        cwd: ctx.cwd,
        pid: process.pid,
        telemetry: telemetry.snapshot(pi, ctx),
      });
    },
  });

  pi.registerCommand("desktop:sessions", {
    description: "Internal pi-desktop bridge session listing",
    handler: async (args, ctx) => {
      const { reqId } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const result = await listAllSessions();
        sendResponse(ctx, reqId, result);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:delete-session", {
    description: "Internal pi-desktop bridge session deletion",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as { path?: string; sessionPath?: string };
        const target = p.path ?? p.sessionPath ?? "";
        const res = deleteSessionFile(target, ctx.sessionManager.getSessionDir());
        sendResponse(ctx, reqId, res);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:navigate-tree", {
    description: "Internal pi-desktop bridge tree navigation",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const res = await navigateSessionTree(
          ctx,
          (payload ?? {}) as {
            targetId: string;
            summarize?: boolean;
            customInstructions?: string;
            replaceInstructions?: boolean;
            label?: string;
          },
        );
        sendResponse(ctx, reqId, res);
        telemetry.emit(pi, ctx, true);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:analytics", {
    description: "Internal pi-desktop bridge usage analytics",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as { range?: AnalyticsRange; cwd?: string; force?: boolean; fromMs?: number; toMs?: number };
        const res = await computeAnalytics({
          range: p.range,
          cwd: p.cwd,
          force: p.force,
          fromMs: typeof p.fromMs === "number" ? p.fromMs : undefined,
          toMs: typeof p.toMs === "number" ? p.toMs : undefined,
        });
        sendResponse(ctx, reqId, res);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:config-get", {
    description: "Internal pi-desktop bridge config read",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as { cwd?: string };
        const res = getAllConfigs(p.cwd ?? ctx.cwd);
        sendResponse(ctx, reqId, res);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:config-set", {
    description: "Internal pi-desktop bridge config write",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as {
          target: ConfigTarget;
          patch: Record<string, unknown>;
          replace?: boolean;
          cwd?: string;
        };
        const res = setConfig({
          target: p.target,
          patch: p.patch,
          replace: p.replace,
          cwd: p.cwd ?? ctx.cwd,
        });
        sendResponse(ctx, reqId, res);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:reload", {
    description: "Internal pi-desktop bridge runtime reload",
    handler: async (args, ctx) => {
      const { reqId } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      // Keep only the RPC reply channel. The new session_start emits telemetry.
      const reply = { hasUI: ctx.hasUI, ui: ctx.ui };
      try {
        await ctx.reload();
        sendResponse(reply, reqId, { reloaded: true });
      } catch (err) {
        sendError(reply, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:set-tools", {
    description: "Internal pi-desktop bridge active tools update",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as { tools?: string[] };
        if (!Array.isArray(p.tools)) {
          throw new Error("Expected tools array");
        }
        pi.setActiveTools(p.tools);
        sendResponse(ctx, reqId, {
          activeTools: pi.getActiveTools(),
        });
        telemetry.emit(pi, ctx, true);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:set-trust", {
    description: "Internal pi-desktop bridge project trust update",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as {
          cwd?: string;
          decision?: "trusted" | "untrusted" | "ask" | "always" | "never";
        };
        const decision =
          p.decision === "trusted" ||
          p.decision === "untrusted" ||
          p.decision === "ask" ||
          p.decision === "always" ||
          p.decision === "never"
            ? p.decision
            : "ask";
        const res = setProjectTrust(p.cwd ?? ctx.cwd, decision);
        sendResponse(ctx, reqId, { decision: res });
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:models-catalog", {
    description: "Internal pi-desktop bridge provider & model catalog",
    handler: async (args, ctx) => {
      const { reqId } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        sendResponse(ctx, reqId, getModelsCatalog(ctx));
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });

  pi.registerCommand("desktop:models-mutate", {
    description: "Internal pi-desktop bridge provider & model config mutation",
    handler: async (args, ctx) => {
      const { reqId, payload } = parseBridgeArgs(args);
      if (ctx.mode !== "rpc") return;
      try {
        const p = (payload ?? {}) as Record<string, unknown>;
        const cwd = typeof p.cwd === "string" ? p.cwd : ctx.cwd;
        const res = await mutateModels(ctx, p, cwd);
        sendResponse(ctx, reqId, res);
      } catch (err) {
        sendError(ctx, reqId, err);
      }
    },
  });
}
