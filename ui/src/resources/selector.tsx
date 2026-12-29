import { Types } from "komodo_client";
import { ResourceComponents, UsableResource } from ".";
import {
  Button,
  ButtonProps,
  Combobox,
  ComboboxProps,
  Group,
  InputWrapper,
  InputWrapperProps,
  Text,
} from "@mantine/core";
import { fmtResourceType } from "@/lib/formatting";
import { useDebounce, useSearchCombobox } from "mogh_ui";
import { SearchPicker, pickerTargetProps } from "mogh_ui";
import { keepPreviousData } from "@tanstack/react-query";
import { useEffect, useMemo } from "react";
import { useRead } from "@/lib/hooks";
import {
  SELECTOR_LIMIT,
  resourceSelectorParams,
} from "@/lib/resource-options";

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
  targetProps,
  wrapperProps,
  clearable = true,
  ...comboboxProps
}: ResourceSelectorProps) {
  const picker = useSearchCombobox();
  const { combobox } = picker;
  // Searched by Core (the query's terms), not in the browser.
  const debouncedSearch = useDebounce(picker.search, 200);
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

  // The `state` filter goes to Core where the query takes it, and
  // enough rows come to leave 10 after the filters here
  // (lib/resource-options.ts): filtering the first 10 rows could leave
  // none while matching resources existed.
  const { data: __resources } = useRead(
    `List${type}s`,
    resourceSelectorParams(type, { templates, terms }, { state, excludeIds }),
    // Keep the previous options visible while the
    // next search fetches, to prevent flashing.
    { placeholderData: keepPreviousData },
  );

  const resources = useMemo(
    (): Types.ResourceListItem<unknown>[] =>
      __resources
        ?.filter(
          (r) =>
            // Only the infos of some resource types have a state.
            (!state || (r.info as { state?: unknown }).state === state) &&
            (!excludeIds || r.id === selected || !excludeIds?.includes(r.id)),
        )
        .slice(0, SELECTOR_LIMIT) ?? [],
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
    <SearchPicker
      picker={picker}
      onOptionSubmit={(id, props) => {
        onSelect?.(id);
        onOptionSubmit?.(id, props);
        combobox.closeDropdown();
      }}
      onClear={clearable ? () => onSelect?.("") : undefined}
      canClear={!!selected}
      clearLabel={`Clear the ${fmtResourceType(type)}`}
      disabled={disabled}
      empty={resources.length === 0}
      searchPlaceholder="search..."
      target={
        <Button
          w="fit-content"
          maw="100%"
          {...pickerTargetProps(combobox)}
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
      }
      {...comboboxProps}
    >
      {resources.map((resource) => (
        <Combobox.Option key={resource.id} value={resource.id}>
          <Group gap="xs">
            <Components.Icon id={resource.id} />
            <Text>{resource.name}</Text>
          </Group>
        </Combobox.Option>
      ))}
    </SearchPicker>
  );

  if (wrapperProps) {
    return <InputWrapper {...wrapperProps}>{Selector}</InputWrapper>;
  } else {
    return Selector;
  }
}
