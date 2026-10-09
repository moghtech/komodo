import TabsView, { ViewTab } from "@/components/tabs-view";
import { useRepo } from ".";
import { ICONS } from "@/lib/icons";
import { repoStateIntention } from "@/lib/color";
import RepoConfig from "./config";
import { useRead } from "@/lib/hooks";
import RepoLinkedResourcesSection from "./resources";

type RepoTabsView = "Config" | "Resources";

export default function RepoTabs({ id }: { id: string }) {
  const info = useRepo(id)?.info;
  const stacks = useRead("ListStacks", {
    query: { specific: { linked_repos: [id] } },
    limit: 1,
  }).data;
  const builds = useRead("ListBuilds", {
    query: { specific: { linked_repos: [id] } },
    limit: 1,
  }).data;
  const syncs = useRead("ListResourceSyncs", {
    query: { specific: { linked_repos: [id] } },
    limit: 1,
  }).data;
  // Known once each list is loaded: until then the tab stays usable,
  // so a remembered Resources view isn't swapped for Config meanwhile.
  const noResources =
    !!stacks &&
    !!builds &&
    !!syncs &&
    !stacks.length &&
    !builds.length &&
    !syncs.length;

  const tabs: ViewTab<RepoTabsView>[] = [
    {
      value: "Config",
      icon: ICONS.Config,
      render: (selector) => <RepoConfig id={id} titleOther={selector} />,
    },
    {
      value: "Resources",
      icon: ICONS.Resources,
      disabled: noResources,
      render: (selector) => (
        <RepoLinkedResourcesSection repoId={id} titleOther={selector} />
      ),
    },
  ];

  return (
    <TabsView
      kind="repo"
      tabs={tabs}
      fallback="Config"
      color={repoStateIntention(info?.state)}
    />
  );
}
