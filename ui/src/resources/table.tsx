import { Group, Stack, StackProps } from "@mantine/core";
import {
  AnyResourceQuery,
  RequiredResourceComponents,
  ResourceComponents,
  ResourceTypeDependent,
  UsableResource,
} from ".";
import ResourceNotFound from "./not-found";
import ListPagination from "@/components/list-pagination";
import { LabelledSwitch, SearchInput, TableSkeleton } from "mogh_ui";
import TemplateQuerySelector from "@/components/template-query-selector";
import TagsFilter from "@/components/tags/filter";
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  useDebouncedTermSearch,
  useFilterByUpdateAvailable,
  useRead,
  useSelectedResources,
  useTagsFilter,
  useTemplatesQueryBehavior,
  useCanCreate,
} from "@/lib/hooks";
import ServerShowStats from "./server/show-stats";
import ExportToml from "@/components/export-toml";

export interface ResourceTableProps extends StackProps {
  type: UsableResource;
  showTagsQuery?: boolean;
  showTemplateQuery?: boolean;
  showAvailableUpdatesQuery?: boolean;
  newProps?: Parameters<RequiredResourceComponents["New"]>[0];
  specific?: AnyResourceQuery["specific"];
}

export default function ResourceTable({
  type,
  showTagsQuery,
  showTemplateQuery,
  showAvailableUpdatesQuery,
  newProps,
  specific,
  ...stackProps
}: ResourceTableProps) {
  // Mirrors the backend create permission for this resource type.
  const canCreate = useCanCreate(type);

  // The rows picked for the batch executions belong to this table: the
  // selection is one per resource type, so the Stacks picked on /stacks
  // stayed picked in a Server's Stacks table, whose Execute menu then
  // ran on rows it doesn't show. Cleared when the table goes.
  const [, setSelected] = useSelectedResources(type);
  useEffect(() => () => setSelected([]), [setSelected]);

  const [page, setPage] = useState(0);

  const { search, setSearch, terms } = useDebouncedTermSearch({
    onUpdate: () => setPage(0),
  });

  const [filterUpdateAvailable, toggleFilterUpdateAvailable] =
    useFilterByUpdateAvailable();

  const tags = useTagsFilter();
  const [templates] = useTemplatesQueryBehavior();

  // Server side sort, passed up from the table.
  // The sort keys are resource type specific, so ignore
  // any sort captured on a previously selected type.
  const [_sort, _setSort] = useState<{
    type: UsableResource;
    sort_by?: string;
    sort_desc?: boolean;
  }>({ type });
  const sort = _sort.type === type ? _sort : { type };
  const setSort = useCallback(
    (sort: { sort_by?: string; sort_desc?: boolean }) =>
      _setSort({ type, ...sort }),
    [type],
  );

  const query: AnyResourceQuery = useMemo(
    () => ({
      terms,
      tags: showTagsQuery ? tags : undefined,
      templates: showTemplateQuery ? templates : undefined,
      specific:
        showAvailableUpdatesQuery && (type === "Stack" || type === "Deployment")
          ? { update_available: filterUpdateAvailable, ...specific }
          : specific,
    }),
    [
      type,
      terms,
      showTagsQuery,
      tags,
      showTemplateQuery,
      templates,
      showAvailableUpdatesQuery,
      filterUpdateAvailable,
      specific,
    ],
  );

  const resourcesData = useRead(
    `List${type}s`,
    {
      query,
      page,
      sort_by: sort.sort_by as ResourceTypeDependent,
      sort_desc: sort.sort_desc,
    },
    {
      refetchInterval: 15_000,
      // Keep the previous rows visible while fetching after a query key
      // change (page / sort / search / filters) to prevent table flashing.
      // Must NOT keep them across a change of resource type.
      placeholderData: (prev, prevQuery) =>
        prevQuery?.queryKey[0] === `List${type}s` ? prev : undefined,
    },
  ).data;
  // A stable empty list while loading, for the table memo below.
  const resources = useMemo(() => resourcesData ?? [], [resourcesData]);

  // Set to page 0 whenever the resource type, any filter,
  // or the sort changes, otherwise the query can point past
  // the last page and come back empty.
  useEffect(() => {
    setPage(0);
  }, [
    type,
    tags,
    templates,
    filterUpdateAvailable,
    sort.sort_by,
    sort.sort_desc,
  ]);

  const RC = ResourceComponents[type];

  const Table = useMemo(
    () =>
      resources && RC ? (
        <RC.Table resources={resources} onServerSort={setSort} />
      ) : (
        <TableSkeleton />
      ),
    [RC, resources, setSort],
  );

  if (!RC) {
    return <ResourceNotFound type={type} />;
  }

  return (
    <Stack {...stackProps}>
      <Group w={{ base: "100%", xs: "fit-content" }}>
        {canCreate && <RC.New {...newProps} />}
        <RC.BatchExecutions />
        <ListPagination
          page={page}
          setPage={setPage}
          count={resources.length}
        />
        <SearchInput value={search} onSearch={setSearch} />
        {showTagsQuery && <TagsFilter />}
        {showAvailableUpdatesQuery &&
          (type === "Stack" || type === "Deployment") && (
            <LabelledSwitch
              label="Pending Update"
              checked={filterUpdateAvailable}
              onCheckedChange={toggleFilterUpdateAvailable}
              opacity={0.7}
              fz="sm"
            />
          )}
        {showTemplateQuery && <TemplateQuerySelector />}
        {type === "Server" && <ServerShowStats />}
        <ExportToml listQuery={{ type, query }} tags={tags} />
      </Group>

      {Table}
    </Stack>
  );
}
