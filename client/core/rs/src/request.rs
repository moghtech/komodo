use anyhow::{Context, anyhow};
use mogh_auth_client::{
  api::{login::MoghAuthLoginRequest, manage::MoghAuthManageRequest},
  request::SignedPost,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
  Credentials, KomodoClient,
  api::{
    execute::KomodoExecuteRequest, read::KomodoReadRequest,
    write::KomodoWriteRequest,
  },
};

/// The most a response of Core is read, successful or not: large
/// enough for any (eg. a full TOML export, long container logs), it
/// bounds what a broken or hostile server can make the client hold.
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024 * 1024;

impl KomodoClient {
  /// Calls the login api (`/auth/login`).
  ///
  /// ⚠️ Only logins which complete in one request: a login with a
  /// second factor (`LoginLocalUser` answering `Totp` / `Passkey`)
  /// keeps the pending login in the session, which the next step
  /// (`CompleteTotpLogin`, ...) needs: the default reqwest client
  /// keeps no cookies. Give the client one which does
  /// ([Self::set_reqwest], reqwest's `cookies` feature with
  /// `cookie_store(true)`) for those.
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

  /// Calls the login api (`/auth/login`), see the async
  /// `auth_login` for the logins with a second factor.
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

  /// A request signed with the client's signing key, for
  /// mogh_auth_client's `signed_post` to send: the JSON body,
  /// serialized once and sent exactly as signed, signed right before
  /// each attempt for the client's host and `endpoint` (the path Core
  /// receives).
  fn signed_post<'a>(
    &self,
    keys: &'a mogh_pki::EncodedKeyPair,
    host: &str,
    endpoint: &str,
    body: &impl Serialize,
  ) -> anyhow::Result<SignedPost<'a>> {
    let mut post = SignedPost::new(
      &format!("{}{endpoint}", self.address),
      keys,
      body,
    )
    .context("Failed to prepare the signed request")?;
    post.host = host.to_string();
    post.path_and_query = endpoint.to_string();
    Ok(post)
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
    let (key, secret) = match &self.credentials {
      Credentials::ApiKey { key, secret } => (key, secret),
      Credentials::SigningKey { keys, host } => {
        // Signed anew and sent once more when Core refused the
        // timestamp (a slow connect), see `signed_post`.
        let post = self.signed_post(keys, host, endpoint, &body)?;
        return mogh_auth_client::request::signed_post(
          &self.reqwest,
          &post,
          MAX_RESPONSE_BYTES,
        )
        .await;
      }
    };
    let req = self
      .reqwest
      .post(format!("{}{endpoint}", self.address))
      .header("x-api-key", key)
      .header("x-api-secret", secret)
      .header("content-type", "application/json")
      .json(&body);
    let res =
      req.send().await.context("failed to reach Komodo API")?;
    let status = res.status();
    if status.is_redirection() {
      return Err(redirect_error(res.headers()).context(status));
    }
    // Read up to the limit, the status the outermost context of an
    // error ([error_status]), and a body which doesn't parse (eg.
    // from a Core of another version) leaves its values out of the
    // error: they may be tokens or secrets, which end up in logs.
    mogh_auth_client::request::json_response(res, MAX_RESPONSE_BYTES)
      .await
  }

  #[cfg(feature = "blocking")]
  fn post<B: Serialize + std::fmt::Debug, R: DeserializeOwned>(
    &self,
    endpoint: &str,
    body: B,
  ) -> anyhow::Result<R> {
    let (key, secret) = match &self.credentials {
      Credentials::ApiKey { key, secret } => (key, secret),
      Credentials::SigningKey { keys, host } => {
        let post = self.signed_post(keys, host, endpoint, &body)?;
        return mogh_auth_client::request::blocking::signed_post(
          &self.reqwest,
          &post,
          MAX_RESPONSE_BYTES,
        );
      }
    };
    let req = self
      .reqwest
      .post(format!("{}{endpoint}", self.address))
      .header("x-api-key", key)
      .header("x-api-secret", secret)
      .header("content-type", "application/json")
      .json(&body);
    let res = req.send().context("failed to reach Komodo API")?;
    let status = res.status();
    if status.is_redirection() {
      return Err(redirect_error(res.headers()).context(status));
    }
    // See the async post.
    mogh_auth_client::request::blocking::json_response(
      res,
      MAX_RESPONSE_BYTES,
    )
  }
}

/// The error for a redirect, which the client doesn't follow: the api
/// key goes with every request, and would go to wherever it points.
fn redirect_error(
  headers: &reqwest::header::HeaderMap,
) -> anyhow::Error {
  match headers
    .get(reqwest::header::LOCATION)
    .and_then(|location| location.to_str().ok())
  {
    Some(location) => anyhow!(
      "Komodo API answered with a redirect to '{location}', which the client doesn't follow. \
      Use the address it points to (eg. https)"
    ),
    None => anyhow!(
      "Komodo API answered with a redirect, which the client doesn't follow"
    ),
  }
}

/// The http status Core (or a proxy in front of it) answered a failed
/// request of the client with, eg. `404` for something which doesn't
/// exist. `None` when the request got no answer, or the error isn't
/// one of the client's.
pub fn error_status(e: &anyhow::Error) -> Option<u16> {
  e.downcast_ref::<reqwest::StatusCode>()
    .map(|status| status.as_u16())
}

#[cfg(test)]
mod tests {
  use mogh_error::deserialize_error;

  use super::*;

  #[test]
  fn error_status_reads_the_answer_status() {
    let not_found = deserialize_error(String::from(
      r#"{"error":"no variable found","trace":[]}"#,
    ))
    .context(reqwest::StatusCode::NOT_FOUND)
    .context("Failed to get the variable");
    assert_eq!(error_status(&not_found), Some(404));
    assert_eq!(
      error_status(&anyhow!("failed to reach Komodo API")),
      None
    );
  }
}
