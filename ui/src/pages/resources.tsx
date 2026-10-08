import { useResourceParamType, useSetTitle } from "@/lib/hooks";
import { ResourceComponents, UsableResource } from "@/resources";
import { Page } from "mogh_ui";
import ResourceNotFound from "@/resources/not-found";
import ResourceTable from "@/resources/table";

export default function Resources({ _type }: { _type?: UsableResource }) {
  const __type = useResourceParamType()!;
  const type = _type ? _type : __type;

  const name = type === "ResourceSync" ? "Resource Sync" : type;
  useSetTitle(name + "s");

  const RC = ResourceComponents[type];

  if (!RC) {
    return <ResourceNotFound type={type} />;
  }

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
