import { resourceSyncNoChanges } from "@/lib/utils";
import { useLocalStorage } from "@mantine/hooks";
import { tabsViewKey } from "@/lib/tabs";
import { Types } from "komodo_client";

export type ResourceSyncTabsView = "Config" | "Info" | "Execute" | "Commit";

export function useResourceSyncTabsView(
  sync: Types.ResourceSync | undefined,
  /** The Info view is disabled (no Write or Inspect on the Sync). */
  infoDisabled = false,
) {
  // One remembered view for every Sync page (it was one key per Sync).
  const [_view, setView] = useLocalStorage<ResourceSyncTabsView>({
    key: tabsViewKey("resource-sync"),
    defaultValue: "Config",
  });

  const hideInfo = sync?.config?.files_on_host
    ? false
    : sync?.config?.file_contents
      ? true
      : false;

  const showCommit = sync && !resourceSyncNoChanges(sync);

  const showExecute =
    showCommit ||
    sync?.info?.pending_deploys?.length ||
    sync?.info?.pending_error ||
    sync?.info?.pending_deploy_error;

  const view =
    _view === "Info" && (hideInfo || infoDisabled)
      ? "Config"
      : (_view === "Execute" && !showExecute) ||
          (_view === "Commit" && !showCommit)
        ? (sync?.config?.files_on_host ||
            sync?.config?.repo ||
            sync?.config?.linked_repo) &&
          !infoDisabled
          ? "Info"
          : "Config"
        : _view === "Commit" && !sync?.config?.managed
          ? "Execute"
          : _view;

  return {
    view,
    setView,
    hideInfo,
    showExecute,
    showCommit,
  };
}
