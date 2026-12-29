import { SearchPicker } from "mogh_ui";
import { Types } from "komodo_client";
import { PROCEDURE_EXECUTIONS } from "./executions";
import { filterBySplit } from "mogh_ui";
import { Button, ButtonProps, Combobox, ComboboxProps } from "@mantine/core";
import { ChevronsUpDown } from "lucide-react";
import { fmtUpperCamelcase } from "mogh_ui";
import { useSearchCombobox } from "mogh_ui";
import { useUser } from "@/lib/hooks";
import { stageExecutionTypes } from "@/lib/procedure";

export interface ProcedureExecutionSelectorProps extends ComboboxProps {
  type: Types.Execution["type"];
  onSelect: (type: Types.Execution["type"]) => void;
  disabled: boolean;
  targetProps?: ButtonProps;
}

export default function ProcedureExecutionSelector({
  type,
  onSelect,
  disabled,
  onOptionSubmit,
  position = "bottom-start",
  targetProps,
  ...comboboxProps
}: ProcedureExecutionSelectorProps) {
  // Not the ones Core refuses a non admin's save with (lib/procedure.ts).
  const admin = !!useUser().data?.admin;
  const executionTypes = stageExecutionTypes(
    Object.keys(PROCEDURE_EXECUTIONS),
    admin,
  );

  const picker = useSearchCombobox();
  const { search, combobox } = picker;

  const filtered = filterBySplit(executionTypes, search, (item) => item);

  return (
    <SearchPicker
      picker={picker}
      width={300}
      position={position}
      onOptionSubmit={(type, props) => {
        onSelect?.(type as Types.Execution["type"]);
        onOptionSubmit?.(type, props);
        combobox.closeDropdown();
      }}
      {...comboboxProps}
      empty={filtered.length === 0}
      target={
        <Button
          justify="space-between"
          rightSection={<ChevronsUpDown size="1rem" />}
          onClick={() => combobox.toggleDropdown()}
          disabled={disabled}
          w="fit-content"
          maw={{ base: 200, lg: 300 }}
          {...targetProps}
        >
          {fmtUpperCamelcase(type)}
        </Button>
      }
    >
      {!search && <Combobox.Option value="None">None</Combobox.Option>}
      {filtered.map((type) => (
        <Combobox.Option key={type} value={type}>
          {fmtUpperCamelcase(type)}
        </Combobox.Option>
      ))}
    </SearchPicker>
  );
}
