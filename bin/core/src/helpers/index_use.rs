//! For the tests: whether a query is served by an index its
//! collection declares (`#[derive(MongoIndexed)]`, created by
//! `database::Client`). A query changed to filter another way, or an
//! index dropped, would otherwise turn a lookup into a scan of the
//! collection without any test noticing.
//!
//! [live_database] and [planned_index] check the same against a real
//! MongoDB's query planner, in the `#[ignore]`d tests:
//! `KOMODO_TEST_MONGO_URI=mongodb://127.0.0.1:27017 cargo test -p
//! komodo_core -- --ignored`, against a throwaway server (eg.
//! `docker run --rm --ulimit nofile=64000:64000 -p
//! 127.0.0.1:27017:27017 mongo`). The server needs the high open file
//! limit: each test makes a database of its own with Komodo's
//! collections and their indexes (a file each for mongod), and with
//! Docker's default of 1024 mongod runs out of files ("Too many open
//! files") and stalls, so the tests hang instead of failing.

use database::{
  mongo_indexed::{Document, Indexed, doc},
  mungos::mongodb::{Client, Database},
};
use komodo_client::entities::{
  Operation, ResourceTarget, Version,
  update::{Update, UpdateStatus},
};

/// The keys of every index `T` declares. Field indexes are ascending.
fn declared_keys<T: Indexed>() -> Vec<Document> {
  T::indexes()
    .iter()
    .chain(T::unique_indexes())
    .chain(T::sparse_indexes())
    .chain(T::sparse_unique_indexes())
    .map(|field| doc! { *field: 1 })
    .chain(T::doc_indexes())
    .chain(T::unique_doc_indexes())
    .chain(T::sparse_doc_indexes())
    .chain(T::sparse_unique_doc_indexes())
    .collect()
}

/// Whether an index `T` declares serves `filter` sorted by `sort`:
/// its leading keys (at least one) are fields the filter matches by
/// equality, in any order, and the sort keys come right after them,
/// in order, all in the index's direction or all reversed. MongoDB
/// then reads the matches in order from the index: no collection
/// scan, and no sort in memory. An `$in` counts as an equality
/// (MongoDB merges the sorted runs of its values).
pub fn serves<T: Indexed>(
  filter: &Document,
  sort: &Document,
) -> bool {
  let equal = equality_fields(filter);
  let sort = keys_with_directions(sort);
  declared_keys::<T>().iter().any(|keys| {
    let keys = keys_with_directions(keys);
    (1..=keys.len()).any(|leading| {
      keys[..leading]
        .iter()
        .all(|(key, _)| equal.contains(&key.as_str()))
        && keys
          .get(leading..leading + sort.len())
          .is_some_and(|keys| sorted_along(keys, &sort))
    })
  })
}

/// The top level fields `filter` matches by a value (an embedded
/// document as a whole too), or by `$eq` / `$in`.
fn equality_fields(filter: &Document) -> Vec<&str> {
  filter
    .iter()
    .filter(|(field, value)| {
      if field.starts_with('$') {
        return false;
      }
      let Some(document) = value.as_document() else {
        return true;
      };
      let mut keys = document.keys().peekable();
      match keys.peek() {
        Some(key) if key.starts_with('$') => keys.all(|operator| {
          ["$eq", "$in"].contains(&operator.as_str())
        }),
        _ => true,
      }
    })
    .map(|(field, _)| field.as_str())
    .collect()
}

fn keys_with_directions(keys: &Document) -> Vec<(String, i64)> {
  keys
    .iter()
    .map(|(key, direction)| {
      let direction = direction
        .as_i32()
        .map(i64::from)
        .or_else(|| direction.as_i64())
        .unwrap_or(1);
      (key.clone(), direction)
    })
    .collect()
}

fn sorted_along(
  keys: &[(String, i64)],
  sort: &[(String, i64)],
) -> bool {
  let along = |reversed: bool| {
    keys
      .iter()
      .zip(sort)
      .all(|((key, direction), (field, order))| {
        key == field
          && if reversed {
            *direction == -order
          } else {
            direction == order
          }
      })
  };
  along(false) || along(true)
}

/// A database of its own on the throwaway MongoDB at
/// `KOMODO_TEST_MONGO_URI`, emptied first.
pub async fn live_database(name: &str) -> Database {
  let uri = std::env::var("KOMODO_TEST_MONGO_URI").expect(
    "KOMODO_TEST_MONGO_URI: the throwaway MongoDB the ignored tests run against",
  );
  let client = Client::with_uri_str(&uri)
    .await
    .expect("Failed to connect to KOMODO_TEST_MONGO_URI");
  let db = client.database(&format!("komodo_test_{name}"));
  db.drop().await.expect("Failed to empty the test database");
  db
}

