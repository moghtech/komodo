use anyhow::Context;
use axum::{Extension, Router, routing::post};
use komodo_client::{api::terminal::*, entities::user::User};
use mogh_error::Json;

use crate::{
  auth::authenticated,
  helpers::{status::marked_status, terminal::setup_target_for_user},
};

pub fn router() -> Router {
  authenticated::<true>(
    Router::new().route("/execute", post(execute_terminal)),
  )
}

// =================
//  ExecuteTerminal
// =================

#[instrument(
  name = "ExecuteTerminal",
  skip_all,
  fields(
    operator = user.id,
    target,
    terminal,
    init = format!("{init:?}")
  )
)]
async fn execute_terminal(
  Extension(user): Extension<User>,
  Json(ExecuteTerminalBody {
    target,
    terminal,
    command,
    init,
  }): Json<ExecuteTerminalBody>,
) -> mogh_error::Result<axum::body::Body> {
  info!(
    "TERMINAL EXECUTE REQUEST | USER: {} ({})",
    user.username, user.id
  );

  let (target, terminal, periphery) =
    setup_target_for_user(target, terminal, init, &user)
      .await
      .map_err(|e| marked_status(e.into()))?;

  let stream = periphery
    .execute_terminal(target, terminal, command)
    .await
    .context("Failed to execute command on Terminal")?;

  Ok(axum::body::Body::from_stream(stream))
}
