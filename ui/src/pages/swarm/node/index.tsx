import { useParams } from "react-router-dom";
import { swarmNodeStateIntention } from "@/lib/color";
import { useRead, useSetTitle } from "@/lib/hooks";
import { useSwarm } from "@/resources/swarm";
import { ICONS } from "@/lib/icons";
import RemoveSwarmResource from "@/components/swarm/remove";
import ResourceSubPage from "@/resources/sub-page";
import SwarmNodeTabs from "./tabs";
import { PageGuard } from "mogh_ui";
import UpdateSwarmNodes from "@/resources/swarm/docker/nodes/update";

export default function SwarmNode() {
  const { id: swarmId, node: __node } = useParams() as {
    id: string;
    node: string;
  };
  const _node = decodeURIComponent(__node);
  const swarm = useSwarm(swarmId);
  // The list only needs Read on the Swarm, Inspect is for the Inspect tab.
  const {
    data: nodes,
    isPending,
    isError,
  } = useRead("ListSwarmNodes", { swarm: swarmId });
  const node =
    nodes?.find((node) => node.ID === _node || node.Hostname === _node) ??
    // Accept short ids too
    nodes?.find((node) => _node && node.ID?.startsWith(_node));
  const state = node?.State;
  useSetTitle(`${swarm?.name} | Node | ${node?.Hostname ?? "Unknown"}`);

  const intent = swarmNodeStateIntention(state);

  return (
    <PageGuard
      isPending={isPending}
      error={
        isError
          ? "Failed to list swarm nodes."
          : !node
            ? `No swarm node found with given id: ${_node}`
            : undefined
      }
    >
      <ResourceSubPage
        entityTypeName="Swarm Node"
        parentType="Swarm"
        parentId={swarmId}
        name={node?.Hostname}
        icon={ICONS.SwarmNode}
        intent={intent}
        state={state}
        status={node?.Role}
        executions={
          node?.ID && (
            <>
              <UpdateSwarmNodes
                swarm={swarmId}
                nodes={node.Hostname ? [node.Hostname] : []}
              />
              <RemoveSwarmResource
                swarmId={swarmId}
                type="Node"
                resourceId={node.ID}
                resourceName={node.Hostname}
              />
            </>
          )
        }
      >
        {swarm && node?.ID && (
          <SwarmNodeTabs
            swarm={swarm}
            _node={_node}
            nodeId={node.ID}
            intent={intent}
          />
        )}
      </ResourceSubPage>
    </PageGuard>
  );
}
