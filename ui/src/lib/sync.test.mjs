// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  emptyDeleteRefused,
  fileContentsEmpty,
  syncExecuteView,
  syncCommitPreview,
  syncCommitView,
  syncFilesDeclareNothing,
  syncFilesHidden,
  syncRunPreview,
} from "./sync.ts";

test("whitespace and comments declare nothing", () => {
  assert.equal(fileContentsEmpty(""), true);
  assert.equal(fileContentsEmpty("\n  \n"), true);
  assert.equal(fileContentsEmpty("# moved to the infra repo\n"), true);
  assert.equal(fileContentsEmpty("[[stack]]\nname = 'a'"), false);
  // The old Execute guard only caught zero byte files.
  assert.equal(syncFilesDeclareNothing([{ contents: "\n" }]), true);
  assert.equal(
    syncFilesDeclareNothing([{ contents: "# moved" }, { contents: "" }]),
    true,
  );
  assert.equal(syncFilesDeclareNothing([]), true);
  assert.equal(syncFilesDeclareNothing(undefined), true);
  assert.equal(
    syncFilesDeclareNothing([{ contents: "# x" }, { contents: "[[server]]" }]),
    false,
  );
});

const sync = (config, info) => ({ name: "s", config, info });
const del = { type: "Delete", data: { current: "" } };

test("a deleting sync whose files declare nothing is refused", () => {
  const emptied = {
    remote_contents: [{ path: "a.toml", contents: "# moved" }],
  };
  const preview = syncRunPreview(
    sync(
      { managed: true },
      {
        ...emptied,
        resource_updates: [
          { target: { type: "Stack", id: "1" }, data: del },
          { target: { type: "Server", id: "2" }, data: del },
        ],
        variable_updates: [del],
        user_group_updates: [del],
      },
    ),
  );
  assert.equal(preview.deletes, 4);
  assert.match(preview.refused, /delete everything it includes/);
  assert.match(
    syncRunPreview(sync({ delete: true }, emptied)).refused,
    /declare nothing/,
  );
  // Allowed to delete everything: still only on its own.
  assert.match(
    syncRunPreview(sync({ delete: true, allow_empty_delete: true }, emptied))
      .refused,
    /run it on its own/,
  );
  // Without delete / managed an empty sync changes nothing.
  assert.equal(syncRunPreview(sync({}, emptied)).refused, undefined);
});

test("Core refuses the delete pass of a deleting sync declaring nothing", () => {
  const emptied = {
    remote_contents: [{ path: "a.toml", contents: "# moved" }],
  };
  for (const config of [{ delete: true }, { managed: true }]) {
    assert.equal(emptyDeleteRefused(sync(config, emptied)), true);
    assert.equal(
      emptyDeleteRefused(
        sync({ ...config, allow_empty_delete: true }, emptied),
      ),
      false,
    );
  }
  assert.equal(emptyDeleteRefused(sync({}, emptied)), false);
  assert.equal(
    emptyDeleteRefused(
      sync(
        { delete: true },
        { remote_contents: [{ path: "a.toml", contents: "[[stack]]" }] },
      ),
    ),
    false,
  );
  // Not refreshed yet: nothing known.
  assert.equal(emptyDeleteRefused(sync({ delete: true }, {})), false);
});

test("a sync with declarations runs, its changes counted", () => {
  const preview = syncRunPreview(
    sync(
      { delete: true },
      {
        remote_contents: [
          { path: "a.toml", contents: "[[stack]]\nname = 'a'" },
        ],
        resource_updates: [
          {
            target: { type: "Stack", id: "" },
            data: { type: "Create", data: { proposed: "" } },
          },
          {
            target: { type: "Stack", id: "1" },
            data: { type: "Update", data: { proposed: "", current: "" } },
          },
          { target: { type: "Stack", id: "2" }, data: del },
        ],
        pending_deploys: [
          { target: { type: "Stack", id: "1" }, reason: "", after: [] },
        ],
      },
    ),
  );
  assert.deepEqual(preview, {
    creates: 1,
    updates: 1,
    deletes: 1,
    deploys: 1,
    refused: undefined,
  });
});

test("Core hides the sync files without Write or Inspect on the Sync", () => {
  assert.equal(syncFilesHidden("Execute", []), true);
  assert.equal(syncFilesHidden("Read", []), true);
  assert.equal(syncFilesHidden("None", undefined), true);
  assert.equal(syncFilesHidden(undefined, undefined), true);
  assert.equal(syncFilesHidden("Execute", ["Inspect"]), false);
  assert.equal(syncFilesHidden("Read", ["Logs", "Inspect"]), false);
  assert.equal(syncFilesHidden("Write", []), false);
});

