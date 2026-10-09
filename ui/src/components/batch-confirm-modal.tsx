import { Box, List } from "@mantine/core";
import { ConfirmModal } from "mogh_ui";
import { ReactNode } from "react";

export interface BatchConfirmModalProps {
  opened: boolean;
  onClose: () => void;
  /** What runs on every item, eg. "Restart": the title, the button,
   * and the text typed to confirm it. */
  action: string;
  icon: ReactNode;
  /** The selected items, as `List.Item`s. */
  items: ReactNode;
  /** Typing `action` confirms it. Off for the harmless ones (Refresh,
   * Check). */
  requireText?: boolean;
  /** More between the items and the confirmation, eg. a preview. */
  children?: ReactNode;
  /** Confirming isn't possible, eg. while the preview finds a problem. */
  disabled?: boolean;
  /**
   * Runs the batch, once: the button waits from the click until every
   * request settled (each failure is notified by its request), then
   * the dialog closes. Clicked twice, it used to send the whole batch
   * twice.
   */
  onConfirm: () => Promise<unknown>;
}

/**
 * The confirmation dialog of a batch execution on selected items:
 * mogh_ui's ConfirmModal, controlled, as it opens from a dropdown menu
 * item (whose dropdown unmounts on the click). It runs one confirm at
 * a time and closes once the batch settled, ignoring Escape / a click
 * outside meanwhile; each open starts with an empty confirm text.
 */
export default function BatchConfirmModal({
  opened,
  onClose,
  action,
  icon,
  items,
  requireText = true,
  children,
  disabled,
  onConfirm,
}: BatchConfirmModalProps) {
  return (
    <ConfirmModal
      opened={opened}
      onClose={onClose}
      title={<>Group Execute - {action}</>}
      icon={icon}
      confirmText={requireText ? action : undefined}
      confirmButtonContent={action}
      topAdditonal={
        <>
          <Box bg="accent.1" p="md">
            <List>{items}</List>
          </Box>
          {children}
        </>
      }
      disabled={disabled}
      onConfirm={onConfirm}
    />
  );
}