/// A [live_database] with Komodo's collections and indexes, and
/// thousands of Updates of Builds and Repos: enough for the query
/// planner to choose between the indexes as on a real install.
pub async fn live_updates(name: &str) -> Database {
  let db = live_database(name).await;
  let client = database::Client::from_database(db.clone())
    .await
    .expect("Failed to create the collections");
  let operations = [
    Operation::RunBuild,
    Operation::CancelBuild,
    Operation::UpdateBuild,
    Operation::CloneRepo,
    Operation::PullRepo,
    Operation::BuildRepo,
  ];
  let updates = (0..6000).map(|i: i64| Update {
    target: if i % 2 == 0 {
      ResourceTarget::Build(format!("b{}", i % 40))
    } else {
      ResourceTarget::Repo(format!("r{}", i % 40))
    },
    operation: operations[(i % 6) as usize],
    start_ts: i,
    status: UpdateStatus::Complete,
    success: i % 7 != 0,
    version: Version {
      major: 1,
      minor: (i % 5) as i32,
      patch: 0,
    },
    ..Default::default()
  });
  client
    .updates
    .insert_many(updates)
    .await
    .expect("Failed to insert the Updates");
  db
}

/// The index the server's query planner reads `filter` sorted by
/// `sort` along, on the `collection`. None when its plan scans the
/// collection, or sorts in memory.
pub async fn planned_index(
  db: &Database,
  collection: &str,
  filter: Document,
  sort: Document,
) -> Option<String> {
  let explain = db
    .run_command(doc! {
      "explain": { "find": collection, "filter": filter, "sort": sort },
      "verbosity": "queryPlanner",
    })
    .await
    .expect("Failed to explain the query");
  let winning = explain
    .get_document("queryPlanner")
    .and_then(|planner| planner.get_document("winningPlan"))
    .expect("No winning plan in the explain");
  // The slot based engine nests the stages under `queryPlan`.
  let plan = winning.get_document("queryPlan").unwrap_or(winning);
  let mut stages = Vec::new();
  collect_stages(plan, &mut stages);
  if stages.iter().any(|(stage, _)| stage == "SORT") {
    return None;
  }
  stages.into_iter().find_map(|(stage, index)| {
    (stage == "IXSCAN").then_some(index)?
  })
}

/// The run index of the Updates.
pub const RUN_INDEX: &str =
  "target.type_1_target.id_1_operation_1_start_ts_-1";

fn collect_stages(
  plan: &Document,
  stages: &mut Vec<(String, Option<String>)>,
) {
  stages.push((
    plan.get_str("stage").unwrap_or_default().to_string(),
    plan.get_str("indexName").ok().map(str::to_string),
  ));
  if let Ok(input) = plan.get_document("inputStage") {
    collect_stages(input, stages);
  }
  if let Ok(inputs) = plan.get_array("inputStages") {
    for input in inputs.iter().filter_map(|input| input.as_document())
    {
      collect_stages(input, stages);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn index_use_is_told_from_a_scan() {
    let run = doc! {
      "target.type": "Build",
      "target.id": "b",
      "operation": "RunBuild",
      "success": true,
    };
    let latest = doc! { "start_ts": -1 };
    assert!(serves::<Update>(&run, &latest));
    // Read the other way along the same index.
    assert!(serves::<Update>(&run, &doc! { "start_ts": 1 }));
    // The embedded document as a whole matches no index key.
    let embedded = doc! {
      "target": { "type": "Build", "id": "b" },
      "operation": "RunBuild",
    };
    assert!(!serves::<Update>(&embedded, &doc! { "_id": -1 }));
    // A range is no equality.
    assert!(!serves::<Update>(
      &doc! { "target.type": { "$ne": "Build" } },
      &latest
    ));
    // A prefix of a compound index, without a sort.
    assert!(serves::<Update>(
      &doc! { "target.type": "Server", "target.id": "s" },
      &Document::new()
    ));
    // `$in` merges.
    assert!(serves::<Update>(
      &doc! {
        "target.type": "Repo",
        "target.id": "r",
        "operation": { "$in": ["CloneRepo", "PullRepo"] },
      },
      &latest
    ));
  }
}
