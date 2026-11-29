import type { Model, Provider } from "../../lib/types/api.js";

export type ModelWithFallbacks = Model & { id?: string; owned_by?: string };
type ModelSearchFields = Partial<Pick<ModelWithFallbacks, "provider_id" | "model_id" | "display_name" | "id">>;

type SearchIndexEntry = ReturnType<typeof indexModel>;

function indexModel(m: ModelSearchFields) {
  const provider = (m.provider_id || "").toLowerCase();
  const modelId = (m.model_id || m.id || "").toLowerCase();
  const displayName = (m.display_name || "").toLowerCase();
  return {
    provider, modelId, displayName,
    haystack: `${provider}/${modelId} ${provider}:${modelId} ${provider}/${displayName} ${modelId} ${displayName} ${provider}`,
  };
}

export function normalizeModelQuery(query: string): string {
  return query.replace(/["']/g, "").trim().toLowerCase().replace(/\s+/g, " ");
}

function compileModelQuery(query: string): (m: SearchIndexEntry) => boolean {
  const tokens = query.split(" ").map((token) => {
    const slash = token.indexOf("/");
    const separator = slash >= 0 ? slash : token.indexOf(":");
    return {
      token,
      provider: separator >= 0 ? token.slice(0, separator) : "",
      model: separator >= 0 ? token.slice(separator + 1) : "",
    };
  });
  return (m) => tokens.every(({ token, provider, model }) =>
    m.haystack.includes(token) || Boolean(provider && model && m.provider.includes(provider) &&
      (m.modelId.includes(model) || m.displayName.includes(model))),
  );
}

/** Match quoted, case-insensitive model IDs, display names, and partial provider/model tokens. */
export function modelMatchesSearch(m: ModelSearchFields, query: string): boolean {
  const normalized = normalizeModelQuery(query);
  return !normalized || compileModelQuery(normalized)(indexModel(m));
}

function eligibleModels(models: ModelWithFallbacks[], excludedRowIds: ReadonlySet<number>, providers: Provider[]) {
  const activeProviders = new Set(providers.filter((p) => p.active !== false).map((p) => p.id));
  return models.filter((m) => m.active && (!providers.length || activeProviders.has(m.provider_id)) &&
    m.row_id != null && !excludedRowIds.has(m.row_id));
}

function groupModels(models: ModelWithFallbacks[]): Map<string, ModelWithFallbacks[]> {
  const groups = new Map<string, ModelWithFallbacks[]>();
  for (const model of models) {
    const group = groups.get(model.provider_id);
    if (group) group.push(model);
    else groups.set(model.provider_id, [model]);
  }
  return groups;
}

export function buildGlobalSearchGroups(
  query: string, models: ModelWithFallbacks[], excludedRowIds: ReadonlySet<number>, providers: Provider[] = [],
): Map<string, ModelWithFallbacks[]> {
  const normalized = normalizeModelQuery(query);
  const matches = compileModelQuery(normalized);
  return groupModels(eligibleModels(models, excludedRowIds, providers).filter((m) => !normalized || matches(indexModel(m))));
}

/** Snapshot eligible models and normalized fields once per modal, in provider order. */
export function createModelSearch(models: ModelWithFallbacks[], excludedRowIds: ReadonlySet<number>, providers: Provider[]) {
  const groups = groupModels(eligibleModels(models, excludedRowIds, providers));
  const ordered = [...groups.keys()].sort().flatMap((id) => groups.get(id) ?? []);
  const indexed = ordered.map((model) => ({ model, search: indexModel(model) }));
  return (normalizedQuery: string): ModelWithFallbacks[] => {
    if (!normalizedQuery) return ordered;
    const matches = compileModelQuery(normalizedQuery);
    const result: ModelWithFallbacks[] = [];
    for (const { model, search } of indexed) {
      if (matches(search)) result.push(model);
    }
    return result;
  };
}
