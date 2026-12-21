import { useWrite, useLocalDraft, useConfigCanWrite } from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { ReactNode, useState } from "react";
import { DEFAULT_STACK_FILE_CONTENTS, useFullStack, useStack } from ".";
import { Types } from "komodo_client";
import { Section } from "mogh_ui";
import { Group, Stack, Text } from "@mantine/core";
import { CopyButton } from "mogh_ui";
import { languageFromPath } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import { RemoteFileCard, RemoteFileErrorCard } from "../remote-file";

export default function StackInfo({
  id,
  titleOther,
}: {
  id: string;
  titleOther: ReactNode;
}) {
  const [edits, setEdits] = useLocalDraft<Record<string, string | undefined>>(
    { key: `stack-${id}-edits`, defaultValue: {} },
  );
  const [show, setShow] = useState<Record<string, boolean | undefined>>({});
  const canWrite = useConfigCanWrite({ type: "Stack", id });

  const { mutateAsync, isPending } = useWrite("WriteStackFileContents", {
    onSuccess: (res) => {
      notifications.show({
        message: res.success
          ? "Contents written."
          : "Failed to write contents.",
        color: res.success ? "green" : "red",
      });
    },
  });

  const notDown = useStack(id)?.info.state !== Types.StackState.Down;
  const stack = useFullStack(id);

  const filesOnHost = stack?.config?.files_on_host ?? false;
  const gitRepo = !!(stack?.config?.repo || stack?.config?.linked_repo);
  const canEdit = canWrite && (filesOnHost || gitRepo);

  const latestContents = stack?.info?.remote_contents;
  const latestErrors = stack?.info?.remote_errors;

  // Contents will be default hidden if there is more than 2 file editor to show
  const defaultShowContents = !latestContents || latestContents.length < 3;

  return (
    <Section titleOther={titleOther}>
      {/* Errors */}
      {latestErrors &&
        latestErrors.length > 0 &&
        latestErrors.map((error) => (
          <RemoteFileErrorCard
            key={error.path}
            path={error.path}
            error={error.contents}
            canEdit={canEdit}
            pending={isPending}
            initialize={() => {
              if (stack) {
                mutateAsync({
                  stack: stack.name,
                  file_path: error.path,
                  contents: DEFAULT_STACK_FILE_CONTENTS,
                });
              }
            }}
          />
        ))}

      {/* Update latest contents */}
      {stack &&
        latestContents &&
        latestContents.map((content) => (
          <RemoteFileCard
            key={content.path}
            label={
              <Group ff="monospace">
                <Text c="dimmed">File:</Text>
                {content.path}
                <CopyButton label="file path" content={content.path} />
              </Group>
            }
            contents={content.contents}
            draft={edits[content.path]}
            setDraft={(contents) =>
              setEdits((edits) => ({ ...edits, [content.path]: contents }))
            }
            canEdit={canEdit}
            show={show[content.path] ?? defaultShowContents}
            toggleShow={() =>
              setShow((show) => ({
                ...show,
                [content.path]: !(show[content.path] ?? defaultShowContents),
              }))
            }
            // Compose files: yaml unless the name says otherwise.
            language={languageFromPath(content.path) ?? "yaml"}
            filename={`stack-${id}-source-${encodeURIComponent(content.path)}`}
            write={(contents) =>
              mutateAsync({
                stack: stack.name,
                file_path: content.path,
                contents,
              })
            }
            pending={isPending}
          />
        ))}
      {stack?.info?.deployed_config && notDown && (
        <Stack className="bordered-light" bdrs="md" p="xl">
          {/* HEADER */}
          <Stack ff="monospace" gap="0">
            <Text fz="md">Deployed config:</Text>
            <Text fz="sm" c="dimmed">
              Output of '<code>docker compose config</code>' when Stack was last
              deployed.
            </Text>
          </Stack>

          <MonacoEditor
            value={stack.info.deployed_config}
            language="yaml"
            readOnly
          />
        </Stack>
      )}
    </Section>
  );
}
