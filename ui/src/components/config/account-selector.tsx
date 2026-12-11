import { useRead } from "@/lib/hooks";
import { providerAccountOptions, providersRead } from "@/lib/providers";
import { ConfigItem } from "mogh_ui";
import { Select, SelectProps } from "@mantine/core";

export interface AccountSelectorProps extends Omit<SelectProps, "onSelect"> {
  disabled: boolean;
  type: "Server" | "Builder" | "None";
  id?: string;
  accountType: "git" | "docker";
  /** Unset (eg. no registry chosen yet) matches no accounts. */
  provider: string | undefined;
  selected: string | undefined;
  onSelect: (id: string) => void;
  placeholder?: string;
  showLabel?: boolean;
}

export default function AccountSelector({
  disabled,
  type,
  id,
  accountType,
  provider,
  selected,
  onSelect,
  showLabel,
  ...selectProps
}: AccountSelectorProps) {
  const params =
    type === "None" ? {} : { target: id ? { type, id } : undefined };
  // Holds the stored accounts by username too ([providersRead]).
  const providers = useRead(providersRead(accountType), params).data;
  const accounts = providerAccountOptions(providers, provider);

  return (
    <Select
      label={showLabel && "Account"}
      value={selected || "None"}
      onChange={(value) => value && onSelect(value === "None" ? "" : value)}
      disabled={disabled}
      data={accounts}
      w="fit-content"
      {...selectProps}
      // Overrides any passed placeholder: the select always has a value
      // ("None" when empty), so this only shows when the selected
      // account isn't one of the options.
      placeholder="Select account"
    />
  );
}

export function AccountSelectorConfig({
  description,
  ...props
}: { description?: string } & AccountSelectorProps) {
  return (
    <ConfigItem
      label="Account"
      description={
        description ?? "Select the account used to log in to the provider"
      }
    >
      <AccountSelector {...props} />
    </ConfigItem>
  );
}
