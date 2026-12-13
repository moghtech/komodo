import { SearchPicker } from "mogh_ui";
import { useRead } from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { Button, Combobox } from "@mantine/core";
import { ICONS } from "@/lib/icons";
import { useSearchCombobox } from "mogh_ui";

export interface AddExtraArgProps {
  type: "Deployment" | "Build" | "Stack" | "StackBuild";
  onSelect: (suggestion: string) => void;
  disabled?: boolean;
}

export default function AddExtraArg({
  type,
  onSelect,
  disabled,
}: AddExtraArgProps) {
  const suggestions = useRead(`ListCommon${type}ExtraArgs`, {}).data ?? [];
  const picker = useSearchCombobox();
  const { search, combobox } = picker;

  if (suggestions.length === 0) {
    return (
      <Button
        leftSection={<ICONS.Add size="1rem" />}
        onClick={() => onSelect("")}
        disabled={disabled}
        w={200}
      >
        Add Extra Arg
      </Button>
    );
  }

  const filtered = filterBySplit(suggestions, search, (item) => item);

  return (
    <SearchPicker
      picker={picker}
      disabled={disabled}
      onOptionSubmit={(suggestion) => {
        onSelect(suggestion);
        combobox.closeDropdown();
      }}
      width={250}
      position="bottom-start"
      target={
        <Button
          onClick={() => combobox.openDropdown()}
          leftSection={<ICONS.Add size="1rem" />}
          disabled={disabled}
          w={200}
        >
          Add Extra Arg
        </Button>
      }
    >
      <Combobox.Option value={search}>Custom Extra Arg</Combobox.Option>
      {filtered.map((suggestion) => (
        <Combobox.Option key={suggestion} value={suggestion}>
          {suggestion}
        </Combobox.Option>
      ))}
    </SearchPicker>
  );
}
