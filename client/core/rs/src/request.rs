use anyhow::{Context, anyhow};
use mogh_auth_client::api::{
  login::MoghAuthLoginRequest, manage::MoghAuthManageRequest,
};
use mogh_error::deserialize_error;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
  KomodoClient,
  api::{
    execute::KomodoExecuteRequest, read::KomodoReadRequest,
    write::KomodoWriteRequest,
  },
};

impl KomodoClient {
  #[cfg(not(feature = "blocking"))]
  pub async fn auth_login<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + MoghAuthLoginRequest,
    T::Response: DeserializeOwned,
  {
    self
      .post(
        "/auth/login",
        json!({
          "type": T::req_type(),
          "params": request
        }),
      )
      .await
  }

  #[cfg(feature = "blocking")]
  pub fn auth_login<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + MoghAuthLoginRequest,
    T::Response: DeserializeOwned,
  {
    self.post(
      "/auth/login",
      json!({
        "type": T::req_type(),
        "params": request
      }),
    )
  }

  #[cfg(not(feature = "blocking"))]
  pub async fn auth_manage<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + MoghAuthManageRequest,
    T::Response: DeserializeOwned,
  {
    self
      .post(
        "/auth/manage",
        json!({
          "type": T::req_type(),
          "params": request
        }),
      )
      .await
  }

  #[cfg(feature = "blocking")]
  pub fn auth_manage<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + MoghAuthManageRequest,
    T::Response: DeserializeOwned,
  {
    self.post(
      "/auth/manage",
      json!({
        "type": T::req_type(),
        "params": request
      }),
    )
  }

  #[cfg(not(feature = "blocking"))]
  pub async fn read<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + KomodoReadRequest,
    T::Response: DeserializeOwned,
  {
    self
      .post(
        "/read",
        json!({
          "type": T::req_type(),
          "params": request
        }),
      )
      .await
  }

  #[cfg(feature = "blocking")]
  pub fn read<T>(&self, request: T) -> anyhow::Result<T::Response>
  where
    T: Serialize + KomodoReadRequest,
    T::Response: DeserializeOwned,
  {
    self.post(
      "/read",
      json!({
        "type": T::req_type(),
        "params": request
      }),
    )
  }

  #[cfg(not(feature = "blocking"))]
  pub async fn write<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + KomodoWriteRequest,
    T::Response: DeserializeOwned,
  {
    self
      .post(
        "/write",
        json!({
          "type": T::req_type(),
          "params": request
        }),
      )
      .await
  }

  #[cfg(feature = "blocking")]
  pub fn write<T>(&self, request: T) -> anyhow::Result<T::Response>
  where
    T: Serialize + KomodoWriteRequest,
    T::Response: DeserializeOwned,
  {
    self.post(
      "/write",
      json!({
        "type": T::req_type(),
        "params": request
      }),
    )
  }

  #[cfg(not(feature = "blocking"))]
  pub async fn execute<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: Serialize + KomodoExecuteRequest,
    T::Response: DeserializeOwned,
  {
    self
      .post(
        "/execute",
        json!({
          "type": T::req_type(),
          "params": request
        }),
      )
      .await
  }

  #[cfg(feature = "blocking")]
  pub fn execute<T>(&self, request: T) -> anyhow::Result<T::Response>
  where
    T: Serialize + KomodoExecuteRequest,
    T::Response: DeserializeOwned,
  {
    self.post(
      "/execute",
      json!({
        "type": T::req_type(),
        "params": request
      }),
    )
  }

  #[cfg(not(feature = "blocking"))]
  async fn post<
    B: Serialize + std::fmt::Debug,
    R: DeserializeOwned,
  >(
    &self,
    endpoint: &str,
    body: B,
  ) -> anyhow::Result<R> {
    let req = self
      .reqwest
      .post(format!("{}{endpoint}", self.address))
      .header("x-api-key", &self.key)
      .header("x-api-secret", &self.secret)
      .header("content-type", "application/json")
      .json(&body);
    let res =
      req.send().await.context("failed to reach Komodo API")?;
    let status = res.status();
    if status.is_success() {
      let body = res
        .text()
        .await
        .context("failed to read response body")
        .context(status)?;
      parse_success_body(&body).context(status)
    } else {
      match res.text().await {
        Ok(res) => Err(deserialize_error(res).context(status)),
        Err(e) => Err(anyhow!("{e:?}").context(status)),
      }
    }
  }

