import { SearchPicker } from "mogh_ui";
import { useSettingsView } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { filterBySplit } from "mogh_ui";
import { Button, Combobox, ComboboxProps } from "@mantine/core";
import { copyToClipboard, useSearchCombobox } from "mogh_ui";
import { useNavigate } from "react-router-dom";

export interface SecretSelectorProps extends ComboboxProps {
  keys: string[];
  /**
   * What the keys are, the button's label. "Run Value": the values
   * Core gives each run of an Action (no settings page to show).
   */
  type: "Variable" | "Secret" | "Run Value";
}

export default function SecretSelector({
  keys,
  type,
  disabled,
  ...comboboxProps
}: SecretSelectorProps) {
  const nav = useNavigate();
  const [, setSettingsView] = useSettingsView();
  const picker = useSearchCombobox({
    disableSelectFirst: true,
  });
  const { search, combobox } = picker;

  const filtered = filterBySplit(keys, search, (item) => item).sort((a, b) => {
    if (a > b) {
      return 1;
    } else if (a < b) {
      return -1;
    } else {
      return 0;
    }
  });

  return (
    <SearchPicker
      picker={picker}
      disabled={disabled}
      onOptionSubmit={(variable) => {
        if (variable == "Show All") {
          setSettingsView("Variables");
          nav("/settings");
        } else if (variable) {
          // mogh_ui's copy: it says so where the clipboard can't be
          // written (plain http), where this failed silently.
          copyToClipboard("[[" + variable + "]]", "the secret key");
        }
      }}
      width={300}
      {...comboboxProps}
      target={
        <Button
          leftSection={<ICONS.Search size="1rem" />}
          disabled={disabled}
          onClick={() => combobox.toggleDropdown()}
        >
          {type}s
        </Button>
      }
    >
      {filtered.map((key) => (
        <Combobox.Option key={key} value={key}>
          {key}
        </Combobox.Option>
      ))}
      {type !== "Run Value" && (
        <Combobox.Option value="Show All">Show All</Combobox.Option>
      )}
    </SearchPicker>
  );
}
