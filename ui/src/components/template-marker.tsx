import { UsableResource } from "@/resources";
import { Badge, HoverCard, Text } from "@mantine/core";
import { useTranslation } from "react-i18next";

export const TemplateMarker = ({ type }: { type: UsableResource }) => {
  const { t } = useTranslation(["common", "enums"]);
  return (
    <HoverCard>
      <HoverCard.Target>
        <Badge radius="sm" px="0.3rem" color="gray" c="inherit">
          T
        </Badge>
      </HoverCard.Target>
      <HoverCard.Dropdown>
        <Text>
          {t("common:isTemplate", {
            type: t(`enums:resources.${type}`).toLowerCase(),
          })}
        </Text>
      </HoverCard.Dropdown>
    </HoverCard>
  );
};
