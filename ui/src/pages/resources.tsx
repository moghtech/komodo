import { useResourceParamType, useSetTitle } from "@/lib/hooks";
import { ResourceComponents, UsableResource } from "@/resources";
import { Page } from "mogh_ui";
import ResourceNotFound from "@/resources/not-found";
import ResourceTable from "@/resources/table";

export default function Resources({ _type }: { _type?: UsableResource }) {
  const __type = useResourceParamType();
  const type = _type ? _type : __type;

  const name = type === "ResourceSync" ? "Resource Sync" : type;
  useSetTitle(type ? name + "s" : "Not Found");

  // A first segment naming no resource type (eg. /settings).
  if (!type) {
    return <ResourceNotFound type={undefined} />;
  }

  const RC = ResourceComponents[type];

  return (
    <Page title={`${name}s`} icon={RC.Icon} description={<RC.Description />}>
      <ResourceTable
        type={type}
        showTagsQuery
        showTemplateQuery
        showAvailableUpdatesQuery
      />
    </Page>
  );
}
