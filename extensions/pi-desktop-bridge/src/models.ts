import { join } from "node:path";
import { getAgentDir, type ExtensionContext } from "@earendil-works/pi-coding-agent";
import { readJsonFile, writeJsonAtomic } from "./config-core.ts";
import { getAllConfigs, type BridgeConfigPayload } from "./config.ts";
import {
  computeNextEnabledModels,
  deleteCustomModel,
  deleteProviderConfig,
  resetModelOverride,
  updateModelThinkingLevel,
  upsertModelConfig,
  upsertProviderConfig,
  type UpsertModelInput,
  type UpsertProviderInput,
} from "./models-core.ts";

export interface CatalogModelItem {
  provider: string;
  id: string;
  name: string;
  api: string;
  baseUrl?: string;
  reasoning: boolean;
  input: string[];
  contextWindow: number;
  maxTokens: number;
  cost: {
    input: number;
    output: number;
    cacheRead: number;
    cacheWrite: number;
  };
  thinkingLevelMap?: Record<string, string | null>;
  isCustom: boolean;
  hasOverride: boolean;
  isAvailable: boolean;
  isEnabled: boolean;
  defaultEffort: string;
}

export interface CatalogProviderItem {
  id: string;
  name: string;
  api: string;
  baseUrl: string;
  apiKeyRef: string;
  authHeader: boolean;
  isCustom: boolean;
  hasModelsJsonConfig: boolean;
  authStatus: string;
  models: CatalogModelItem[];
}

export interface ModelsCatalogPayload {
  providers: CatalogProviderItem[];
  enabledModelsActive: boolean;
  modelThinkingLevels: Record<string, string>;
}

function readCost(raw: unknown): { input: number; output: number; cacheRead: number; cacheWrite: number } {
  const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  return {
    input: typeof obj.input === "number" ? obj.input : 0,
    output: typeof obj.output === "number" ? obj.output : 0,
    cacheRead: typeof obj.cacheRead === "number" ? obj.cacheRead : 0,
    cacheWrite: typeof obj.cacheWrite === "number" ? obj.cacheWrite : 0,
  };
}

