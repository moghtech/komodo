import ExportToml from "@/components/export-toml";
import ResourceUpdates from "@/components/updates/resource";
import {
  useListItemQuery,
  usePermissions,
  usePushRecentlyViewed,
  useResourceParamType,
  useSetTitle,
} from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import {
  ResourceComponents,
  SETTINGS_RESOURCES,
  UsableResource,
} from "@/resources";
import { AddResourceTags, ResourceTags } from "@/resources/tags";
import { DividedChildren, EntityPage } from "mogh_ui";
import { Section, PageBreadcrumbs } from "mogh_ui";
import { Group, Stack, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { Link, Navigate, useParams } from "react-router-dom";
import { resourceTypeCrumb, usableResourcePath } from "@/lib/utils";
import ResourceDescription from "@/resources/description";
import ResourceNotFound from "@/resources/not-found";
import NewResource from "@/resources/new";

export default function Resource() {
  const type = useResourceParamType();
  const id = useParams().id as string;

  // A first segment naming no resource type (eg. /settings/login-providers,
  // a typo): the list page shows Not Found for it too.
  if (!type) return <ResourceNotFound type={undefined} />;
  if (!id) return null;

  return <ResourceInner type={type} id={id} />;
}

function ResourceInner({ type, id }: { type: UsableResource; id: string }) {
  const RC = ResourceComponents[type];
  // Same query as `useListItem` under the hood, so they share the cache entry.
  // Used to distinguish "still loading" from "resource doesn't exist".
  const resources = useListItemQuery(type, id).data;
  const resource = RC.useListItem(id);

  const { canCreate, canExecute } = usePermissions({ type, id });

  usePushRecentlyViewed({ type, id });
  useSetTitle(resource?.name);

  if (!type || !id) return null;

  if (!resource) {
    // A url naming the resource (a link built from a name, or typed):
    // the lookup above also matches names, show it under its id.
    const named = resources?.find((item) => item.name === id);
    if (named) {
      return (
        <Navigate to={`/${usableResourcePath(type)}/${named.id}`} replace />
      );
    }
    if (resources) return <ResourceNotFound type={type} />;
    else return null;
  }

  let showExport = true;
  if (type === "ResourceSync") {
    const info = resource?.info as Types.ResourceSyncListItemInfo;
    showExport = !info?.file_contents && (info.file_contents || !info.managed);
  }

  return (
    <EntityPage
      backTo={
        "/" +
        (SETTINGS_RESOURCES.includes(type)
          ? "settings"
          : usableResourcePath(type))
      }
      breadcrumbs={
        <PageBreadcrumbs
          items={[
            ...(SETTINGS_RESOURCES.includes(type)
              ? [{ label: "Settings", to: "/settings" }]
              : []),
            resourceTypeCrumb(type),
            { label: resource.name },
          ]}
        />
      }
      actions={
        <>
          {canCreate && (
            // Keyed by the resource it copies: the page stays mounted
            // when the route moves to another resource whose list item
            // is cached, and the dialog kept the first one as its
            // source (disabled, so it couldn't be corrected).
            <NewResource key={`${type}:${id}`} type={type} copyId={id} />
          )}
          {showExport && <ExportToml targets={[{ type, id }]} />}
        </>
      }
    >
      <Stack hiddenFrom="lg" w="100%">
        <ResourceHeader type={type} id={id} />
        <ResourceUpdates type={type} id={id} />
      </Stack>
      <Group
        visibleFrom="lg"
        gap="xl"
        w="100%"
        align="stretch"
        grow
        preventGrowOverflow={false}
      >
        <ResourceHeader type={type} id={id} />
        <ResourceUpdates type={type} id={id} />
      </Group>

      <Stack gap="xl">
        {canExecute && Object.keys(RC.Executions).length > 0 && (
          <Section withBorder my="md">
            <Group justify="stretch">
              {Object.entries(RC.Executions).map(([key, Execution]) => (
                <Execution key={key} id={id} />
              ))}
            </Group>
          </Section>
        )}
        <RC.Config id={id} />
      </Stack>
    </EntityPage>
  );
}

function ResourceHeader({ type, id }: { type: UsableResource; id: string }) {
  const RC = ResourceComponents[type];
  const resource = RC.useFull(id);
  const links = RC.useResourceLinks(resource);
  const { canWrite } = usePermissions({ type, id });

  const infoEntries = Object.entries(RC.Info);

  return (
    <Stack justify="space-between">
      <Stack gap="md" pb="md" className="bordered-light" bdrs="md">
        <RC.ResourcePageHeader id={id} />
        {infoEntries.length > 0 && (
          <DividedChildren px="md">
            {infoEntries.map(([key, Info]) => (
              <Info key={key} id={id} />
            ))}
          </DividedChildren>
        )}
        {links && links.length > 0 && (
          <Group px="md">
            {links.map((link) => (
              <Group
                key={link}
                renderRoot={(props) => (
                  <Link target="_blank" to={link} {...props} />
                )}
                gap="xs"
              >
                <ICONS.Link size="1rem" />
                <Text
                  className="hover-underline"
                  hiddenFrom="lg"
                  maw={150}
                  truncate
                >
                  {link}
                </Text>
                <Text
                  className="hover-underline"
                  visibleFrom="lg"
                  maw={250}
                  truncate
                >
                  {link}
                </Text>
              </Group>
            ))}
          </Group>
        )}
        <Group px="md" gap="sm">
          {!resource?.tags?.length && (
            <Text c="dimmed" fz="sm">
              Tags:
            </Text>
          )}
          <ResourceTags
            target={{ id, type }}
            disabled={!canWrite}
            click_to_delete
          />
          {canWrite && <AddResourceTags id={id} type={type} />}
        </Group>
      </Stack>
      <ResourceDescription type={type} id={id} />
    </Stack>
  );
}
