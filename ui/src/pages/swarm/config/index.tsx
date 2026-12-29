import { useRead, useSetTitle } from "@/lib/hooks";
import { useSwarm } from "@/resources/swarm";
import { ICONS } from "@/lib/icons";
import { Badge } from "@mantine/core";
import { useParams } from "react-router-dom";
import RemoveSwarmResource from "@/components/swarm/remove";
import ResourceSubPage from "@/resources/sub-page";
import SwarmConfigTabs from "./tabs";
import { PageGuard } from "mogh_ui";

export default function SwarmConfig() {
  const { id: swarmId, config: __config } = useParams() as {
    id: string;
    config: string;
  };
  // React Router decodes params: decoding again threw on a "%".
  const _config = __config;
  const swarm = useSwarm(swarmId);
  // The list only needs Read on the Swarm, Inspect is for the
  // tabs showing the config's data.
  const {
    data: configs,
    isPending,
    isError,
  } = useRead("ListSwarmConfigs", { swarm: swarmId });
  const config = configs?.find(
    (config) => config.ID === _config || config.Name === _config,
  );
  const inUse = config?.InUse;
  useSetTitle(`${swarm?.name} | Config | ${config?.Name ?? "Unknown"}`);

  const intent = inUse ? "Good" : "Critical";

  return (
    <PageGuard
      isPending={isPending}
      error={
        isError
          ? "Failed to list swarm configs."
          : !config
            ? `No swarm config found with given name: ${_config}`
            : undefined
      }
    >
      <ResourceSubPage
        entityTypeName="Swarm Config"
        parentType="Swarm"
        parentId={swarmId}
        name={config?.Name}
        icon={ICONS.SwarmConfig}
        intent={intent}
        state={
          !inUse && (
            <Badge variant="filled" color="red">
              Unused
            </Badge>
          )
        }
        executions={
          config?.ID && (
            <RemoveSwarmResource
              swarmId={swarmId}
              type="Config"
              resourceId={config.ID}
              resourceName={config.Name}
              disabled={inUse}
            />
          )
        }
      >
        {swarm && (
          <SwarmConfigTabs swarm={swarm} config={_config} intent={intent} />
        )}
      </ResourceSubPage>
    </PageGuard>
  );
}
