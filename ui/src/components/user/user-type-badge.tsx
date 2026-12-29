import { ICONS } from "@/lib/icons";
import { Badge, BadgeProps } from "@mantine/core";
import { Types } from "komodo_client";
import { LoginProviderIcon, useLoginOptions } from "mogh_ui";

export interface UserTypeBadgeProps extends BadgeProps {
  config: Types.UserConfig | undefined;
}

/**
 * The type of user. Users from a login provider show the provider
 * they signed up with, workload identity users are called out.
 */
export default function UserTypeBadge({
  config,
  ...badgeProps
}: UserTypeBadgeProps) {
  const providers = useLoginOptions().data?.providers;

  if (!config) return null;

  switch (config.type) {
    case "External": {
      const provider = providers?.find(
        (provider) => provider.id === config.data.provider_id,
      );
      return (
        <Badge
          leftSection={
            provider && <LoginProviderIcon kind={provider.kind} size="0.8rem" />
          }
          title={
            provider
              ? `Signed up with ${provider.name}`
              : config.data.provider_id
                ? `Signed up with login provider '${config.data.provider_id}'`
                : "Signed up with a login provider which is no longer linked"
          }
          {...badgeProps}
        >
          {provider?.name ?? "External"}
        </Badge>
      );
    }
    case "Workload":
      return (
        <Badge
          color="grape.9"
          leftSection={<ICONS.Workload size="0.8rem" />}
          title="Workload identity: defined by a trusted issuer rule"
          {...badgeProps}
        >
          Workload
        </Badge>
      );
    default:
      return <Badge {...badgeProps}>{config.type}</Badge>;
  }
}
