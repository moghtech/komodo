import { useExecute, useListItem, usePermissions, useRead } from "@/lib/hooks";
import { ReactNode } from "react";
import { Trans, useTranslation } from "react-i18next";
import { useFullResourceSync } from ".";
import { useResourceSyncTabsView } from "./hooks";
import { Section } from "mogh_ui";
import { Code, Group, Stack, Text } from "@mantine/core";
import { sanitizeOnlySpan } from "@/lib/log-html";
import { Types } from "komodo_client";
import { DividedChildren } from "mogh_ui";
import ResourceLink from "@/resources/link";
import { UsableResource } from "@/resources";
import { ConfirmButton, ConfirmModal } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import { SquarePlay } from "lucide-react";
import { MonacoDiffEditor } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import { diffTypeIntention } from "@/lib/color";

export default function ResourceSyncPending({
  id,
  titleOther,
}: {
  id: string;
  titleOther: ReactNode;
}) {
  const { t } = useTranslation(["common", "resources", "enums"]);
  const syncing = useRead("GetResourceSyncActionState", { sync: id }).data
    ?.syncing;
  const sync = useFullResourceSync(id);
  const { view } = useResourceSyncTabsView(sync);
  const { canExecute } = usePermissions({ type: "ResourceSync", id });
  const {
    mutate: runSync,
    mutateAsync: runSyncAsync,
    isPending,
  } = useExecute("RunSync");
  const enableFancyToml = useRead("GetCoreInfo", {}).data?.enable_fancy_toml;
  const loading = isPending || syncing;

  return (
    <Section titleOther={titleOther} mih={500}>
      {/* INFO ON EXECUTE / COMMIT MODE */}
      <Group>
        <Text c="dimmed">
          {t("resources:syncModeLabel", {
            view: t(`resources:${view === "Execute" ? "execute" : "commit"}`),
          })}
        </Text>
        {view === "Execute" && (
          <Text>
            <Trans
              t={t}
              i18nKey="resources:executeModeHint"
              components={{ b: <b /> }}
            />
          </Text>
        )}
        {view === "Commit" && (
          <Text>
            <Trans
              t={t}
              i18nKey="resources:commitModeHint"
              components={{ b: <b /> }}
            />
          </Text>
        )}
      </Group>

      {/* PENDING ERROR */}
      {!!sync?.info?.pending_error && (
        <Stack className="bordered-light" bdrs="md" p="xl">
          <Text c="red" ff="monospace">
            {t("resources:error")}
          </Text>
          <Code
            component="pre"
            fz="sm"
            mah={500}
            dangerouslySetInnerHTML={{
              __html: sanitizeOnlySpan(sync.info.pending_error),
            }}
            style={{ overflowY: "auto" }}
          />
        </Stack>
      )}

      {/* PENDING DEPLOY ERROR */}
      {view === "Execute" && !!sync?.info?.pending_deploy_error && (
        <Stack className="bordered-light" bdrs="md" p="xl">
          <Text c="red" ff="monospace">
            {t("resources:deployError")}
          </Text>
          <Code
            component="pre"
            fz="sm"
            mah={500}
            dangerouslySetInnerHTML={{
              __html: sanitizeOnlySpan(sync.info.pending_deploy_error),
            }}
            style={{ overflowY: "auto" }}
          />
        </Stack>
      )}

      {/* PENDING DEPLOYS */}
      {view === "Execute" && !!sync?.info?.pending_deploys?.length && (
        <Stack className="bordered-light" bdrs="md" p="xl">
          <Text c="yellow" ff="monospace">
            {t("resources:deployResources", {
              count: sync.info.pending_deploys.length,
            })}
          </Text>
          {sync.info.pending_deploys.map(
            ({ target: { type, id }, reason, after }) => (
              <Group
                key={type + id}
                className="bordered-light"
                bdrs="sm"
                px="md"
                py="xs"
              >
                <ResourceLink type={type as UsableResource} id={id} useName />
                <Code
                  component="pre"
                  fz="sm"
                  mah={500}
                  dangerouslySetInnerHTML={{
                    __html:
                      '<span style="color: var(--mantine-color-dimmed)">' +
                      t("resources:reason") +
                      "</span> " +
                      sanitizeOnlySpan(reason),
                  }}
                  style={{ overflowY: "auto" }}
                />
                {after.length > 0 && (
                  <Group gap="xs">
                    <Text c="dimmed">{t("resources:after")}</Text>
                    {after.map(({ type, id }) => (
                      <ResourceLink
                        key={type + id}
                        type={type as UsableResource}
                        id={id}
                        useName
                      />
                    ))}
                  </Group>
                )}
              </Group>
            ),
          )}
        </Stack>
      )}

      {/* PENDING RESOURCE UPDATES */}
      {sync?.info?.resource_updates?.map((update) => {
        return (
          <Stack
            key={update.target.type + update.target.id}
            className="bordered-light"
            bdrs="md"
            p="xl"
          >
            {/* HEADER */}
            <Group justify="space-between">
              <DividedChildren>
                <Text
                  ff="monospace"
                  c={diffTypeIntention(update.data.type, view === "Commit")}
                >
                  {t(
                    `resources:${
                      DIFF_TYPE_KEYS[
                        view === "Commit"
                          ? reversePendingType(update.data.type)
                          : update.data.type
                      ]
                    }`,
                  )}{" "}
                  {t(
                    `enums:resources.${update.target.type as UsableResource}`,
                  )}
                </Text>
                {update.data.type === "Create" ? (
                  <Text>{update.data.data.name}</Text>
                ) : (
                  <ResourceLink
                    type={update.target.type as UsableResource}
                    id={update.target.id}
                  />
                )}
              </DividedChildren>
              {canExecute &&
                view === "Execute" &&
                update.data.type === "Delete" && (
                  <ExecuteDeleteChange
                    type={update.target.type as UsableResource}
                    id={update.target.id}
                    onConfirm={() =>
                      runSyncAsync({
                        sync: id,
                        resource_type: update.target.type,
                        resources: [update.target.id],
                      })
                    }
                    loading={loading}
                  />
                )}
              {canExecute &&
                view === "Execute" &&
                update.data.type !== "Delete" && (
                  <ConfirmButton
                    icon={<SquarePlay className="w-4 h-4" />}
                    onClick={() =>
                      runSync({
                        sync: id,
                        resource_type: update.target.type,
                        resources: [
                          update.data.type === "Create"
                            ? update.data.data.name!
                            : update.target.id,
                        ],
                      })
                    }
                    loading={loading}
                  >
                    {t("resources:executeChange")}
                  </ConfirmButton>
                )}
            </Group>

            {/* CONTENT */}
            {update.data.type === "Create" && (
              <MonacoEditor
                value={update.data.data.proposed}
                language="fancy_toml"
                enableFancyToml={enableFancyToml}
                readOnly
              />
            )}
            {update.data.type === "Update" && (
              <>
                {view === "Execute" && (
                  <MonacoDiffEditor
                    original={update.data.data.current}
                    modified={update.data.data.proposed}
                    language="fancy_toml"
                    enableFancyToml={enableFancyToml}
                    readOnly
                  />
                )}
                {view === "Commit" && (
                  <MonacoDiffEditor
                    original={update.data.data.proposed}
                    modified={update.data.data.current}
                    language="fancy_toml"
                    enableFancyToml={enableFancyToml}
                    readOnly
                  />
                )}
              </>
            )}
            {update.data.type === "Delete" && (
              <MonacoEditor
                value={update.data.data.current}
                language="fancy_toml"
                enableFancyToml={enableFancyToml}
                readOnly
              />
            )}
          </Stack>
        );
      })}

      {/* PENDING VARIABLE UPDATES */}
      {sync?.info?.variable_updates?.map((data, i) => {
        return (
          <Stack key={i} className="bordered-light" bdrs="md" p="xl">
            <Text
              ff="monospace"
              c={diffTypeIntention(data.type, view === "Commit")}
            >
              {t(
                `resources:${
                  DIFF_TYPE_KEYS[
                    view === "Commit" ? reversePendingType(data.type) : data.type
                  ]
                }`,
              )}{" "}
              {t("resources:variable")}
            </Text>
            {data.type === "Create" && (
              <MonacoEditor
                value={data.data.proposed}
                language="fancy_toml"
                enableFancyToml={enableFancyToml}
                readOnly
              />
            )}
            {data.type === "Update" && (
              <>
                {view === "Execute" && (
                  <MonacoDiffEditor
                    original={data.data.current}
                    modified={data.data.proposed}
                    language="fancy_toml"
                    enableFancyToml={enableFancyToml}
                    readOnly
                  />
                )}
                {view === "Commit" && (
                  <MonacoDiffEditor
                    original={data.data.proposed}
                    modified={data.data.current}
                    language="fancy_toml"
                    enableFancyToml={enableFancyToml}
                    readOnly
                  />
                )}
              </>
            )}
            {data.type === "Delete" && (
              <MonacoEditor
                value={data.data.current}
                language="fancy_toml"
                enableFancyToml={enableFancyToml}
                readOnly
              />
            )}
          </Stack>
        );
      })}

      {/* PENDING USER GROUP UPDATES */}
      {sync?.info?.user_group_updates?.map((data, i) => {
        return (
          <Stack key={i} className="bordered-light" bdrs="md" p="xl">
            <Text
              ff="monospace"
              c={diffTypeIntention(data.type, view === "Commit")}
            >
              {t(
                `resources:${
                  DIFF_TYPE_KEYS[
                    view === "Commit" ? reversePendingType(data.type) : data.type
                  ]
                }`,
              )}{" "}
              {t("resources:userGroup")}
            </Text>
            {data.type === "Create" && (
              <MonacoEditor
                value={data.data.proposed}
                language="fancy_toml"
                enableFancyToml={enableFancyToml}
                readOnly
              />
            )}
            {data.type === "Update" && (
              <>
                {view === "Execute" && (
                  <MonacoDiffEditor
                    original={data.data.current}
                    modified={data.data.proposed}
                    language="fancy_toml"
                    enableFancyToml={enableFancyToml}
                    readOnly
                  />
                )}
                {view === "Commit" && (
                  <MonacoDiffEditor
                    original={data.data.proposed}
                    modified={data.data.current}
                    language="fancy_toml"
                    enableFancyToml={enableFancyToml}
                    readOnly
                  />
                )}
              </>
            )}
            {data.type === "Delete" && (
              <MonacoEditor
                value={data.data.current}
                language="fancy_toml"
                enableFancyToml={enableFancyToml}
                readOnly
              />
            )}
          </Stack>
        );
      })}
    </Section>
  );
}

