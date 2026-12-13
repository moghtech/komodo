import TagsFilter from "@/components/tags/filter";
import { keepPreviousData } from "@tanstack/react-query";
import {
  useCanCreate,
  useDebouncedTermSearch,
  useRead,
  useTagsFilter,
  useTemplatesQueryBehavior,
} from "@/lib/hooks";
import { usableResourcePath } from "@/lib/utils";
import {
  RequiredResourceComponents,
  ResourceComponents,
  ResourceTypeDependent,
  UsableResource,
} from "@/resources";
import { ICONS } from "@/lib/icons";
import { Section } from "mogh_ui";
import { Group, Stack, Text } from "@mantine/core";
import { useEffect, useMemo, useState } from "react";
import ListPagination from "@/components/list-pagination";
import { Link } from "react-router-dom";
import DashboardNoResources from "./no-resources";
import { ShowHideButton } from "mogh_ui";
import { SearchInput } from "mogh_ui";
import TemplateQuerySelector from "@/components/template-query-selector";
import { useTranslation } from "react-i18next";

export default function DashboardTables() {
  const { search, setSearch, terms } = useDebouncedTermSearch();

  const Tables = useMemo(
    () =>
      Object.entries(ResourceComponents).map(([type, RC]) => (
        <TableSection
          key={type}
          type={type as UsableResource}
          RC={RC}
          terms={terms}
        />
      )),
    [terms],
  );
  return (
    <Stack gap="xl">
      <Group justify="end">
        <TemplateQuerySelector />
        <TagsFilter />
        <SearchInput value={search} onSearch={setSearch} />
      </Group>

      <DashboardNoResources />

      {Tables}
    </Stack>
  );
}

function TableSection({
  type,
  RC,
  terms,
}: {
  type: UsableResource;
  RC: RequiredResourceComponents;
  terms: string[];
}) {
  const { t } = useTranslation("enums");
  const canCreate = useCanCreate(type);
  const [show, setShow] = useState(true);
  const tags = useTagsFilter();
  const [templates] = useTemplatesQueryBehavior();

  const [page, setPage] = useState(0);
  // Server side sort, passed up from the table.
  const [sort, setSort] = useState<{
    sort_by?: string;
    sort_desc?: boolean;
  }>({});
  // Set to page 0 whenever any filter or the sort changes,
  // otherwise the query can point past the last page and come back empty.
  useEffect(() => {
    setPage(0);
  }, [terms, tags, templates, sort.sort_by, sort.sort_desc]);

  const resourcesData = useRead(
    `List${type}s`,
    {
      query: { terms, tags, templates },
      page,
      sort_by: sort.sort_by as ResourceTypeDependent,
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
  const resources = useMemo(() => resourcesData ?? [], [resourcesData]);

  const Table = useMemo(
    () => show && <RC.Table resources={resources} onServerSort={setSort} />,
    [RC, resources, show],
  );

  // Keep the section visible on empty pages past the first,
  // so the pagination controls remain available to navigate back.
  if (!resources.length && page === 0) return;

  const Icon = ICONS[type];

  return (
    <Section
      key={type}
      icon={<Icon size="1.3rem" />}
      gap="0.2rem"
      titleNode={
        <Text
          fz="h2"
          renderRoot={(props) => (
            <Link to={`/${usableResourcePath(type)}`} {...props} />
          )}
        >
          {t(`resourcesPlural.${type}`)}
        </Text>
      }
      titleRight={
        <Group>
          <ShowHideButton show={show} setShow={setShow} />
          {canCreate && <RC.New />}
          <RC.BatchExecutions />
          <ListPagination
            page={page}
            setPage={setPage}
            count={resources.length}
          />
        </Group>
      }
    >
      {Table}
    </Section>
  );
}
