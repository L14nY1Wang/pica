function toNonNegativeInt(value) {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
    return undefined;
  }
  const rounded = Math.round(value);
  if (!Number.isSafeInteger(rounded) || rounded < 0) {
    return undefined;
  }
  return rounded === 0 ? 0 : rounded;
}

function normalizeModelEntry(idHint, raw) {
  if (!raw || typeof raw !== 'object') {
    const id = String(idHint || '').trim();
    return id ? { id, display_name: id } : null;
  }

  const id = String(raw.id || idHint || '').trim();
  if (!id) return null;

  const displayName = String(raw.display_name || raw.name || id);
  const contextWindow =
    raw.context_window ?? raw.contextWindow ?? raw.limit?.context ?? undefined;
  const maxOutputTokens =
    raw.max_output_tokens ?? raw.maxOutputTokens ?? raw.limit?.output ?? undefined;
  const supportsVision =
    typeof raw.supports_vision === 'boolean'
      ? raw.supports_vision
      : Array.isArray(raw.modalities?.input)
        ? raw.modalities.input.includes('image')
        : undefined;
  const supportsReasoning =
    typeof raw.supports_reasoning === 'boolean'
      ? raw.supports_reasoning
      : typeof raw.reasoning === 'boolean'
        ? raw.reasoning
        : undefined;
  const reasoningLevels = Array.isArray(raw.reasoning_levels)
    ? raw.reasoning_levels.map((v) => String(v))
    : undefined;

  const out = {
    id,
    display_name: displayName,
  };
  const safeContextWindow = toNonNegativeInt(contextWindow);
  if (safeContextWindow !== undefined) {
    out.context_window = safeContextWindow;
  }
  const safeMaxOutputTokens = toNonNegativeInt(maxOutputTokens);
  if (safeMaxOutputTokens !== undefined) {
    out.max_output_tokens = safeMaxOutputTokens;
  }
  if (typeof supportsVision === 'boolean') {
    out.supports_vision = supportsVision;
  }
  if (typeof supportsReasoning === 'boolean') {
    out.supports_reasoning = supportsReasoning;
  }
  if (reasoningLevels && reasoningLevels.length > 0) {
    out.reasoning_levels = reasoningLevels;
  }
  return out;
}

function collectModels(container, outMap) {
  if (!container) return;
  if (Array.isArray(container)) {
    for (const item of container) {
      const idHint = typeof item === 'string' ? item : item?.id;
      const normalized = normalizeModelEntry(idHint, item);
      if (normalized) outMap.set(normalized.id, normalized);
    }
    return;
  }
  if (typeof container === 'object') {
    for (const [key, val] of Object.entries(container)) {
      const normalized = normalizeModelEntry(key, val);
      if (normalized) outMap.set(normalized.id, normalized);
    }
  }
}

/**
 * Invokes `auth.loader(getAuth, provider)` and returns normalized `PluginModel[]`
 * from `provider.models` (or `loaderResult.models` if provided).
 */
export async function listBridgeModels(adapter, params = {}) {
  await adapter.init();
  const providerId = String(params?.provider_id || adapter.getAuthProvider() || 'opencode-provider');
  const providerObj = {
    id: providerId,
    name: providerId,
    models: {},
  };

  const storedAuth = await adapter.getAuth();
  let loaderResult = {};
  try {
    loaderResult = await adapter.resolveLoaderConfig(providerObj);
  } catch (err) {
    // Many real OpenCode auth.loader implementations dereference `auth.type`
    // without guarding against `undefined` when unauthenticated.
    if (!storedAuth) {
      return [];
    }
    throw err;
  }
  const byId = new Map();
  collectModels(providerObj.models, byId);
  if (loaderResult && loaderResult.models) {
    collectModels(loaderResult.models, byId);
  }
  return Array.from(byId.values());
}
