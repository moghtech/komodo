import DockerResourceLink from "@/components/docker/link";
import TargetTerminal from "@/components/terminal/target";
import { useSetTitle } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { useDeployment } from "@/resources/deployment";
import { useServer } from "@/resources/server";
import { useStack } from "@/resources/stack";
import { Page } from "mogh_ui";
import { Group, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { ReactNode, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useParams } from "react-router-dom";
import ResourceLink from "@/resources/link";
import DeleteTerminal from "./terminals/delete";

type WithTerminal = "servers" | "deployments" | "stacks" | string;

export default function Terminal() {
  const { t } = useTranslation("resources");
  const { type, id, terminal, container, service } = useParams() as {
    type: WithTerminal;
    id: string;
    terminal: string;
    container: string | undefined;
    service: string | undefined;
  };
  switch (type) {
    case "servers":
      if (container) {
        return (
          <ContainerTerminalPage
            id={id}
            container={container}
            terminal={terminal}
          />
        );
      } else {
        return <ServerTerminalPage id={id} terminal={terminal} />;
      }

    case "stacks":
      return service ? (
        <StackServiceTerminalPage
          id={id}
          service={service}
          terminal={terminal}
        />
      ) : (
        <Text>{t("missingServiceInUrl")}</Text>
      );

    case "deployments":
      return <DeploymentTerminalPage id={id} terminal={terminal} />;

    default:
      return <Text>{t("noTerminalsOfType")}</Text>;
  }
}

function ServerTerminalPage({
  id,
  terminal,
}: {
  id: string;
  terminal: string;
}) {
  const { t } = useTranslation("resources");
  const server = useServer(id);
  useSetTitle(`${server?.name} | ${t("terminal")} | ${terminal}`);
  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Server",
      params: { server: id },
    }),
    [id],
  );
  return (
    <TerminalLayout
      terminal={terminal}
      target={target}
      Link={<ResourceLink type="Server" id={id} />}
    />
  );
}

function ContainerTerminalPage({
  id,
  container,
  terminal,
}: {
  id: string;
  container: string;
  terminal: string;
}) {
  const { t } = useTranslation("resources");
  const server = useServer(id);
  useSetTitle(`${server?.name} | ${container} ${t("terminal")} | ${terminal}`);
  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Container",
      params: { server: id, container },
    }),
    [id, container],
  );
  return (
    <TerminalLayout
      terminal={terminal}
      target={target}
      Link={
        <DockerResourceLink type="Container" serverId={id} name={container} />
      }
    />
  );
}

function StackServiceTerminalPage({
  id,
  service,
  terminal,
}: {
  id: string;
  service: string;
  terminal: string;
}) {
  const { t } = useTranslation("resources");
  const stack = useStack(id);
  useSetTitle(`${stack?.name} | ${service} ${t("terminal")} | ${terminal}`);
  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Stack",
      params: { stack: id, service },
    }),
    [id, service],
  );
  return (
    <TerminalLayout
      terminal={terminal}
      target={target}
      Link={
        <Group>
          <ResourceLink type="Stack" id={target.params.stack} />
          {/* {target.params.service && (
            <StackServiceLink
              id={target.params.stack}
              service={target.params.service}
            />
          )} */}
        </Group>
      }
    />
  );
}

function DeploymentTerminalPage({
  id,
  terminal,
}: {
  id: string;
  terminal: string;
}) {
  const { t } = useTranslation("resources");
  const deployment = useDeployment(id);
  useSetTitle(`${deployment?.name} | ${t("terminal")} | ${terminal}`);
  const target: Types.TerminalTarget = useMemo(
    () => ({
      type: "Deployment",
      params: { deployment: id },
    }),
    [id],
  );
  return (
    <TerminalLayout
      terminal={terminal}
      target={target}
      Link={<ResourceLink type="Deployment" id={id} />}
    />
  );
}

function TerminalLayout({
  terminal,
  target,
  Link,
}: {
  terminal: string;
  target: Types.TerminalTarget;
  Link: ReactNode;
}) {
  const { t } = useTranslation("resources");
  return (
    <Page
      title={terminal}
      icon={ICONS.Terminal}
      customDescription={
        <>
          <Text>{t("terminal")}</Text>|{Link}|
          <DeleteTerminal
            terminal={terminal}
            target={target}
            size="xs"
            navTo="/terminals"
          />
        </>
      }
    >
      <TargetTerminal terminal={terminal} target={target} selected _reconnect />
    </Page>
  );
}
