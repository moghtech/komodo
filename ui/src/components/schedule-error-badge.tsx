import { updateLogToHtml } from "@/lib/log-html";
import { Badge, HoverCard, Text } from "@mantine/core";

/**
 * "Schedule Error" (an Action's / Procedure's schedule failed to
 * parse), with the error in a hover card. The badge is a button, so
 * the card also opens on keyboard focus (and on tap, which focuses it):
 * the error was in a popover opened only by mouse hover over a badge
 * no keyboard could reach, and shown nowhere else.
 */
export default function ScheduleErrorBadge({
  error,
}: {
  error: string | undefined;
}) {
  if (!error) return null;
  return (
    <HoverCard position="bottom-start">
      <HoverCard.Target>
        <Badge color="red" component="button" type="button">
          Schedule Error
        </Badge>
      </HoverCard.Target>
      <HoverCard.Dropdown maw="min(600px, 90vw)">
        <Text
          component="pre"
          dangerouslySetInnerHTML={{ __html: updateLogToHtml(error) }}
          fz="xs"
          style={{ whiteSpace: "pre-wrap" }}
        />
      </HoverCard.Dropdown>
    </HoverCard>
  );
}
