import { Badge, BadgeProps, Loader } from "@mantine/core";
import { Types } from "komodo_client";
import { ReactNode } from "react";

export interface TagProps extends BadgeProps {
  tag: Types.Tag | undefined;
  /**
   * Whether the tags are still loading. A tag not found once they
   * loaded (eg. deleted) shows "Unknown", not a spinner forever.
   */
  loading?: boolean;
  icon?: ReactNode;
  onClick?: () => void;
}

export default function Tag({
  tag,
  loading,
  icon,
  onClick,
  py = "0.3rem",
  ...badgeProps
}: TagProps) {
  return (
    <Badge
      variant="filled"
      color={tag?.color ? `Tag${tag.color}.7` : "TagSlate.7"}
      onClick={onClick}
      style={{ cursor: onClick ? "pointer" : undefined }}
      rightSection={icon}
      className="text-ellipsis"
      w="fit-content"
      h="fit-content"
      bdrs="sm"
      py={py}
      tt="none"
      fz={{ base: "xs", lg: "sm" }}
      styles={{
        label: { minWidth: "fit-content", minHeight: "fit-content" },
      }}
      {...badgeProps}
    >
      {tag?.name ?? (loading ? <Loader size="0.6rem" /> : "Unknown")}
    </Badge>
  );
}
