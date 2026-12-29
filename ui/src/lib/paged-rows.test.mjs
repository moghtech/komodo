import { test } from "node:test";
import assert from "node:assert/strict";
import { clampPage, sortRows } from "./paged-rows.ts";

const rows = [
  { name: "b-10", target: { type: "Stack" }, level: "Write", on: false },
  { name: "b-9", target: { type: "Build" }, level: "None", on: true },
  { name: "a-1", target: { type: "Stack" }, level: "Read", on: false },
];
const LEVELS = ["None", "Read", "Write"];
const columns = [
  { accessorKey: "target.type" },
  { accessorKey: "target" },
  {
    accessorKey: "level",
    sortFn: (a, b) =>
      LEVELS.indexOf(a.original.level) - LEVELS.indexOf(b.original.level),
  },
  { accessorKey: "on" },
  false,
];
const names = (id, desc = false) =>
  sortRows(rows, [{ id, desc }], columns).map((r) => r.name);

test("sorts all rows by the column of the table's sort", () => {
  // The table names a column without an id after its key.
  assert.deepEqual(names("target_type"), ["b-9", "b-10", "a-1"]);
  assert.deepEqual(names("level"), ["b-9", "a-1", "b-10"]);
  assert.deepEqual(names("level", true), ["b-10", "a-1", "b-9"]);
  assert.deepEqual(names("on", true), ["b-9", "b-10", "a-1"]);
});

test("a column with an object sorts by the name of the row", () => {
  assert.deepEqual(names("target"), ["a-1", "b-9", "b-10"]);
});

test("without a sort, or with one of another table, keeps the order", () => {
  assert.equal(sortRows(rows, [], columns), rows);
  assert.equal(sortRows(rows, [{ id: "gone", desc: false }], columns), rows);
});

test("the page follows when the rows become fewer", () => {
  assert.equal(clampPage(3, 60, 50), 1);
  assert.equal(clampPage(3, 0, 50), 0);
  assert.equal(clampPage(1, 100, 50), 1);
});
