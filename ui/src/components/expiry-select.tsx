import { ExpiryDays, expiryLabel } from "@/lib/expiry";
import { Group, Select, Text } from "@mantine/core";

/** The "Expiry" row of a new credential dialog. */
export default function ExpirySelect({
  options,
  value,
  onChange,
}: {
  options: ExpiryDays[];
  value: ExpiryDays;
  onChange: (days: ExpiryDays) => void;
}) {
  const labels = options.map(expiryLabel);
  return (
    <Group justify="space-between">
      <Text>Expiry</Text>
      <Select
        value={expiryLabel(value)}
        onChange={(label) => {
          const index = labels.indexOf(label ?? "");
          if (index !== -1) onChange(options[index]);
        }}
        data={labels}
        allowDeselect={false}
        w={{ base: 200, lg: 300 }}
      />
    </Group>
  );
}
