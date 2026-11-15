import {
  useDebouncedTermSearch,
  useDockerSelectionState,
  useRead,
  useTagsFilter,
} from "@/lib/hooks";
import { keepPreviousData } from "@tanstack/react-query";
import { Types } from "komodo_client";
import { ICONS } from "@/lib/icons";
import { DataTable } from "mogh_ui";
import { Page } from "mogh_ui";
import { Group, Stack } from "@mantine/core";
import { useEffect, useMemo, useState } from "react";
import { SearchInput } from "mogh_ui";
import TagsFilter from "@/components/tags/filter";
import ResourceMultiSelector from "@/resources/multi-selector";
import ListPagination from "@/components/list-pagination";
import DockerBatchExecutions from "@/components/docker/batch-executions";
import { containerColumns } from "@/components/docker/container-columns";
import { dockerSelectKey } from "@/lib/docker-selection";

const CONTAINER_SORT_KEYS = Object.values(Types.ContainerSortBy);

export default function Containers() {
  const [selectedServers, setSelectedServers] = useState<string[]>([]);

  const [page, setPage] = useState(0);

  const { search, setSearch, terms } = useDebouncedTermSearch({
    onUpdate: () => setPage(0),
  });

  const tags = useTagsFilter();

  // Server side sort, passed up from the table.
  const [sort, setSort] = useState<{
    sort_by?: Types.ContainerSortBy;
    sort_desc?: boolean;
  }>({});

  // Set to page 0 whenever any filter or the sort changes,
  // otherwise the query can point past the last page and come back empty.
  useEffect(() => {
    setPage(0);
  }, [selectedServers, tags, sort.sort_by, sort.sort_desc]);

  const containersData = useRead(
    "ListAllContainers",
    {
      terms,
      servers: selectedServers,
      tags,
      page,
      sort_by: sort.sort_by,
      sort_desc: sort.sort_desc,
    },
    {
      refetchInterval: 15_000,
      // Keep the previous rows visible while fetching after a query key
      // change (page / sort / search / filters) to prevent table flashing.
      placeholderData: keepPreviousData,
    },
  ).data;
  // A stable empty list while loading, for the table memo below.
  const containers = useMemo(() => containersData ?? [], [containersData]);

  // The rows of the page shown only (lib/docker-selection.ts): the
  // pages are fetched by Core, so rows picked on another page (or
  // before a filter changed) aren't shown, and a batch action must not
  // run on them.
  const rowKeys = useMemo(
    () =>
      containers.map(({ server_id, name }) => dockerSelectKey(server_id, name)),
    [containers],
  );
  const selectionState = useDockerSelectionState("Container", rowKeys);

  const Table = useMemo(() => {
    return (
      <DataTable
        data={containers}
        tableKey="containers-page-v1"
        manualSorting
        onSortingStateChange={(sorting) => {
          const sort = sorting.find((s) =>
            CONTAINER_SORT_KEYS.includes(s.id as Types.ContainerSortBy),
          );
          setSort(
            sort
              ? {
                  sort_by: sort.id as Types.ContainerSortBy,
                  sort_desc: sort.desc,
                }
              : {},
          );
        }}
        selectOptions={{
          selectKey: ({ server_id, name }) => dockerSelectKey(server_id, name),
          state: selectionState,
        }}
        // Sorted by Core (`ContainerSortBy`), no sortFn of its own.
        columns={containerColumns({ withServer: true })}
      />
    );
  }, [containers, selectionState]);

  return (
    <Page
      title="Containers"
      icon={ICONS.Container}
      description="See containers across all servers."
    >
      <Stack>
        <Group w={{ base: "100%", xs: "fit-content" }}>
          <ResourceMultiSelector
            type="Server"
            value={selectedServers}
            onChange={setSelectedServers}
          />
          <DockerBatchExecutions type="Container" />
          <SearchInput value={search} onSearch={setSearch} />
          <TagsFilter />
          <ListPagination
            page={page}
            setPage={setPage}
            count={containers.length}
          />
        </Group>

        {Table}
      </Stack>
    </Page>
  );
}
