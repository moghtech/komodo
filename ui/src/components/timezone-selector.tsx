import { useRead } from "@/lib/hooks";
import { utcOffsetLabel } from "@/lib/timezone";
import { Select, SelectProps } from "@mantine/core";
import { Types } from "komodo_client";
import { useMemo } from "react";

export interface TimezoneSelectorProps extends Omit<SelectProps, "onChange"> {
  timezone: string;
  onChange: (timezone: "" | Types.IanaTimezone) => void;
}

export default function TimezoneSelector({
  timezone,
  onChange,
  ...selectProps
}: TimezoneSelectorProps) {
  const coreTz = useRead("GetCoreInfo", {}).data?.timezone || "Core TZ";
  // The offsets the zones have now, daylight saving time included.
  const zones = useMemo(
    () =>
      Object.values(Types.IanaTimezone).map((tz) => {
        const offset = utcOffsetLabel(tz);
        return { value: tz, label: offset ? `${tz} (${offset})` : tz };
      }),
    [],
  );
  return (
    <Select
      w={{ base: "85%", lg: 400 }}
      {...selectProps}
      value={timezone}
      onChange={(tz) => {
        // Empty string is the valid "Default (Core TZ)" option,
        // only null (cleared) is ignored.
        if (tz === null) return;
        onChange(tz as "" | Types.IanaTimezone);
      }}
      data={[{ value: "", label: `Default (${coreTz})` }, ...zones]}
      searchable
    />
  );
}