export function getModelsCatalog(ctx: ExtensionContext): ModelsCatalogPayload {
  const agentDir = getAgentDir();
  const modelsDoc = readJsonFile(join(agentDir, "models.json"));
  const settingsDoc = readJsonFile(join(agentDir, "settings.json"));
  const jsonProviders =
    modelsDoc.providers && typeof modelsDoc.providers === "object" && !Array.isArray(modelsDoc.providers)
      ? (modelsDoc.providers as Record<string, Record<string, unknown>>)
      : {};

  const enabledList = Array.isArray(settingsDoc.enabledModels)
    ? (settingsDoc.enabledModels as unknown[]).filter((x): x is string => typeof x === "string")
    : undefined;
  const enabledSet = enabledList && enabledList.length > 0 ? new Set(enabledList) : null;
  const modelThinkingLevels =
    settingsDoc.modelThinkingLevels &&
    typeof settingsDoc.modelThinkingLevels === "object" &&
    !Array.isArray(settingsDoc.modelThinkingLevels)
      ? { ...(settingsDoc.modelThinkingLevels as Record<string, string>) }
      : {};

  const registry = ctx.modelRegistry;
  const allRegModels = typeof registry.getAll === "function" ? registry.getAll() : [];
  const availRegModels = typeof registry.getAvailable === "function" ? registry.getAvailable() : [];
  const availKeys = new Set(availRegModels.map((m) => `${m.provider}/${m.id}`));

  const providerMap = new Map<string, CatalogProviderItem>();
  const ensureProvider = (id: string): CatalogProviderItem => {
    let entry = providerMap.get(id);
    if (entry) return entry;
    const jp = jsonProviders[id] ?? {};
    let displayName = typeof jp.name === "string" && jp.name ? jp.name : id;
    if (displayName === id && typeof registry.getProviderDisplayName === "function") {
      try {
        const regName = registry.getProviderDisplayName(id);
        if (regName) displayName = regName;
      } catch {
        // Ignore
      }
    }
    let authStatus = "none";
    if (typeof registry.getProviderAuthStatus === "function") {
      try {
        const st = registry.getProviderAuthStatus(id) as unknown;
        if (typeof st === "string") authStatus = st;
        else if (st && typeof st === "object") {
          const obj = st as Record<string, unknown>;
          if (obj.configured || obj.authenticated || obj.ok) authStatus = "configured";
          else if (typeof obj.status === "string") authStatus = obj.status;
          else if (typeof obj.kind === "string") authStatus = obj.kind;
        }
      } catch {
        // Ignore
      }
    }
    const rawKey = typeof jp.apiKey === "string" ? jp.apiKey : "";
    const apiKeyRef = rawKey.startsWith("$") || rawKey.startsWith("!") ? rawKey : rawKey ? "configured" : "";
    entry = {
      id,
      name: displayName,
      api: typeof jp.api === "string" ? jp.api : "openai-completions",
      baseUrl: typeof jp.baseUrl === "string" ? jp.baseUrl : "",
      apiKeyRef,
      authHeader: Boolean(jp.authHeader),
      isCustom: id in jsonProviders && !allRegModels.some((m) => m.provider === id && !((Array.isArray(jp.models) ? jp.models : []).some((jm: { id?: string }) => jm?.id === m.id))),
      hasModelsJsonConfig: id in jsonProviders,
      authStatus,
      models: [],
    };
    providerMap.set(id, entry);
    return entry;
  };

  const seenModels = new Set<string>();
  for (const m of allRegModels) {
    const prov = ensureProvider(m.provider);
    const key = `${m.provider}/${m.id}`;
    if (seenModels.has(key)) continue;
    seenModels.add(key);

    const jp = jsonProviders[m.provider] ?? {};
    const customArr = Array.isArray(jp.models) ? (jp.models as Array<Record<string, unknown>>) : [];
    const overridesObj =
      jp.modelOverrides && typeof jp.modelOverrides === "object" && !Array.isArray(jp.modelOverrides)
        ? (jp.modelOverrides as Record<string, Record<string, unknown>>)
        : {};
    const isCustom = customArr.some((cm) => cm && cm.id === m.id);
    const hasOverride = m.id in overridesObj;
    const rawThinkingMap = (m as unknown as { thinkingLevelMap?: Record<string, string | null> }).thinkingLevelMap;
    const customMap = isCustom
      ? (customArr.find((cm) => cm?.id === m.id)?.thinkingLevelMap as Record<string, string | null> | undefined)
      : (overridesObj[m.id]?.thinkingLevelMap as Record<string, string | null> | undefined);

    const isEnabled = enabledSet === null ? true : enabledSet.has(key);
    prov.models.push({
      provider: m.provider,
      id: m.id,
      name: m.name || m.id,
      api: m.api || prov.api,
      baseUrl: (m as unknown as { baseUrl?: string }).baseUrl,
      reasoning: Boolean(m.reasoning),
      input: Array.isArray(m.input) && m.input.length > 0 ? m.input : ["text"],
      contextWindow: typeof m.contextWindow === "number" ? m.contextWindow : 128000,
      maxTokens: typeof m.maxTokens === "number" ? m.maxTokens : 16384,
      cost: readCost(m.cost),
      thinkingLevelMap: customMap ?? rawThinkingMap,
      isCustom,
      hasOverride,
      isAvailable: availKeys.has(key),
      isEnabled,
      defaultEffort: modelThinkingLevels[key] ?? "inherit",
    });
  }

  // Also ensure providers declared solely in models.json appear even if auth isn't active yet
  for (const [pid, jp] of Object.entries(jsonProviders)) {
    const prov = ensureProvider(pid);
    const customArr = Array.isArray(jp.models) ? (jp.models as Array<Record<string, unknown>>) : [];
    for (const cm of customArr) {
      if (!cm || typeof cm.id !== "string" || !cm.id) continue;
      const key = `${pid}/${cm.id}`;
      if (seenModels.has(key)) continue;
      seenModels.add(key);
      prov.models.push({
        provider: pid,
        id: cm.id,
        name: typeof cm.name === "string" && cm.name ? cm.name : cm.id,
        api: typeof cm.api === "string" && cm.api ? cm.api : prov.api,
        baseUrl: typeof cm.baseUrl === "string" ? cm.baseUrl : undefined,
        reasoning: Boolean(cm.reasoning),
        input: Array.isArray(cm.input) && cm.input.length > 0 ? (cm.input as string[]) : ["text"],
        contextWindow: typeof cm.contextWindow === "number" ? cm.contextWindow : 128000,
        maxTokens: typeof cm.maxTokens === "number" ? cm.maxTokens : 16384,
        cost: readCost(cm.cost),
        thinkingLevelMap:
          cm.thinkingLevelMap && typeof cm.thinkingLevelMap === "object"
            ? (cm.thinkingLevelMap as Record<string, string | null>)
            : undefined,
        isCustom: true,
        hasOverride: false,
        isAvailable: availKeys.has(key),
        isEnabled: enabledSet === null ? true : enabledSet.has(key),
        defaultEffort: modelThinkingLevels[key] ?? "inherit",
      });
    }
  }

  const providers = [...providerMap.values()].sort((a, b) => {
    const aAvail = a.models.some((m) => m.isAvailable) ? 0 : 1;
    const bAvail = b.models.some((m) => m.isAvailable) ? 0 : 1;
    if (aAvail !== bAvail) return aAvail - bAvail;
    return a.name.toLowerCase().localeCompare(b.name.toLowerCase());
  });
  for (const p of providers) {
    p.models.sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
  }

  return {
    providers,
    enabledModelsActive: enabledSet !== null,
    modelThinkingLevels,
  };
}

