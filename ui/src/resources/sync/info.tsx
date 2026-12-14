import {
  useRead,
  useWrite,
  useLocalDraft,
  useConfigCanWrite,
} from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { useFullResourceSync } from ".";
import { Section } from "mogh_ui";
import { Group, Text } from "@mantine/core";
import { DividedChildren } from "mogh_ui";
import { RemoteFileCard, RemoteFileErrorCard } from "../remote-file";

export default function ResourceSyncInfo({
  id,
  titleOther,
}: {
  id: string;
  titleOther: ReactNode;
}) {
  const { t } = useTranslation("resources");
  const [edits, setEdits] = useLocalDraft<Record<string, string | undefined>>(
    { key: `sync-${id}-edits-v1`, defaultValue: {} },
  );
  const [show, setShow] = useState<Record<string, boolean | undefined>>({});
  const canWrite = useConfigCanWrite({ type: "ResourceSync", id });
  const enableFancyToml = useRead("GetCoreInfo", {}).data?.enable_fancy_toml;

  const { mutateAsync: writeContents, isPending } = useWrite(
    "WriteSyncFileContents",
    {
      onSuccess: (res) => {
        notifications.show({
          message: res.success
            ? t("contentsWritten")
            : t("failedToWriteContents"),
          color: res.success ? "green" : "red",
        });
      },
    },
  );
  const sync = useFullResourceSync(id);
  
  const filesOnHost = sync?.config?.files_on_host ?? false;
  const gitRepo =
    sync?.config?.repo || sync?.config?.linked_repo ? true : false;
  const canEdit = canWrite && (filesOnHost || gitRepo);

  const latestContents = sync?.info?.remote_contents;
  const latestErrors = sync?.info?.remote_errors;

  // Contents will be default hidden if there is more than 2 file editor to show
  const defaultShowContents = !latestContents || latestContents.length < 3;

  return (
    <Section gap="xl" titleOther={titleOther}>
      {/* Errors */}
      {latestErrors &&
        latestErrors.length > 0 &&
        latestErrors.map((error) => (
          <RemoteFileErrorCard
            key={(error.resource_path ?? "") + "/" + error.path}
            path={error.path}
            error={error.contents}
            canEdit={canEdit}
            pending={isPending}
             initialize={() => {
               if (sync) {
                 writeContents({
                   sync: sync.name,
                   resource_path: error.resource_path ?? "",
                   file_path: error.path,
                   contents: `${t("addResourcesToGetStarted")}\n`,
                 });
               }
             }}
          />
        ))}

      {/* Update latest contents */}
      {sync &&
        latestContents &&
        latestContents.map((content) => {
          const keyPath = content.resource_path + "/" + content.path;
          return (
            // Keyed by file: a list reorder moved a file editor's state
            // (Monaco) to another file.
            <RemoteFileCard
              key={keyPath}
               label={
                 <DividedChildren ff="monospace">
                   {content.resource_path && (
                     <Group gap="xs">
                       <Text c="dimmed">{t("folder")}</Text>
                       {content.resource_path}
                     </Group>
                   )}
                   <Group gap="xs">
                     <Text c="dimmed">{t("file")}</Text>
                     {content.path}
                   </Group>
                 </DividedChildren>
               }
              contents={content.contents}
              draft={edits[keyPath]}
              setDraft={(contents) =>
                setEdits((edits) => ({ ...edits, [keyPath]: contents }))
              }
              canEdit={canEdit}
              show={show[keyPath] ?? defaultShowContents}
              toggleShow={() =>
                setShow((show) => ({
                  ...show,
                  [keyPath]: !(show[keyPath] ?? defaultShowContents),
                }))
              }
              language="fancy_toml"
              enableFancyToml={enableFancyToml}
              filename={content.path}
              write={(contents) =>
                writeContents({
                  sync: sync.name,
                  resource_path: content.resource_path ?? "",
                  file_path: content.path,
                  contents,
                })
              }
              pending={isPending}
            />
          );
        })}
    </Section>
  );
}
