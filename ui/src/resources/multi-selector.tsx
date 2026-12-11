import { useDebouncedTermSearch, useRead } from "@/lib/hooks";
import { multiSelectStyles } from "@/lib/utils";
import { keepPreviousData } from "@tanstack/react-query";
import { MultiSelect } from "@mantine/core";
import { Types } from "komodo_client";
import { useMemo } from "react";
import { UsableResource } from ".";
import { fmtResourceType } from "@/lib/formatting";
import { resourceMultiSelectOptions } from "@/lib/resource-options";

/**
 * Multi select over resource names, using server side term search
 * with `limit: 10` instead of pulling the full resource list. With
 * `byId`, over resource ids, shown by name.
 */
export default function ResourceMultiSelector({
  type,
  value,
  onChange,
  templates = Types.TemplatesQueryBehavior.Exclude,
  placeholder,
  disabled,
  byId,
  error,
}: {
  type: UsableResource;
  /** The selected resource names (with `byId`: ids, or names). */
  value: string[];
  onChange: (names: string[]) => void;
  templates?: Types.TemplatesQueryBehavior;
  placeholder?: string;
  disabled?: boolean;
  /**
   * The values are ids (new picks), shown by the resources' names, eg.
   * for a list Core stores by id. A value may also be a name.
   */
  byId?: boolean;
  error?: string;
}) {
  const { search, setSearch, terms } = useDebouncedTermSearch();

  const resources = useRead(
    `List${type}s`,
    { query: { templates, terms }, limit: 10 },
    // Keep the previous options visible while the
    // next search fetches, to prevent flashing.
    { placeholderData: keepPreviousData },
  ).data;

  // With `byId`: the resources the values name, for their names.
  const selected = useRead(
    `List${type}s`,
    {
      query: { names: value, templates: Types.TemplatesQueryBehavior.Include },
      limit: value.length,
    },
    { enabled: !!byId && value.length > 0 },
  ).data;

  // Keep the selected names in the options,
  // even when they don't match the current search.
  const data = useMemo(() => {
    if (byId) {
      return resourceMultiSelectOptions(value, selected, resources);
    }
    const names = (resources ?? []).map((resource) => resource.name);
    for (const name of value) {
      if (!names.includes(name)) {
        names.push(name);
      }
    }
    return names;
  }, [byId, resources, selected, value]);

  return (
    <MultiSelect
      placeholder={placeholder ?? `Filter by ${fmtResourceType(type)}s`}
      value={value}
      onChange={onChange}
      data={data}
      maw={{ base: "100%", xs: 400 }}
      styles={multiSelectStyles()}
      searchable
      clearable
      disabled={disabled}
      error={error}
      searchValue={search}
      onSearchChange={setSearch}
      // The results are already filtered server side,
      // client side filtering would reapply single-term matching.
      filter={({ options }) => options}
    />
  );
}
