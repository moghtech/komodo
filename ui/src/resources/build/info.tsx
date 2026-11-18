import {
  useRead,
  useWrite,
  useLocalDraft,
  useConfigCanWrite,
} from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { ReactNode, useState } from "react";
import { useFullBuild } from ".";
import { Section } from "mogh_ui";
import { Code, Group, Stack, Text } from "@mantine/core";
import { DEFAULT_BUILD_DOCKERFILE_CONTENTS } from "./config";
import UpdateLog from "@/components/update-log";
import { CopyButton } from "mogh_ui";
import { RemoteFileCard, RemoteFileErrorCard } from "../remote-file";
import { MonacoEditor } from "@/components/monaco-editor";
import { builtDockerfileView } from "@/lib/build-info";
import { Types } from "komodo_client";
import LogDuration from "@/components/updates/log-duration";

export default function BuildInfo({
  id,
  titleOther,
}: {
  id: string;
  titleOther: ReactNode;
}) {
  const [edits, setEdits] = useLocalDraft<{ contents: string | undefined }>({
    key: `build-${id}-edits`,
    defaultValue: { contents: undefined },
  });
  const [show, setShow] = useState(true);
  const canWrite = useConfigCanWrite({ type: "Build", id });
  const { mutateAsync, isPending } = useWrite("WriteBuildFileContents", {
    onSuccess: (res) => {
      notifications.show({
        message: res.success
          ? "Contents written."
          : "Failed to write contents.",
        color: res.success ? "green" : "red",
      });
    },
  });

  const build = useFullBuild(id);

  const recentBuilds = useRead("ListUpdates", {
    query: { "target.type": "Build", "target.id": id, operation: "RunBuild" },
  }).data;
  const _lastBuild = recentBuilds?.updates[0];
  const lastBuild = useRead(
    "GetUpdate",
    {
      id: _lastBuild?.id ?? "",
    },
    { enabled: !!_lastBuild },
  ).data;

  const fileOnHost = build?.config?.files_on_host ?? false;
  const gitRepo =
    build?.config?.repo || build?.config?.linked_repo ? true : false;
  const canEdit = canWrite && (fileOnHost || gitRepo);

  const remotePath = build?.info?.remote_path;
  const remoteContents = build?.info?.remote_contents;
  const remoteError = build?.info?.remote_error;
  const builtContents = build?.info?.built_contents;
  const builtView = builtDockerfileView(builtContents, remoteContents);

  return (
    <Section gap="xl" titleOther={titleOther}>
      {/* Errors */}
      {remoteError && remoteError.length > 0 && (
        <RemoteFileErrorCard
          path={remotePath}
          error={remoteError}
          canEdit={canEdit}
          pending={isPending}
          initialize={() => {
            if (build) {
              mutateAsync({
                build: build.name,
                contents: DEFAULT_BUILD_DOCKERFILE_CONTENTS,
              });
            }
          }}
        />
      )}

      {/* Update latest contents */}
      {build && remoteContents && remoteContents.length > 0 && (
        <RemoteFileCard
          label={
            remotePath && (
              <Group ff="monospace">
                <Text c="dimmed">File:</Text>
                {remotePath}
                <CopyButton label="file path" content={remotePath} />
              </Group>
            )
          }
          contents={remoteContents}
          draft={edits.contents}
          setDraft={(contents) => setEdits({ contents })}
          canEdit={canEdit}
          show={show}
          toggleShow={() => setShow((show) => !show)}
          language="dockerfile"
          write={(contents) => mutateAsync({ build: build.name, contents })}
          pending={isPending}
        />
      )}

      {/* The dockerfile of the last successful build */}
      {builtView !== "none" && (
        <Stack className="bordered-light" bdrs="md" p="xl">
          {/* HEADER */}
          <Stack ff="monospace" gap="0">
            <Text fz="md">Built dockerfile:</Text>
            <Text fz="sm" c="dimmed">
              {builtView === "same"
                ? "The last successful build used the file above."
                : "The dockerfile of the last successful build."}
            </Text>
          </Stack>

          {builtView === "shown" && (
            <MonacoEditor
              value={builtContents}
              language="dockerfile"
              readOnly
            />
          )}
        </Stack>
      )}

      {lastBuild && lastBuild.logs.length > 0 && (
        <Code fz="lg" fw="bold" w="fit-content">
          Last Build Logs
        </Code>
      )}
      {lastBuild &&
        lastBuild.logs?.map((log, i) => (
          <Section
            key={i}
            title={log.stage}
            titleFz="h3"
            description={
              <Group c="dimmed" gap="xs">
                <Text>
                  Stage {i + 1} of {lastBuild.logs.length}
                </Text>
                <Text>|</Text>
                <LogDuration
                  log={log}
                  inProgress={lastBuild.status !== Types.UpdateStatus.Complete}
                />
              </Group>
            }
            gap="xs"
            withBorder
          >
            {log.command && (
              <Stack className="bordered-light" bdrs="md" p="md">
                <Text fw="bold">command</Text>
                <Code
                  fz="sm"
                  mah={500}
                  style={{
                    overflowY: "auto",
                  }}
                >
                  {log.command}
                </Code>
              </Stack>
            )}
            {log.stdout && (
              <Stack className="bordered-light" bdrs="md" p="md">
                <Text fw="bold">stdout</Text>
                <UpdateLog log={log.stdout} />
              </Stack>
            )}
            {log.stderr && (
              <Stack className="bordered-light" bdrs="md" p="md">
                <Text fw="bold">stderr</Text>
                <UpdateLog log={log.stderr} />
              </Stack>
            )}
          </Section>
        ))}
    </Section>
  );
}