export async function mutateModels(
  ctx: ExtensionContext,
  payload: Record<string, unknown>,
  cwd?: string,
): Promise<{ catalog: ModelsCatalogPayload; config: BridgeConfigPayload }> {
  const agentDir = getAgentDir();
  const modelsPath = join(agentDir, "models.json");
  const settingsPath = join(agentDir, "settings.json");
  const action = String(payload.action ?? "");

  let modelsDoc = readJsonFile(modelsPath);
  let settingsDoc = readJsonFile(settingsPath);
  let writeModels = false;
  let writeSettings = false;

  switch (action) {
    case "upsertProvider": {
      modelsDoc = upsertProviderConfig(modelsDoc, payload.provider as UpsertProviderInput);
      writeModels = true;
      break;
    }
    case "deleteProvider": {
      const pid = String(payload.providerId ?? "");
      modelsDoc = deleteProviderConfig(modelsDoc, pid);
      writeModels = true;
      break;
    }
    case "upsertModel": {
      const modelInput = payload.model as UpsertModelInput;
      modelsDoc = upsertModelConfig(modelsDoc, modelInput);
      writeModels = true;
      if (modelInput.defaultEffort !== undefined) {
        settingsDoc = updateModelThinkingLevel(
          settingsDoc,
          modelInput.provider,
          modelInput.id,
          modelInput.defaultEffort,
        );
        writeSettings = true;
      }
      break;
    }
    case "resetModelOverride": {
      modelsDoc = resetModelOverride(
        modelsDoc,
        String(payload.provider ?? ""),
        String(payload.id ?? ""),
      );
      writeModels = true;
      break;
    }
    case "deleteModel": {
      modelsDoc = deleteCustomModel(
        modelsDoc,
        String(payload.provider ?? ""),
        String(payload.id ?? ""),
      );
      writeModels = true;
      break;
    }
    case "setModelEnabled": {
      const catalogNow = getModelsCatalog(ctx);
      const allKeys = catalogNow.providers.flatMap((p) => p.models.map((m) => `${p.id}/${m.id}`));
      const cur = Array.isArray(settingsDoc.enabledModels)
        ? (settingsDoc.enabledModels as string[])
        : undefined;
      const key = `${String(payload.provider ?? "")}/${String(payload.id ?? "")}`;
      settingsDoc = {
        ...settingsDoc,
        enabledModels: computeNextEnabledModels(cur, allKeys, [
          { key, enabled: Boolean(payload.enabled) },
        ]),
      };
      writeSettings = true;
      break;
    }
    case "setProviderEnabled": {
      const pid = String(payload.provider ?? "");
      const enabled = Boolean(payload.enabled);
      const catalogNow = getModelsCatalog(ctx);
      const allKeys = catalogNow.providers.flatMap((p) => p.models.map((m) => `${p.id}/${m.id}`));
      const cur = Array.isArray(settingsDoc.enabledModels)
        ? (settingsDoc.enabledModels as string[])
        : undefined;
      const updates =
        catalogNow.providers
          .find((p) => p.id === pid)
          ?.models.map((m) => ({ key: `${pid}/${m.id}`, enabled })) ?? [];
      settingsDoc = {
        ...settingsDoc,
        enabledModels: computeNextEnabledModels(cur, allKeys, updates),
      };
      writeSettings = true;
      break;
    }
    default:
      throw new Error(`Unknown models-mutate action: ${action}`);
  }

  if (writeModels) writeJsonAtomic(modelsPath, modelsDoc);
  if (writeSettings) writeJsonAtomic(settingsPath, settingsDoc);

  if (typeof ctx.modelRegistry.refresh === "function") {
    try {
      await ctx.modelRegistry.refresh();
    } catch {
      // Ignore refresh failures (e.g. offline catalog)
    }
  }

  return {
    catalog: getModelsCatalog(ctx),
    config: getAllConfigs(cwd ?? ctx.cwd),
  };
}
