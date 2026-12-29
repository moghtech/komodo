// Dates and timezones of schedules / maintenance windows.
//
// No `@/` imports: `node --test src/lib/timezone.test.mjs` loads this
// file directly.

/** `YYYY-MM-DD` of the local calendar day (not the UTC one). */
export function localDate(date = new Date()) {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

/**
 * The UTC offset of an IANA timezone at a moment, eg. `UTC+02:00` for
 * Europe/Berlin in summer and `UTC+01:00` in winter: what the zone's
 * clocks read then, daylight saving time included. `undefined` for a
 * zone this browser doesn't know.
 */
export function utcOffsetLabel(timezone: string, at = new Date()) {
  try {
    const offset = new Intl.DateTimeFormat("en-US", {
      timeZone: timezone,
      timeZoneName: "longOffset",
    })
      .formatToParts(at)
      .find((part) => part.type === "timeZoneName")?.value;
    if (!offset) return undefined;
    // "GMT" alone for a zero offset, else "GMT+01:00".
    return offset === "GMT" ? "UTC+00:00" : offset.replace("GMT", "UTC");
  } catch {
    return undefined;
  }
}

/**
 * `HH:MM` of a time input, as hour and minute. `undefined` while the
 * input is incomplete: it reports `""` as soon as one segment is
 * empty, eg. while the hour is retyped.
 */
export function parseTimeOfDay(value: string) {
  const match = /^(\d{2}):(\d{2})$/.exec(value);
  if (!match) return undefined;
  const hour = Number(match[1]);
  const minute = Number(match[2]);
  if (hour > 23 || minute > 59) return undefined;
  return { hour, minute };
}

/** Hour and minute as the `HH:MM` of a time input. */
export function fmtTimeOfDay(hour: number, minute: number) {
  return `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`;
}
