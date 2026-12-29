import { deletedResourceName } from "@/lib/deleted-resources";
import { Text, TextProps } from "@mantine/core";
import { useState } from "react";
import { ResourceComponents, UsableResource } from ".";

export interface ResourceNameProps extends TextProps {
  type: UsableResource;
  id: string;
}

export default function ResourceName({
  type,
  id,
  ...props
}: ResourceNameProps) {
  const Components = ResourceComponents[type];
  const current = Components.useListItem(id)?.name;
  // The toast of a delete's Update shows while the lists drop the
  // resource, and read "unknown" once they had: the name shown last
  // stays, and a resource this tab deleted before the toast came up is
  // known from the delete's answer (lib/deleted-resources.ts).
  const [last, setLast] = useState({ id, name: current });
  if (last.id !== id || (current && current !== last.name)) {
    setLast({ id, name: current });
  }
  const name =
    current ??
    (last.id === id ? last.name : undefined) ??
    deletedResourceName(id) ??
    "unknown";
  return <Text {...props}>{name}</Text>;
}
