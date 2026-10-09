import { useDockerSelectionState, useRead } from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { Prune } from "@/resources/server/executions";
import DockerBatchExecutions from "./batch-executions";
import { ICONS } from "@/lib/icons";
import { DataTable } from "mogh_ui";
import { containerColumns } from "./container-columns";
import { Section, SectionProps } from "mogh_ui";
import { ShowHideButton } from "mogh_ui";
import { Group } from "@mantine/core";
import { Types } from "komodo_client";
import { SearchInput } from "mogh_ui";

export interface ContainersSectionProps extends SectionProps {
  serverId: string;
  containers: Types.ListContainersResponse;
  show?: boolean;
  setShow?: (show: boolean) => void;
  pruneButton?: boolean;
  forceTall?: boolean;
  _search?: [string, (search: string) => void];
  /** Enables multi select of containers for batch executions. */
  selectable?: boolean;
}

export default function ContainersSection({
  serverId,
  containers,
  show = true,
  setShow,
  pruneButton,
  forceTall,
  _search,
  selectable,
  titleOther,
  ...sectionProps
}: ContainersSectionProps) {
  const selectionState = useDockerSelectionState("Container");
  const allRunning = useRead("ListContainers", {
    server: serverId,
  }).data?.every(
    (container) => container.state === Types.ContainerStateStatusEnum.Running,
  );
  const filtered = _search
    ? filterBySplit(containers, _search[0], (container) => container.name)
    : containers;

  return (
    <Section
      titleOther={titleOther}
      title={!titleOther ? "Containers" : undefined}
      icon={!titleOther ? <ICONS.Container size="1.3rem" /> : undefined}
      {...sectionProps}
    >
      {show && (
        <>
          {(selectable ||
            (pruneButton && !allRunning) ||
            _search ||
            setShow) && (
            <Group justify="space-between">
              <Group>
                {selectable && <DockerBatchExecutions type="Container" />}
                {pruneButton && !allRunning && (
                  <Prune serverId={serverId} type="Containers" />
                )}
              </Group>

              <Group>
                {_search && (
                  <SearchInput value={_search[0]} onSearch={_search[1]} />
                )}
                {setShow && <ShowHideButton show={show} setShow={setShow} />}
              </Group>
            </Group>
          )}

          <DataTable
            mih={forceTall ? "60vh" : undefined}
            tableKey="server-containers"
            data={filtered}
            selectOptions={
              selectable
                ? {
                    selectKey: ({ name }) => `${serverId} ${name}`,
                    state: selectionState,
                  }
                : undefined
            }
            columns={containerColumns({ serverId, clientSorted: true })}
          />
        </>
      )}
    </Section>
  );
}
