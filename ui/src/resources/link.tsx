import { usableResourcePath } from "@/lib/utils";
import { ResourceComponents, UsableResource, isResourceType } from ".";
import { Group, GroupProps, Text, TextProps } from "@mantine/core";
import { Link } from "react-router-dom";
import { TemplateMarker } from "@/components/template-marker";
import { ICONS } from "@/lib/icons";
import { Types } from "komodo_client";
import { useTranslation } from "react-i18next";

export interface ResourceLinkProps extends TextProps {
  /**
   * Any target type: System (eg. an alert / update target) shows as
   * plain "System", another type that is no resource as nothing.
   */
  type: Types.ResourceTarget["type"];
  id: string;
  onClick?: () => void;
  noColor?: boolean;
  groupProps?: GroupProps;
  iconSize?: string | number;
  /** The id field expects the resource name */
  useName?: boolean;
}

export default function ResourceLink(props: ResourceLinkProps) {
  // The components are looked up by type, and the lookup of a type
  // that is no resource crashed the whole page while rendering (the
  // Alerts page once a System alert was listed).
  if (isResourceType(props.type)) {
    return <UsableResourceLink {...props} type={props.type} />;
  }
  return props.type === "System" ? <SystemTarget /> : null;
}

/** A System target (not a resource, so no link), as the tables show it. */
export function SystemTarget({ label }: { label?: string }) {
  const { t } = useTranslation("common");
  return (
    <Group gap="xs" wrap="nowrap">
      <ICONS.System size="1rem" />
      <Text style={{ textWrap: "nowrap" }}>{label ?? t("system")}</Text>
    </Group>
  );
}

function UsableResourceLink({
  type,
  id,
  onClick,
  noColor,
  groupProps,
  iconSize,
  useName,
  ...textProps
}: ResourceLinkProps & { type: UsableResource }) {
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
