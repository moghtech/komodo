import TabsView, { ViewTab } from "@/components/tabs-view";
import { buildStateIntention } from "@/lib/color";
import { usePermissions, useRead } from "@/lib/hooks";
import { Types } from "komodo_client";
import { useBuild } from ".";
import BuildConfig from "./config";
import { Section } from "mogh_ui";
import BuildInfo from "./info";
import { ICONS } from "@/lib/icons";
import ResourceTable from "../table";

type BuildTabsView = "Config" | "Info" | "Resources";

export default function BuildTabs({ id }: { id: string }) {
  const info = useBuild(id)?.info;
  const { level, specificInspect } = usePermissions({ type: "Build", id });
  // Core only returns the dockerfile contents with Write or Inspect.
  const infoDisabled =
    level !== Types.PermissionLevel.Write && !specificInspect;

  const deployments = useRead("ListDeployments", {
    query: { specific: { build_ids: [id] } },
    limit: 1,
  }).data;
  // Known once each list is loaded: until then the tab stays usable,
  // so a remembered Resources view isn't swapped for Config meanwhile.
  const deploymentsDisabled = !!deployments && !deployments.length;

  const hasBeenBuilt = !!useRead("ListUpdates", {
    query: { "target.type": "Build", "target.id": id, operation: "RunBuild" },
  }).data?.updates[0];

  const showInfo =
    hasBeenBuilt || info?.files_on_host || !!info?.repo || !!info?.linked_repo;

  const tabs: ViewTab<BuildTabsView>[] = [
    {
      value: "Config",
      icon: ICONS.Config,
      render: (selector) => <BuildConfig id={id} titleOther={selector} />,
    },
    {
      value: "Info",
      icon: ICONS.Info,
      hidden: !showInfo,
      disabled: infoDisabled,
      render: (selector) => <BuildInfo id={id} titleOther={selector} />,
    },
    {
      value: "Resources",
      disabled: deploymentsDisabled,
      icon: ICONS.Deployment,
      render: (selector) => (
        <Section titleOther={selector}>
          <ResourceTable
            type="Deployment"
            specific={{ build_ids: [id] }}
            newProps={{ buildId: id }}
            mt="xs"
          />
        </Section>
      ),
    },
  ];

  return (
    <TabsView
      kind="build"
      tabs={tabs}
      fallback="Config"
      color={buildStateIntention(info?.state)}
    />
  );
}
