import { useInvalidate, useTags, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmButton } from "mogh_ui";
import { notifications } from "@mantine/notifications";

export default function DeleteTag({
  tagId,
  disabled,
}: {
  tagId: string;
  disabled: boolean;
}) {
  const invalidate = useInvalidate();
  const { remove_tag } = useTags();
  const { mutate, isPending } = useWrite("DeleteTag", {
    onSuccess: () => {
      invalidate(["ListTags"]);
      // Out of this browser's tag filter too: Core refuses a list query
      // with an unknown tag.
      remove_tag(tagId);
      notifications.show({ message: "Tag Deleted" });
    },
  });
  return (
    <ConfirmButton
      icon={<ICONS.Delete size="1rem" />}
      onClick={(e) => {
        e.stopPropagation();
        mutate({ id: tagId });
      }}
      loading={isPending}
      disabled={disabled}
      confirmProps={{ variant: "filled", color: "red" }}
    >
      Delete
    </ConfirmButton>
  );
}
