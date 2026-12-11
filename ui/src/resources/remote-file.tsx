import UpdateLog from "@/components/update-log";
import { ICONS } from "@/lib/icons";
import { Button, Group, Stack, Text } from "@mantine/core";
import { FilePlus } from "lucide-react";
import {
  ConfirmButton,
  ConfirmUpdate,
  MonacoLanguage,
  ShowHideButton,
} from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import { ReactNode } from "react";
import { shownDraft } from "@/lib/drafts";

// The Info tabs of a Stack, a Build and a Resource Sync show the files
// Core last read (from the host or the repo) the same way: these were
// three copies, already drifting, and all three disabled Save and Reset
// for a file emptied in the editor.

/**
 * A file as Core last read it: a header (the path, Reset and Save of
 * the edit, show / hide, toggled by a click or Enter / Space) and the
 * editor. The edit is a draft (`draft`), `undefined` for none: a file
 * emptied in the editor is the draft `""`, which Save writes and Reset
 * drops. A failed write keeps the draft, to retry.
 */
export function RemoteFileCard({
  label,
  contents,
  draft,
  setDraft,
  canEdit,
  show,
  toggleShow,
  language,
  enableFancyToml,
  filename,
  write,
  pending,
}: {
  /** The path, as the header shows it. */
  label: ReactNode;
  contents: string;
  draft: string | undefined;
  setDraft: (contents: string | undefined) => void;
  canEdit: boolean;
  show: boolean;
  toggleShow: () => void;
  language: MonacoLanguage;
  enableFancyToml?: boolean;
  filename?: string;
  /** Writes the contents to the file. */
  write: (contents: string) => Promise<{ success: boolean }>;
  pending: boolean;
}) {
  // Read only, the file as Core read it (masked without Write), never
  // an edit kept from a session which could save it.
  const shown = shownDraft(draft, !canEdit, undefined);
  const edited = shown !== undefined;
  return (
    <Stack className="bordered-light" bdrs="md" p="xl">
      {/* HEADER */}
      <Group
        justify="space-between"
        style={{ cursor: "pointer" }}
        onClick={toggleShow}
        tabIndex={0}
        role="button"
        aria-pressed={show}
        onKeyDown={(e) => {
          if (
            (e.key === "Enter" || e.key === " ") &&
            e.target === e.currentTarget
          ) {
            if (e.key === " ") e.preventDefault();
            toggleShow();
          }
        }}
      >
        {label}

        {/* SAVE */}
        <Group>
          {canEdit && (
            <>
              <Button
                variant="outline"
                leftSection={<ICONS.History size="1rem" />}
                disabled={!edited}
                onClick={(e) => {
                  e.stopPropagation();
                  setDraft(undefined);
                }}
              >
                Reset
              </Button>
              <ConfirmUpdate
                original={{ contents }}
                update={{ contents: draft }}
                onConfirm={async () => {
                  if (draft === undefined) return;
                  const res = await write(draft);
                  // Keep the edit if the write failed, so it can be
                  // retried.
                  if (res.success) setDraft(undefined);
                }}
                disabled={!edited}
                language={language}
                enableFancyToml={enableFancyToml}
                loading={pending}
              />
            </>
          )}
          <ShowHideButton show={show} setShow={toggleShow} />
        </Group>
      </Group>

      {/* CONTENTS */}
      {show && (
        <MonacoEditor
          value={shown ?? contents}
          language={language}
          enableFancyToml={enableFancyToml}
          readOnly={!canEdit}
          filename={filename}
          onValueChange={setDraft}
        />
      )}
    </Stack>
  );
}

/**
 * A file Core failed to read (eg. missing), with its error, and to a
 * user who may edit it, "Initialize File".
 */
export function RemoteFileErrorCard({
  path,
  error,
  canEdit,
  initialize,
  pending,
}: {
  path: ReactNode;
  error: string;
  canEdit: boolean;
  initialize: () => void;
  pending: boolean;
}) {
  return (
    <Stack className="bordered-light" bdrs="md" p="xl">
      {/* HEADER */}
      <Group justify="space-between">
        <Group ff="monospace">
          <Text c="dimmed">Path:</Text>
          {path}
        </Group>

        {canEdit && (
          <ConfirmButton
            loading={pending}
            icon={<FilePlus size="1rem" />}
            onClick={initialize}
          >
            Initialize File
          </ConfirmButton>
        )}
      </Group>

      {/* CONTENTS */}
      <UpdateLog log={error} />
    </Stack>
  );
}
