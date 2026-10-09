import { useRead } from "@/lib/hooks";
import {
  SearchPicker,
  filterBySplit,
  hexColorByIntention,
  pickerTargetProps,
  usePickFirst,
  useSearchCombobox,
} from "mogh_ui";
import {
  Button,
  ButtonProps,
  Combobox,
  ComboboxProps,
  Group,
  Text,
} from "@mantine/core";
import { Types } from "komodo_client";
import { DOCKER_LINK_ICONS } from "./docker/link";
import { ICONS } from "@/lib/icons";
import { containerStateIntention, swarmStateIntention } from "@/lib/color";
import { SWARM_LINK_ICONS } from "./swarm/link";
import { useStack } from "@/resources/stack";
import { sortByName } from "@/lib/utils";

export interface StackServiceSelectorProps extends ComboboxProps {
  stackId: string;
  selected: string | undefined;
  onSelect?: (name: string) => void;
  disabled?: boolean;
  placeholder?: string;
  state?: Types.ContainerStateStatusEnum;
  targetProps?: ButtonProps;
  clearable?: boolean;
}

/** Picks a service of a Stack by name. */
export default function StackServiceSelector({
  stackId,
  selected,
  onSelect,
  disabled,
  placeholder,
  state,
  onOptionSubmit,
  targetProps,
  clearable,
  ...comboboxProps
}: StackServiceSelectorProps) {
  const stack = useStack(stackId);
  const services = useRead(
    "ListStackServices",
    { stack: stackId },
    { enabled: !!stackId },
  ).data?.filter((service) => !state || service?.container?.state === state);

  usePickFirst(services?.[0]?.service, selected, onSelect, clearable);

  const selectedService = services?.find((s) => s.service === selected);
  const container = selectedService?.container;
  const swarmService = selectedService?.swarm_service;

  const intention = !selectedService
    ? "None"
    : swarmService?.State
      ? swarmStateIntention(swarmService.State)
      : containerStateIntention(
          container?.state ?? Types.ContainerStateStatusEnum.Empty,
          container?.health,
        );

  const picker = useSearchCombobox();
  const filtered = sortByName(
    filterBySplit(services, picker.search, (item) => item.service),
    (service) => service.service,
  );

  return (
    <SearchPicker
      picker={picker}
      onOptionSubmit={(name, props) => {
        onSelect?.(name);
        onOptionSubmit?.(name, props);
        picker.combobox.closeDropdown();
      }}
      onClear={clearable ? () => onSelect?.("") : undefined}
      canClear={!!selected}
      clearLabel="Clear the service"
      disabled={!stackId || disabled}
      empty={filtered.length === 0}
      target={
        <Button
          w="fit-content"
          maw="100%"
          {...pickerTargetProps(picker.combobox)}
          disabled={!stackId || disabled}
          loading={!!stackId && !services}
          {...targetProps}
        >
          <Group gap="xs" wrap="nowrap">
            <ICONS.Service size="1rem" color={hexColorByIntention(intention)} />
            <Text className="text-ellipsis">
              {selectedService?.service || (placeholder ?? "Select service")}
            </Text>
          </Group>
        </Button>
      }
      {...comboboxProps}
    >
      {filtered.map((service) => (
        <Combobox.Option key={service.service} value={service.service}>
          <Group gap="xs">
            {service.container && (
              <DOCKER_LINK_ICONS.Container
                serverId={service.container.server_id!}
                name={service.container.name}
              />
            )}
            {service.swarm_service && (
              <SWARM_LINK_ICONS.Service
                swarmId={stack?.info.swarm_id}
                resourceId={service.swarm_service.ID}
              />
            )}
            <Text>{service.service}</Text>
          </Group>
        </Combobox.Option>
      ))}
    </SearchPicker>
  );
}