  #[cfg(feature = "blocking")]
  fn post<B: Serialize + std::fmt::Debug, R: DeserializeOwned>(
    &self,
    endpoint: &str,
    body: B,
  ) -> anyhow::Result<R> {
    let req = self
      .reqwest
      .post(format!("{}{endpoint}", self.address))
      .header("x-api-key", &self.key)
      .header("x-api-secret", &self.secret)
      .header("content-type", "application/json")
      .json(&body);
    let res = req.send().context("failed to reach Komodo API")?;
    let status = res.status();
    if status.is_success() {
      let body = res
        .text()
        .context("failed to read response body")
        .context(status)?;
      parse_success_body(&body).context(status)
    } else {
      match res.text() {
        Ok(res) => Err(deserialize_error(res).context(status)),
        Err(e) => Err(anyhow!("{e:?}").context(status)),
      }
    }
  }
}

/// Parses a successful response body. The error for one which
/// doesn't parse (eg. a Core of another version) leaves out the
/// values of the body: serde quotes them in its message
/// (`invalid type: string "..."`), and they may be tokens or
/// secrets which then end up in logs.
fn parse_success_body<R: DeserializeOwned>(
  body: &str,
) -> anyhow::Result<R> {
  serde_json::from_str(body).map_err(|e| {
    success_body_error(&e, body)
      .context("failed to deserialize response body")
  })
}

/// How much of a successful non json body the error keeps.
const BODY_PREVIEW_CHARS: usize = 200;

fn success_body_error(
  e: &serde_json::Error,
  body: &str,
) -> anyhow::Error {
  use serde_json::error::Category;
  let message = e.to_string();
  // The field of these comes from the type, not the body.
  let field = ["missing field `", "duplicate field `"]
    .into_iter()
    .find_map(|wording| {
      let rest = message.strip_prefix(wording)?;
      let end = rest.find('`')?;
      Some(format!("{wording}{}`", &rest[..end]))
    });
  let description = field.unwrap_or_else(|| {
    match e.classify() {
      Category::Io => "io error",
      Category::Syntax => "invalid json",
      Category::Data => "unexpected value",
      Category::Eof => "unexpected end of body",
    }
    .to_string()
  });
  let location = format!(
    "{description} at line {} column {}",
    e.line(),
    e.column()
  );
  let trimmed = body.trim_start();
  if trimmed.is_empty()
    || trimmed.starts_with(['{', '[', '"'])
    || e.classify() == Category::Data
  {
    return anyhow!(
      "{location} ({} bytes). Is Komodo Core the same version as this client?",
      body.len()
    );
  }
  // Not json at all, eg. the page of a proxy.
  let preview = match body.char_indices().nth(BODY_PREVIEW_CHARS) {
    Some((end, _)) => format!("{}...", &body[..end]),
    None => body.to_string(),
  };
  anyhow!("{location} | body: {preview}")
}

#[cfg(test)]
mod tests {
  use serde::Deserialize;

  use super::*;

  #[derive(Debug, Deserialize)]
  #[allow(dead_code)]
  struct Response {
    jwt: u64,
    user_id: String,
  }

  fn error(body: &str) -> String {
    format!("{:#}", parse_success_body::<Response>(body).unwrap_err())
  }

  #[test]
  fn parse_errors_leave_out_the_values_of_the_body() {
    let message =
      error(r#"{"jwt": "secret-token-value", "user_id": "1"}"#);
    assert!(!message.contains("secret-token-value"), "{message}");
    assert!(message.contains("unexpected value"), "{message}");
    let message = error(r#"{"jwt": 1, "user_id": 12345678}"#);
    assert!(!message.contains("12345678"), "{message}");
  }

  #[test]
  fn parse_errors_keep_the_missing_field() {
    let message = error(r#"{"jwt": 1}"#);
    assert!(message.contains("missing field `user_id`"), "{message}");
  }

  #[test]
  fn parse_errors_preview_bodies_which_are_not_json() {
    let message = error("<html>Bad Gateway</html>");
    assert!(message.contains("body: <html>Bad Gateway"), "{message}");
    let message = error(&"x".repeat(1000));
    assert!(message.ends_with("..."), "{message}");
    assert!(message.len() < 400, "{message}");
  }

  #[test]
  fn parsed_bodies_come_back() {
    let res =
      parse_success_body::<Response>(r#"{"jwt": 1, "user_id": "a"}"#)
        .unwrap();
    assert_eq!(res.jwt, 1);
    assert_eq!(res.user_id, "a");
  }
}
