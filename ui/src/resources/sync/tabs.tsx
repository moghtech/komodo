import { useMemo } from "react";
import { useFullResourceSync, useResourceSync } from ".";
import { ResourceSyncTabsView, useResourceSyncTabsView } from "./hooks";
import { MobileFriendlyTabsSelector, TabNoContent } from "mogh_ui";
import { Tabs } from "@mantine/core";
import ResourceSyncConfig from "./config";
import { resourceSyncStateIntention } from "@/lib/color";
import ResourceSyncInfo from "./info";
import ResourceSyncPending from "./pending";
import { usePermissions } from "@/lib/hooks";
import { Types } from "komodo_client";

export default function ResourceSyncTabs({ id }: { id: string }) {
  const info = useResourceSync(id)?.info;
  const sync = useFullResourceSync(id);
  const { level, specificInspect } = usePermissions({
    type: "ResourceSync",
    id,
  });
  // Core only returns the sync files with Write or Inspect on the Sync.
  const infoDisabled =
    level !== Types.PermissionLevel.Write && !specificInspect;
  const { view, setView, hideInfo, showExecute, showCommit } =
    useResourceSyncTabsView(sync, infoDisabled);

  const tabsNoContent = useMemo<TabNoContent[]>(
    () => [
      {
        value: "Config",
      },
      {
        value: "Info",
        hidden: hideInfo,
        disabled: infoDisabled,
      },
      {
        value: "Execute",
        disabled: !showExecute,
      },
      {
        value: "Commit",
        hidden: !sync?.config?.managed,
        disabled: !showCommit,
      },
    ],
    [hideInfo, infoDisabled, sync?.config?.managed, showExecute, showCommit],
  );

  const Selector = (
    <MobileFriendlyTabsSelector
      tabs={tabsNoContent}
      value={view}
      onValueChange={(value) => setView(value as ResourceSyncTabsView)}
    />
  );

  let View = Selector;
  switch (view) {
    case "Config":
      View = <ResourceSyncConfig id={id} titleOther={Selector} />;
      break;
    case "Info":
      View = <ResourceSyncInfo id={id} titleOther={Selector} />;
      break;
    case "Execute":
      View = <ResourceSyncPending id={id} titleOther={Selector} />;
      break;
    case "Commit":
      View = <ResourceSyncPending id={id} titleOther={Selector} />;
      break;
  }

  return (
    <Tabs color={resourceSyncStateIntention(info?.state)} value={view}>
      {View}
    </Tabs>
  );
}
