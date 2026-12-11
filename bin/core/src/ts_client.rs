use anyhow::{Context, anyhow};
use axum::{
  Router,
  extract::Path,
  http::{HeaderMap, HeaderValue},
  routing::get,
};
use mogh_error::AddStatusCodeError;
use reqwest::StatusCode;
use serde::Deserialize;
use tokio::fs;

use crate::config::core_config;

pub fn router() -> Router {
  Router::new().route("/{path}", get(serve_client_file))
}

/// What ui/fix_public_client.mjs writes to the ui's `client/` folder
/// (kept in step by the test below): the client's own modules, bundled,
/// and mogh_auth_client's modules served beside them for the client's
/// type declarations (`./mogh_auth_client.<module>.js`), so neither an
/// Action run nor `deno check` reaches the npm registry.
const ALLOWED_FILES: &[&str] = &[
  "lib.js",
  "lib.d.ts",
  "types.js",
  "types.d.ts",
  "responses.js",
  "responses.d.ts",
  "terminal.js",
  "terminal.d.ts",
  "mogh_auth_client.lib.js",
  "mogh_auth_client.lib.d.ts",
  "mogh_auth_client.passkey.js",
  "mogh_auth_client.passkey.d.ts",
  "mogh_auth_client.request.js",
  "mogh_auth_client.request.d.ts",
  "mogh_auth_client.responses.js",
  "mogh_auth_client.responses.d.ts",
  "mogh_auth_client.signature.js",
  "mogh_auth_client.signature.d.ts",
  "mogh_auth_client.tokens.js",
  "mogh_auth_client.tokens.d.ts",
  "mogh_auth_client.types.js",
  "mogh_auth_client.types.d.ts",
];

#[derive(Deserialize)]
struct FilePath {
  path: String,
}

#[axum::debug_handler]
async fn serve_client_file(
  Path(FilePath { path }): Path<FilePath>,
) -> mogh_error::Result<(HeaderMap, String)> {
  if !ALLOWED_FILES.contains(&path.as_str()) {
    return Err(
      anyhow!("File {path} not found.")
        .status_code(StatusCode::NOT_FOUND),
    );
  }

  let contents = fs::read_to_string(format!(
    "{}/client/{path}",
    core_config().ui_path
  ))
  .await
  .with_context(|| format!("Failed to read file: {path}"))?;

  let mut headers = HeaderMap::new();

  if path.ends_with(".js") {
    headers.insert(
      "X-TypeScript-Types",
      HeaderValue::from_str(&format!(
        "/client/{}",
        path.replace(".js", ".d.ts")
      ))
      .context("?? Invalid Header Value")?,
    );
  }

  Ok((headers, contents))
}

#[cfg(test)]
mod tests {
  use std::collections::BTreeSet;

  use super::*;

  /// Core serves exactly the files of the bundled client in
  /// ui/public/client. A mogh_auth_client release can add a module
  /// (as `signature` was, with signing keys), which the client's
  /// declarations import: while Core answers 404 for it, the types it
  /// declares are unresolved, so `deno check` misses type errors in
  /// scripts using them (`Cannot find module` with `--all`).
  #[test]
  fn allowed_files_are_the_bundled_client() {
    let dir =
      concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/public/client");
    let bundled = std::fs::read_dir(dir)
      .unwrap()
      .map(|entry| entry.unwrap().file_name().into_string().unwrap())
      .filter(|file| file.ends_with(".js") || file.ends_with(".d.ts"))
      .collect::<BTreeSet<_>>();
    let allowed = ALLOWED_FILES
      .iter()
      .map(|file| file.to_string())
      .collect::<BTreeSet<_>>();
    assert_eq!(allowed.len(), ALLOWED_FILES.len(), "listed twice");
    assert_eq!(
      allowed, bundled,
      "ALLOWED_FILES and ui/public/client differ"
    );
  }
}