test("a user who may run a sync but not read its files can run it", () => {
  // As GetResourceSync / ListFullResourceSyncs answer an Execute-only
  // user: the files (which declare a Stack) removed, the pending
  // changes kept. The emptied list read as "the files declare nothing".
  const create = {
    target: { type: "Stack", id: "" },
    data: { type: "Create", data: { proposed: "" } },
  };
  for (const config of [{ delete: true }, { managed: true }, {}]) {
    const stripped = sync(config, {
      remote_contents: [],
      remote_errors: [],
      resource_updates: [create],
    });
    // Before: refused (deleting) or no button at all (not deleting).
    assert.notEqual(syncExecuteView(stripped, false), "execute");
    // Files hidden: Core's own answer decides.
    assert.equal(emptyDeleteRefused(stripped, true), false);
    assert.equal(syncExecuteView(stripped, true), "execute");
    const preview = syncRunPreview(stripped, true);
    assert.equal(preview.refused, undefined);
    assert.equal(preview.creates, 1);
  }
  // Nothing pending is still nothing to run.
  assert.equal(
    syncExecuteView(sync({ delete: true }, { remote_contents: [] }), true),
    "none",
  );
});

test("the Execute view of a sync whose files can be read", () => {
  const stack = [{ path: "a.toml", contents: "[[stack]]\nname = 'a'" }];
  const create = {
    target: { type: "Stack", id: "" },
    data: { type: "Create", data: { proposed: "" } },
  };
  assert.equal(
    syncExecuteView(
      sync({ delete: true }, { remote_contents: stack, resource_updates: [create] }),
    ),
    "execute",
  );
  assert.equal(
    syncExecuteView(
      sync(
        { delete: true },
        {
          remote_contents: [{ path: "a.toml", contents: "# moved" }],
          resource_updates: [{ target: { type: "Stack", id: "1" }, data: del }],
        },
      ),
    ),
    "refused",
  );
  assert.equal(
    syncExecuteView(sync({ delete: true }, { remote_contents: stack })),
    "none",
  );
});

// As Core's `commit_resource_path` answers CommitSync (its test
// `commits_need_a_managed_sync_with_a_toml_path` has the same cases).
test("a commit needs a managed sync with a toml path", () => {
  const declares = '[[stack]]\nname = "web"';
  // Defined in the UI, not managed: refused (409 from Core).
  assert.match(
    syncCommitPreview(sync({ file_contents: declares }, {})).refused,
    /managed mode/,
  );
  // A fresh one takes its first commit without managed mode.
  const fresh = syncCommitPreview(
    sync({ file_contents: "# nothing yet\n" }, {}),
  );
  assert.equal(fresh.refused, undefined);
  assert.equal(fresh.first, true);
  assert.equal(syncCommitPreview(sync({}, {})).first, true);
  const managed = syncCommitPreview(
    sync({ managed: true, file_contents: declares }, {}),
  );
  assert.equal(managed.refused, undefined);
  assert.equal(managed.first, false);

  // A files on host / git sync commits to its first resource path.
  const git = (resource_path, config = {}) =>
    syncCommitPreview(
      sync({ managed: true, repo: "org/infra", resource_path, ...config }, {}),
    );
  assert.match(git([]).refused, /no resource path/);
  assert.match(git(undefined).refused, /no resource path/);
  // Rust's `Path::extension`: none for a dot file.
  for (const path of ["resources", "a.yaml", ".toml", "infra/sync"]) {
    assert.match(git([path]).refused, /'\.toml' file/, path);
  }
  for (const path of ["sync.toml", "infra/sync.toml", "infra.toml/"]) {
    assert.equal(git([path, "b.yaml"]).refused, undefined, path);
  }
  // A linked Repo or files on host make it file based too, without `repo`.
  const based = (config) =>
    syncCommitPreview(sync({ managed: true, ...config }, {}));
  assert.match(based({ linked_repo: "infra" }).refused, /no resource path/);
  assert.match(based({ files_on_host: true }).refused, /no resource path/);
  assert.equal(
    based({ files_on_host: true, resource_path: ["sync.toml"] }).refused,
    undefined,
  );
  // Never a first commit: Core reads its files, not `file_contents`.
  assert.equal(based({ files_on_host: true }).first, false);
  // Not managed: refused whatever the path.
  assert.match(
    git(["infra/sync.toml"], { managed: false }).refused,
    /managed mode/,
  );
});

