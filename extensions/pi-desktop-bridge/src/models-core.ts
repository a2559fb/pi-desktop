import { mergePreservingUnknown } from "./config-core.ts";

export interface UpsertProviderInput {
  id: string;
  name?: string;
  baseUrl?: string;
  api?: string;
  apiKey?: string;
  authHeader?: boolean;
}

export interface UpsertModelInput {
  provider: string;
  id: string;
  name?: string;
  api?: string;
  isCustom: boolean;
  reasoning: boolean;
  input: string[];
  contextWindow?: number;
  maxTokens?: number;
  cost?: {
    input: number;
    output: number;
    cacheRead: number;
    cacheWrite: number;
  };
  thinkingLevelMap?: Record<string, string | null>;
  defaultEffort?: string;
}

function getProvidersObject(modelsDoc: Record<string, unknown>): Record<string, Record<string, unknown>> {
  const existing = modelsDoc.providers;
  if (existing && typeof existing === "object" && !Array.isArray(existing)) {
    return { ...(existing as Record<string, Record<string, unknown>>) };
  }
  return {};
}

export function upsertProviderConfig(
  modelsDoc: Record<string, unknown>,
  input: UpsertProviderInput,
): Record<string, unknown> {
  const id = input.id.trim();
  if (!id) throw new Error("Provider ID is required");

  const providers = getProvidersObject(modelsDoc);
  const existing =
    providers[id] && typeof providers[id] === "object" && !Array.isArray(providers[id])
      ? (providers[id] as Record<string, unknown>)
      : {};

  const patch: Record<string, unknown> = {};
  if (input.name !== undefined) patch.name = input.name.trim() || null;
  if (input.baseUrl !== undefined) patch.baseUrl = input.baseUrl.trim() || null;
  if (input.api !== undefined) patch.api = input.api.trim() || null;
  if (input.apiKey !== undefined) {
    const trimmed = input.apiKey.trim();
    patch.apiKey = trimmed.length > 0 ? trimmed : null;
  }
  if (input.authHeader !== undefined) {
    patch.authHeader = input.authHeader;
  }

  providers[id] = mergePreservingUnknown(existing, patch);
  return { ...modelsDoc, providers };
}

export function deleteProviderConfig(
  modelsDoc: Record<string, unknown>,
  providerId: string,
): Record<string, unknown> {
  const id = providerId.trim();
  const providers = getProvidersObject(modelsDoc);
  if (!(id in providers)) return modelsDoc;
  delete providers[id];
  return { ...modelsDoc, providers };
}

function normalizeThinkingLevelMap(
  raw: Record<string, string | null> | undefined,
): Record<string, string | null> | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const out: Record<string, string | null> = {};
  let hasAny = false;
  for (const [k, v] of Object.entries(raw)) {
    if (v === null) {
      out[k] = null;
      hasAny = true;
    } else if (typeof v === "string" && v.trim().length > 0) {
      out[k] = v.trim();
      hasAny = true;
    }
  }
  return hasAny ? out : undefined;
}

