use mogh_auth_client::openapi::MoghAuthApi;
use utoipa::OpenApi;

use crate::{
  api::{
    execute::openapi::KomodoExecuteApi, read::openapi::KomodoReadApi,
    terminal::ExecuteTerminalBody, write::openapi::KomodoWriteApi,
  },
  entities::user::User,
};

/// The Komodo Core http api, served as the API docs (`/docs`): the
/// request apis, and the two endpoints of their own the clients call.
#[derive(OpenApi)]
#[openapi(
  paths(get_user, execute_terminal),
  nest(
    (path = "/auth", api = MoghAuthApi),
    (path = "/read", api = KomodoReadApi),
    (path = "/execute", api = KomodoExecuteApi),
    (path = "/write", api = KomodoWriteApi),
  ),
)]
pub struct KomodoApi;

#[utoipa::path(
  get,
  path = "/user",
  description = "Gets the user the request authenticates as (with a jwt, an api key or a signing key).",
  responses(
    (status = 200, description = "The user", body = User),
  ),
)]
pub fn get_user() {}

#[utoipa::path(
  post,
  path = "/terminal/execute",
  description = "Runs `command` on a Terminal of the `target`, created with `init` when it doesn't exist yet, \
    and streams its output back as text while it runs. Requires the Terminal permission on the target. \
    When the command finishes, the last line of the stream is `__KOMODO_EXIT_CODE:<code>` (eg. \
    `__KOMODO_EXIT_CODE:0`, see `KOMODO_EXIT_CODE`): a stream which ends without it means the terminal \
    exited before the command finished (eg. the command was `exit`).",
  request_body(content = ExecuteTerminalBody),
  responses(
    (
      status = 200,
      description = "The command's output, streamed as it runs, then the `__KOMODO_EXIT_CODE:<code>` line",
      content_type = "text/plain",
      body = String,
    ),
  ),
)]
pub fn execute_terminal() {}

#[cfg(test)]
mod tests {
  use super::*;

  /// The two endpoints the clients call besides the request apis
  /// are in the served API docs, with their bodies.
  #[test]
  fn user_and_terminal_execute_are_documented() {
    let api = serde_json::to_value(KomodoApi::openapi()).unwrap();
    let paths = &api["paths"];
    let user = &paths["/user"]["get"];
    assert_eq!(
      user["responses"]["200"]["content"]["application/json"]["schema"]
        ["$ref"],
      "#/components/schemas/User",
      "{user:#}"
    );
    let execute = &paths["/terminal/execute"]["post"];
    assert_eq!(
      execute["requestBody"]["content"]["application/json"]["schema"]
        ["$ref"],
      "#/components/schemas/ExecuteTerminalBody",
      "{execute:#}"
    );
    let ok = &execute["responses"]["200"];
    assert!(ok["content"]["text/plain"].is_object(), "{ok:#}");
    assert!(
      execute["description"]
        .as_str()
        .unwrap()
        .contains("__KOMODO_EXIT_CODE:<code>")
    );
    // The schemas they name are in the document.
    let schemas = &api["components"]["schemas"];
    assert!(schemas["User"].is_object());
    assert!(schemas["ExecuteTerminalBody"].is_object());
    // The nested apis are still there.
    assert!(paths["/read/GetVersion"]["post"].is_object());
  }
}
