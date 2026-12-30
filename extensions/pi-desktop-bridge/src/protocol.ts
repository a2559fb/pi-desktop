import type { ExtensionContext } from "@earendil-works/pi-coding-agent";

export const BRIDGE_RESP_KEY = "__pi_desktop__.resp";
export const BRIDGE_TELEMETRY_KEY = "__pi_desktop__.telemetry";
export const BRIDGE_EVENT_KEY = "__pi_desktop__.event";

export interface ParsedBridgeArgs {
  reqId: string;
  payload?: unknown;
}

export function parseBridgeArgs(raw: string): ParsedBridgeArgs {
  const trimmed = (raw ?? "").trim();
  if (!trimmed) {
    return { reqId: "unknown" };
  }
  const spaceIdx = trimmed.indexOf(" ");
  if (spaceIdx === -1) {
    return { reqId: trimmed };
  }
  const reqId = trimmed.slice(0, spaceIdx).trim();
  const rest = trimmed.slice(spaceIdx + 1).trim();
  if (!rest) {
    return { reqId };
  }
  try {
    return { reqId, payload: JSON.parse(rest) };
  } catch {
    return { reqId, payload: rest };
  }
}

export function sendResponse(
  ctx: Pick<ExtensionContext, "hasUI" | "ui">,
  reqId: string,
  data: unknown,
): void {
  if (!ctx.hasUI) return;
  ctx.ui.setStatus(
    BRIDGE_RESP_KEY,
    JSON.stringify({ reqId, ok: true, data }),
  );
}

export function sendError(
  ctx: Pick<ExtensionContext, "hasUI" | "ui">,
  reqId: string,
  error: unknown,
): void {
  if (!ctx.hasUI) return;
  const message = error instanceof Error ? error.message : String(error);
  ctx.ui.setStatus(
    BRIDGE_RESP_KEY,
    JSON.stringify({ reqId, ok: false, error: message }),
  );
}

export function sendTelemetry(
  ctx: Pick<ExtensionContext, "hasUI" | "ui">,
  snapshot: unknown,
): void {
  if (!ctx.hasUI) return;
  ctx.ui.setStatus(BRIDGE_TELEMETRY_KEY, JSON.stringify(snapshot));
}

export function sendBridgeEvent(
  ctx: Pick<ExtensionContext, "hasUI" | "ui">,
  event: unknown,
): void {
  if (!ctx.hasUI || typeof ctx.ui?.setStatus !== "function") return;
  ctx.ui.setStatus(BRIDGE_EVENT_KEY, JSON.stringify(event));
}