const DIFF_TYPE_KEYS = {
  Create: "diffCreate",
  Update: "diffUpdate",
  Delete: "diffDelete",
  Remove: "diffRemove",
  Add: "diffAdd",
} as const;

function reversePendingType(type: Types.ResourceDiff["data"]["type"]) {
  switch (type) {
    case "Create":
      return "Remove";
    case "Update":
      return "Update";
    case "Delete":
      return "Add";
  }
}

/**
 * Executing a pending Delete takes the resource down (a Stack /
 * Deployment first destroys its containers): it is confirmed by typing
 * the resource's name, like deleting it from its page, not by the two
 * clicks of the other changes.
 */
function ExecuteDeleteChange({
  type,
  id,
  onConfirm,
  loading,
}: {
  type: UsableResource;
  id: string;
  onConfirm: () => Promise<unknown>;
  loading: boolean | undefined;
}) {
  const name = useListItem(type, id)?.name;
  const { t } = useTranslation(["common", "resources", "enums"]);
  if (!name) return null;
  return (
    <ConfirmModal
      title={
        <Trans
          t={t}
          i18nKey="resources:confirmDeleteType"
          values={{
            type: t(`enums:resources.${type}`),
            name,
          }}
          components={{ b: <b /> }}
        />
      }
      confirmButtonContent={t("resources:executeDelete")}
      icon={<ICONS.Delete size="1rem" />}
      confirmText={name}
      onConfirm={onConfirm}
      loading={loading}
      targetProps={{ color: "red", variant: "filled" }}
      confirmProps={{ variant: "filled", color: "red" }}
    >
      {t("resources:executeDelete")}
    </ConfirmModal>
  );
}