export function upsertModelConfig(
  modelsDoc: Record<string, unknown>,
  input: UpsertModelInput,
): Record<string, unknown> {
  const providerId = input.provider.trim();
  const modelId = input.id.trim();
  if (!providerId) throw new Error("Provider ID is required");
  if (!modelId) throw new Error("Model ID is required");

  const providers = getProvidersObject(modelsDoc);
  const provEntry =
    providers[providerId] && typeof providers[providerId] === "object" && !Array.isArray(providers[providerId])
      ? { ...(providers[providerId] as Record<string, unknown>) }
      : {};

  const existingModels = Array.isArray(provEntry.models)
    ? [...(provEntry.models as Array<Record<string, unknown>>)]
    : [];
  const existingIdx = existingModels.findIndex((m) => m && m.id === modelId);
  const mapNorm = normalizeThinkingLevelMap(input.thinkingLevelMap);
  const inputTypes = Array.isArray(input.input) && input.input.length > 0 ? input.input : ["text"];

  if (input.isCustom || existingIdx >= 0) {
    const prev = existingIdx >= 0 ? existingModels[existingIdx] : {};
    const nextModel: Record<string, unknown> = {
      ...prev,
      id: modelId,
      reasoning: Boolean(input.reasoning),
      input: inputTypes,
    };
    if (input.name && input.name.trim()) nextModel.name = input.name.trim();
    else delete nextModel.name;
    if (input.api && input.api.trim() && input.api.trim() !== "inherit") {
      nextModel.api = input.api.trim();
    } else if (input.api === "inherit" || input.api === "") {
      delete nextModel.api;
    }
    if (typeof input.contextWindow === "number" && input.contextWindow > 0) {
      nextModel.contextWindow = Math.round(input.contextWindow);
    }
    if (typeof input.maxTokens === "number" && input.maxTokens > 0) {
      nextModel.maxTokens = Math.round(input.maxTokens);
    }
    if (input.cost) {
      nextModel.cost = {
        input: Number(input.cost.input) || 0,
        output: Number(input.cost.output) || 0,
        cacheRead: Number(input.cost.cacheRead) || 0,
        cacheWrite: Number(input.cost.cacheWrite) || 0,
      };
    }
    if (mapNorm) nextModel.thinkingLevelMap = mapNorm;
    else delete nextModel.thinkingLevelMap;

    if (existingIdx >= 0) {
      existingModels[existingIdx] = nextModel;
    } else {
      existingModels.push(nextModel);
    }
    provEntry.models = existingModels;
  } else {
    const overrides =
      provEntry.modelOverrides &&
      typeof provEntry.modelOverrides === "object" &&
      !Array.isArray(provEntry.modelOverrides)
        ? { ...(provEntry.modelOverrides as Record<string, Record<string, unknown>>) }
        : {};
    const nextOv: Record<string, unknown> = {
      reasoning: Boolean(input.reasoning),
      input: inputTypes,
    };
    if (input.name && input.name.trim()) nextOv.name = input.name.trim();
    if (typeof input.contextWindow === "number" && input.contextWindow > 0) {
      nextOv.contextWindow = Math.round(input.contextWindow);
    }
    if (typeof input.maxTokens === "number" && input.maxTokens > 0) {
      nextOv.maxTokens = Math.round(input.maxTokens);
    }
    if (input.cost) {
      nextOv.cost = {
        input: Number(input.cost.input) || 0,
        output: Number(input.cost.output) || 0,
        cacheRead: Number(input.cost.cacheRead) || 0,
        cacheWrite: Number(input.cost.cacheWrite) || 0,
      };
    }
    if (mapNorm) nextOv.thinkingLevelMap = mapNorm;
    overrides[modelId] = nextOv;
    provEntry.modelOverrides = overrides;
  }

  providers[providerId] = provEntry;
  return { ...modelsDoc, providers };
}

export function resetModelOverride(
  modelsDoc: Record<string, unknown>,
  providerId: string,
  modelId: string,
): Record<string, unknown> {
  const providers = getProvidersObject(modelsDoc);
  const prov = providers[providerId];
  if (!prov || typeof prov !== "object") return modelsDoc;
  const provEntry = { ...prov };
  if (provEntry.modelOverrides && typeof provEntry.modelOverrides === "object" && !Array.isArray(provEntry.modelOverrides)) {
    const ov = { ...(provEntry.modelOverrides as Record<string, unknown>) };
    delete ov[modelId];
    if (Object.keys(ov).length === 0) delete provEntry.modelOverrides;
    else provEntry.modelOverrides = ov;
  }
  providers[providerId] = provEntry;
  return { ...modelsDoc, providers };
}

export function deleteCustomModel(
  modelsDoc: Record<string, unknown>,
  providerId: string,
  modelId: string,
): Record<string, unknown> {
  const providers = getProvidersObject(modelsDoc);
  const prov = providers[providerId];
  if (!prov || typeof prov !== "object") return modelsDoc;
  const provEntry = { ...prov };
  if (Array.isArray(provEntry.models)) {
    const filtered = (provEntry.models as Array<Record<string, unknown>>).filter(
      (m) => m && m.id !== modelId,
    );
    if (filtered.length === 0) delete provEntry.models;
    else provEntry.models = filtered;
  }
  providers[providerId] = provEntry;
  return { ...modelsDoc, providers };
}

export function computeNextEnabledModels(
  currentEnabled: string[] | undefined,
  allKnownKeys: string[],
  updates: Array<{ key: string; enabled: boolean }>,
): string[] {
  const base =
    Array.isArray(currentEnabled) && currentEnabled.length > 0
      ? new Set(currentEnabled)
      : new Set(allKnownKeys);
  for (const upd of updates) {
    if (upd.enabled) base.add(upd.key);
    else base.delete(upd.key);
  }
  return [...base];
}

export function updateModelThinkingLevel(
  settingsDoc: Record<string, unknown>,
  providerId: string,
  modelId: string,
  effort: string | undefined,
): Record<string, unknown> {
  const key = `${providerId}/${modelId}`;
  const prevMap =
    settingsDoc.modelThinkingLevels &&
    typeof settingsDoc.modelThinkingLevels === "object" &&
    !Array.isArray(settingsDoc.modelThinkingLevels)
      ? { ...(settingsDoc.modelThinkingLevels as Record<string, string>) }
      : {};
  const trimmed = (effort ?? "").trim();
  if (!trimmed || trimmed === "inherit") {
    delete prevMap[key];
  } else {
    prevMap[key] = trimmed;
  }
  const next = { ...settingsDoc };
  if (Object.keys(prevMap).length === 0) {
    delete next.modelThinkingLevels;
  } else {
    next.modelThinkingLevels = prevMap;
  }
  return next;
}
