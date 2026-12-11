// The options of a resource multi select which stores ids.
//
// No `@/` imports: `node --test src/lib/resource-options.test.mjs`
// loads this file directly.

export interface ResourceOption {
  value: string;
  label: string;
}

/**
 * The options of a resource multi select storing ids (eg. a SendAlert
 * stage's Alerters, which Core stores by id): each selected value (an
 * id, or a name picked before a save) labelled with its resource's
 * name, then the search results not selected yet (by id or by name),
 * valued by id. (Picking by name showed a saved stage's Alerters as
 * ids, and picking the same Alerter again added it twice.)
 *
 * `selected`: the resources the values resolve to (a list query by the
 * values matches names and ids). `results`: the current search.
 */
export function resourceMultiSelectOptions(
  values: string[],
  selected: { id: string; name: string }[] | undefined,
  results: { id: string; name: string }[] | undefined,
): ResourceOption[] {
  const known = [...(selected ?? []), ...(results ?? [])];
  const options: ResourceOption[] = values.map((value) => ({
    value,
    label:
      known.find((resource) => resource.id === value || resource.name === value)
        ?.name ?? value,
  }));
  // A resource is selected when a value names it by id or name.
  const taken = new Set(values);
  for (const resource of known) {
    if (taken.has(resource.id) || taken.has(resource.name)) continue;
    if (!results?.some((result) => result.id === resource.id)) continue;
    taken.add(resource.id);
    options.push({ value: resource.id, label: resource.name });
  }
  return options;
}

/** The resource types whose list query filters by `specific.states`. */
const STATE_QUERY_TYPES = [
  "Server",
  "Stack",
  "Deployment",
  "Build",
  "Repo",
  "Procedure",
  "Action",
];

/** The rows a resource picker shows, at most. */
export const SELECTOR_LIMIT = 10;

/**
 * The `List<Type>s` params of a resource picker (`ResourceSelector`),
 * which asks Core for 10 rows matching the search. Its `state` /
 * `excludeIds` filters were applied in the browser to those 10 only,
 * so the picker could show fewer, or none, while matching resources
 * existed. A `state` goes to Core where the type's query takes
 * `states`; otherwise (and for each excluded id, which may take a
 * place) enough more rows are fetched to filter from.
 */
export function resourceSelectorParams<Query extends object>(
  type: string,
  query: Query,
  { state, excludeIds }: { state?: unknown; excludeIds?: string[] },
): { query: Query & { specific?: { states: unknown[] } }; limit: number } {
  const coreFiltersState = !!state && STATE_QUERY_TYPES.includes(type);
  return {
    query: coreFiltersState ? { ...query, specific: { states: [state] } } : query,
    limit:
      (state && !coreFiltersState ? 100 : SELECTOR_LIMIT) +
      (excludeIds?.length ?? 0),
  };
}