test("a commit writes the pending changes", () => {
  const update = {
    target: { type: "Stack", id: "1" },
    data: { type: "Update", data: { current: "", proposed: "" } },
  };
  const preview = syncCommitPreview(
    sync(
      { managed: true, file_contents: "[[stack]]" },
      {
        resource_updates: [update, update],
        variable_updates: [del],
        user_group_updates: [del],
        // Only for the Execute direction.
        pending_deploys: [{ target: { type: "Stack", id: "1" } }],
      },
    ),
  );
  assert.equal(preview.changes, 4);
  assert.equal(
    syncCommitPreview(sync({ managed: true, file_contents: "[[stack]]" }, {}))
      .changes,
    0,
  );
});

// A refresh which failed stores why in `pending_error` and empties the
// change lists (Core's `refresh_sync_pending`), while CommitSync still
// rewrites the file with every resource the sync includes.
test("a commit is refused while the pending changes couldn't be read", () => {
  const failed = (config, info) =>
    syncCommitPreview(sync({ managed: true, ...config }, info));
  const unreadable = /pending changes couldn't be read/;
  // A UI defined sync whose contents don't parse.
  const parse = { pending_error: "failed to parse resource file contents" };
  assert.match(
    failed({ file_contents: "[[stack]\nname = 'web'" }, parse).refused,
    unreadable,
  );
  // A files on host sync with a broken file: its read errors too.
  const host = { files_on_host: true, resource_path: ["sync.toml"] };
  assert.match(
    failed(host, {
      remote_errors: [{ path: "sync.toml", contents: "parse error" }],
      pending_error: "Remote resources have errors. Cannot compute diffs.",
    }).refused,
    unreadable,
  );
  assert.match(
    failed(host, { remote_errors: [{ path: "sync.toml", contents: "x" }] })
      .refused,
    unreadable,
  );
  // A git sync whose file declares nothing (the empty delete refusal).
  const emptied = { pending_error: "The delete pass is refused" };
  assert.match(
    failed({ repo: "org/infra", resource_path: ["sync.toml"] }, emptied)
      .refused,
    unreadable,
  );
  // Core's own refusals come first.
  assert.match(
    failed({ repo: "org/infra", resource_path: [] }, emptied).refused,
    /no resource path/,
  );
  assert.match(
    syncCommitPreview(
      sync({ managed: false, file_contents: "[[stack]]" }, emptied),
    ).refused,
    /managed mode/,
  );
  // A fresh sync's first commit writes what its empty contents don't
  // declare: the empty delete refusal of a managed one doesn't stop it.
  const fresh = failed({ file_contents: "# nothing yet\n" }, emptied);
  assert.equal(fresh.first, true);
  assert.equal(fresh.refused, undefined);
  // A refresh which went through: no refusal.
  assert.equal(failed(host, { pending_error: "" }).refused, undefined);
  assert.equal(failed(host, { remote_errors: [] }).refused, undefined);
});

// The Commit view of a sync's page takes the rules of the batch Commit
// Sync (`syncCommitPreview`): its own copy didn't know the `.toml` path
// rule, and showed a button Core answered with a 400.
test("the Commit view of a sync", () => {
  const view = (config, info) =>
    syncCommitView(syncCommitPreview(sync(config, info)));
  const changed = {
    resource_updates: [
      {
        target: { type: "Stack", id: "1" },
        data: { type: "Update", data: { current: "", proposed: "" } },
      },
    ],
  };
  const ui = { managed: true, file_contents: "[[stack]]\nname = 'web'" };
  // Nothing to commit.
  assert.equal(view(ui, {}), "none");
  // The typed name confirm.
  assert.equal(view(ui, changed), "commit");
  // A git sync reading a folder: Core refuses the commit (400).
  const git = { managed: true, repo: "org/infra" };
  assert.equal(
    view({ ...git, resource_path: ["resources"] }, changed),
    "refused",
  );
  assert.equal(
    view({ ...git, resource_path: ["sync.toml"] }, changed),
    "commit",
  );
  // Not managed: Core refuses (409).
  assert.equal(view({ ...ui, managed: false }, changed), "refused");
  // A fresh sync's first commit: the two click confirm.
  assert.equal(view({ managed: true, file_contents: "" }, changed), "first");
  assert.equal(view({ file_contents: "# nothing yet" }, {}), "first");
  // A refresh which failed leaves nothing to count: nothing to commit.
  assert.equal(view(ui, { pending_error: "failed to parse" }), "none");
});
