import { Types } from "komodo_client";
import { ResourceComponents, UsableResource } from ".";
import {
  ActionIcon,
  Button,
  ButtonProps,
  Combobox,
  ComboboxProps,
  Group,
  InputWrapper,
  InputWrapperProps,
  Text,
} from "@mantine/core";
import { ChevronsUpDown } from "lucide-react";
import { fmtResourceType } from "@/lib/formatting";
import { ICONS } from "@/lib/icons";
import { useDebounce, useSearchCombobox } from "mogh_ui";
import { keepPreviousData } from "@tanstack/react-query";
import { useEffect, useMemo } from "react";
import { useRead } from "@/lib/hooks";

export interface ResourceSelectorProps extends ComboboxProps {
  type: UsableResource;
  selected: string | undefined;
  templates?: Types.TemplatesQueryBehavior;
  onSelect?: (id: string) => void;
  disabled?: boolean;
  placeholder?: string;
  state?: unknown;
  excludeIds?: string[];
  targetProps?: ButtonProps;
  wrapperProps?: InputWrapperProps;
  clearable?: boolean;
}

export default function ResourceSelector({
  type,
  selected,
  onSelect,
  disabled,
  templates = Types.TemplatesQueryBehavior.Exclude,
  placeholder,
  state,
  excludeIds,
  onOptionSubmit,
  position = "bottom-start",
  targetProps,
  wrapperProps,
  clearable = true,
  ...comboboxProps
}: ResourceSelectorProps) {
  const { search, setSearch, combobox } = useSearchCombobox();
  const debouncedSearch = useDebounce(search, 200);
  const terms = useMemo(
    () =>
      debouncedSearch
        .split(" ")
        .map((item) => item.trim())
        .filter((item) => !!item),
    [debouncedSearch],
  );

  const Components = ResourceComponents[type];
  const selectedResource = Components.useListItem(selected);

  const { data: __resources } = useRead(
    `List${type}s`,
    {
      query: { templates, terms },
      limit: 10,
    },
    // Keep the previous options visible while the
    // next search fetches, to prevent flashing.
    { placeholderData: keepPreviousData },
  );

  const resources = useMemo(
    (): Types.ResourceListItem<unknown>[] =>
      __resources?.filter(
        (r) =>
          // Only the infos of some resource types have a state.
          (!state || (r.info as { state?: unknown }).state === state) &&
          (!excludeIds || r.id === selected || !excludeIds?.includes(r.id)),
      ) ?? [],
    [__resources, state, excludeIds, selected],
  );

  useEffect(() => {
    // useSearchCombobox only selects the first option when the search
    // input changes, but the options settle later (debounce + fetch),
    // which can leave nothing selected. Select the first option
    // whenever newly settled options render.
    combobox.selectFirstOption();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- combobox (Mantine's useCombobox) is a new object every render, depending on it would reset the highlighted option on every render
  }, [resources]);

  const name = selectedResource?.name;

  if (
    terms.length === 0 &&
    selectedResource &&
    resources.every((resource) => resource.id !== selectedResource.id)
  ) {
    resources.push(selectedResource);
  }

  const Selector = (
    <Combobox
      store={combobox}
      width={300}
      position={position}
      onOptionSubmit={(id, props) => {
        onSelect?.(id);
        onOptionSubmit?.(id, props);
        combobox.closeDropdown();
      }}
      {...comboboxProps}
    >
      <Combobox.Target>
        <Button
          justify="space-between"
          w="fit-content"
          maw="100%"
          rightSection={
            <Group gap="xs" ml="sm" wrap="nowrap">
              {clearable && (
                <ActionIcon
                  component="div"
                  size="sm"
                  variant="filled"
                  color="red"
                  onClick={(e) => {
                    e.stopPropagation();
                    onSelect?.("");
                  }}
                  data-disabled={disabled || !selected || undefined}
                  style={
                    disabled || !selected
                      ? { pointerEvents: "none" }
                      : undefined
                  }
                >
                  <ICONS.Clear size="0.8rem" />
                </ActionIcon>
              )}
              <ChevronsUpDown size="1rem" />
            </Group>
          }
          onClick={() => combobox.toggleDropdown()}
          disabled={disabled}
          loading={!resources}
          {...targetProps}
        >
          <Group gap="xs" wrap="nowrap">
            <Components.Icon id={selected} />
            <Text className="text-ellipsis">
              {name || (placeholder ?? `Select ${fmtResourceType(type)}`)}
            </Text>
          </Group>
        </Button>
      </Combobox.Target>

      <Combobox.Dropdown>
        <Combobox.Search
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          leftSection={<ICONS.Search size="1rem" style={{ marginRight: 6 }} />}
          placeholder="search..."
        />
        <Combobox.Options mah={224} style={{ overflowY: "auto" }}>
          {/* {isFetching && (
            <Center pt="xs">
              <Loader size="sm" />
            </Center>
          )} */}
          {resources.map((resource) => (
            <Combobox.Option key={resource.id} value={resource.id}>
              <Group gap="xs">
                <Components.Icon id={resource.id} />
                <Text>{resource.name}</Text>
              </Group>
            </Combobox.Option>
          ))}
          {resources.length === 0 && (
            <Combobox.Empty>No results.</Combobox.Empty>
          )}
        </Combobox.Options>
      </Combobox.Dropdown>
    </Combobox>
  );

  if (wrapperProps) {
    return <InputWrapper {...wrapperProps}>{Selector}</InputWrapper>;
  } else {
    return Selector;
  }
}
