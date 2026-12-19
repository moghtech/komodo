import {
  Button,
  ButtonProps,
  Combobox,
  ComboboxProps,
  Group,
  Text,
} from "@mantine/core";
import { Types } from "komodo_client";
import { useRead } from "@/lib/hooks";
import {
  SearchPicker,
  filterBySplit,
  pickerTargetProps,
  usePickFirst,
  useSearchCombobox,
} from "mogh_ui";
import { DOCKER_LINK_ICONS } from "@/components/docker/link";
import { sortByName } from "@/lib/utils";

export interface ContainerSelectorProps extends ComboboxProps {
  serverId: string;
  selected: string | undefined;
  onSelect?: (name: string) => void;
  disabled?: boolean;
  placeholder?: string;
  state?: Types.ContainerStateStatusEnum;
  targetProps?: ButtonProps;
  clearable?: boolean;
}

/** Picks a container of a Server by name. */
export default function ContainerSelector({
  serverId,
  selected,
  onSelect,
  disabled,
  placeholder,
  state,
  onOptionSubmit,
  targetProps,
  clearable,
  ...comboboxProps
}: ContainerSelectorProps) {
  const containers = useRead("ListContainers", {
    server: serverId,
  }).data?.filter((container) => !state || container.state === state);

  usePickFirst(containers?.[0]?.name, selected, onSelect, clearable);

  const name = containers?.find((r) => r.name === selected)?.name;

  const picker = useSearchCombobox();
  const filtered = sortByName(
    filterBySplit(containers, picker.search, (item) => item.name),
    (container) => container.name,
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
      clearLabel="Clear the container"
      disabled={disabled}
      empty={filtered.length === 0}
      target={
        <Button
          maw={350}
          {...pickerTargetProps(picker.combobox)}
          disabled={disabled}
          {...targetProps}
        >
          <Group gap="xs" wrap="nowrap">
            <DOCKER_LINK_ICONS.Container serverId={serverId} name={selected} />
            <Text className="text-ellipsis">
              {name || (placeholder ?? "Select container")}
            </Text>
          </Group>
        </Button>
      }
      {...comboboxProps}
    >
      {filtered.map((container) => (
        <Combobox.Option key={container.name} value={container.name}>
          <Group gap="xs">
            <DOCKER_LINK_ICONS.Container
              serverId={container.server_id!}
              name={container.name}
            />
            <Text>{container.name}</Text>
          </Group>
        </Combobox.Option>
      ))}
    </SearchPicker>
  );
}
