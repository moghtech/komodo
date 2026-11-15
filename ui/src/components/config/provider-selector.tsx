import { useRead } from "@/lib/hooks";
import { providerDomainOptions, providersRead } from "@/lib/providers";
import { ConfigItem } from "mogh_ui";
import { Button, Group, Select, SelectProps, TextInput } from "@mantine/core";
import { useState } from "react";

export type ProviderSelectorAccountType = "git" | "docker";

export interface ProviderSelectorProps extends Omit<SelectProps, "onSelect"> {
  disabled: boolean;
  accountType: ProviderSelectorAccountType;
  selected: string | undefined;
  onSelect: (provider: string) => void;
  showCustom?: boolean;
  showLabel?: boolean;
}

export default function ProviderSelector({
  accountType,
  selected,
  onSelect,
  disabled,
  showCustom,
  showLabel,
  ...selectorProps
}: ProviderSelectorProps) {
  // Holds the stored accounts' domains too ([providersRead]).
  const providers = useRead(providersRead(accountType), {}).data;
  const [customMode, setCustomMode] = useState(false);

  if (customMode) {
    return (
      <TextInput
        label={showLabel && "Domain"}
        placeholder="Input custom provider domain"
        w={{ base: "85%", lg: 400 }}
        value={selected}
        onChange={(e) => onSelect(e.target.value)}
        onBlur={() => setCustomMode(false)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            setCustomMode(false);
          }
        }}
        autoFocus
      />
    );
  }

  return (
    <Select
      placeholder="Select Provider"
      label={showLabel && "Domain"}
      value={selected || "None"}
      disabled={disabled}
      data={providerDomainOptions(providers, selected, showCustom)}
      onChange={(value) => {
        if (value === "Custom") {
          onSelect("");
          setCustomMode(true);
        } else if (value === "None") {
          onSelect("");
        } else if (value) {
          onSelect(value);
        }
      }}
      {...selectorProps}
    />
  );
}

export function ProviderSelectorConfig({
  description,
  https,
  onHttpsSwitch,
  accountType,
  ...props
}: {
  description?: string;
  https?: boolean;
  onHttpsSwitch?: () => void;
} & ProviderSelectorProps) {
  const select = accountType === "git" ? "git provider" : "docker registry";
  const label = accountType === "git" ? "Git Provider" : "Image Registry";
  const selector = (
    <ProviderSelector accountType={accountType} w="fit-content" {...props} />
  );
  return (
    <ConfigItem
      label={label}
      description={description ?? `Select ${select} domain`}
    >
      {accountType === "git" ? (
        <Group>
          <Button
            onClick={onHttpsSwitch}
            disabled={props.disabled}
            px="sm"
            py="xs"
          >
            {`http${https ? "s" : ""}://`}
          </Button>
          {selector}
        </Group>
      ) : (
        selector
      )}
    </ConfigItem>
  );
}
