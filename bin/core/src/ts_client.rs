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
/// (keep the two in step): the client's own modules, bundled, and
/// mogh_auth_client's modules served beside them for the client's type
/// declarations (`./mogh_auth_client.<module>.js`), so neither an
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
