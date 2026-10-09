import { usableResourcePath } from "@/lib/utils";
import { ResourceComponents, UsableResource } from ".";
import { Group, GroupProps, Text, TextProps } from "@mantine/core";
import { Link } from "react-router-dom";
import { TemplateMarker } from "@/components/template-marker";

export interface ResourceLinkProps extends TextProps {
  type: UsableResource;
  id: string;
  onClick?: () => void;
  noColor?: boolean;
  groupProps?: GroupProps;
  iconSize?: string | number;
  /** The id field expects the resource name */
  useName?: boolean;
}

export default function ResourceLink({
  type,
  id,
  onClick,
  noColor,
  groupProps,
  iconSize,
  useName,
  ...textProps
}: ResourceLinkProps) {
  const RC = ResourceComponents[type];
  const resource = RC.useListItem(id, useName);
  // The resource page shows its resource by id: link to the id also
  // when given the name (a name in the url showed "Not Found"; the page
  // now redirects one, see pages/resource.tsx).
  const to = `/${usableResourcePath(type)}/${useName ? (resource?.id ?? id) : id}`;
  return (
    <Group
      title={`${type} - ${resource?.name}`}
      renderRoot={(props) => <Link to={to} {...props} />}
      onClick={(e) => {
        e.stopPropagation();
        onClick?.();
      }}
      wrap="nowrap"
      gap="xs"
      {...groupProps}
    >
      <RC.Icon
        id={useName ? resource?.id : id}
        noColor={noColor}
        size={iconSize}
      />
      <Text
        className="hover-underline"
        style={{ textWrap: "nowrap" }}
        fz={{ base: "sm", lg: "md" }}
        {...textProps}
      >
        {resource?.name ?? "Unknown"}
      </Text>
      {resource?.template && <TemplateMarker type={type} />}
    </Group>
  );
}
