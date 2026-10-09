//! Masks secret values in the Stack file contents on the Stack info
//! (`deployed_contents`, `remote_contents`, `remote_errors`,
//! `deployed_config`), and in the UI defined `config.file_contents`,
//! for users without Write on the Stack.
//!
//! The files can hold secrets in plaintext: the compose file Komodo
//! writes for a UI defined Stack, the env file Komodo writes (when it
//! is tracked in `additional_env_files`), or anything in a repo / on
//! the host. Every secret (secret Variables and the Core config
//! secrets) is replaced with `<SECRET_NAME>`, the same placeholder the
//! interpolator's secret replacers put in logs.
//!
//! The contents are stored as read, and masked when a Stack is
//! returned to a user without Write (see [mask_stack_for_user],
//! [mask_stack_list_for_user]). Users with Write see (and edit, then
//! write back with WriteStackFileContents) the real files, and
//! DeployStackIfChanged and the Sync deploy check compare the real
//! deployed contents with the real remote contents.
//!
//! The logs Periphery returns for Stack executions (like the
//! 'Compose Config' log of a deploy, the whole resolved compose
//! config) are masked before they are stored on the Update, which
//! every user with Read on the Stack can see (see
//! [crate::helpers::mask::mask_logs]).
//!
//! Masking replaces the secret values Core knows now. After a secret
//! is rotated, contents still holding the old value (the deployed
//! contents, and the env file Komodo wrote, until the Stack is
//! redeployed) show it to users without Write.

use komodo_client::entities::{
  permission::PermissionLevel,
  stack::{Stack, StackInfo},
  user::User,
};

use crate::{
  helpers::mask::SecretMasker,
  permission::get_user_permission_on_resource,
};

/// Masks the Stack file contents for a user without Write on the
/// Stack. Admins and users with Write see them as they are.
pub async fn mask_stack_for_user(
  stack: &mut Stack,
  user: &User,
) -> anyhow::Result<()> {
  if user.admin
    || get_user_permission_on_resource::<Stack>(user, &stack.id)
      .await?
      .level
      >= PermissionLevel::Write
  {
    return Ok(());
  }
  let masker = SecretMasker::load().await?;
  mask_stack_info(&masker, &mut stack.info);
  stack.config.file_contents =
    masker.mask(&stack.config.file_contents);
  Ok(())
}

/// For full Stack lists: the file contents on the info stay as they
/// are for admins, and are masked for everyone else (without looking
/// up the permissions on each Stack), like the config secrets.
/// The `config.file_contents`, which a user with Write can send back
/// in an update, are masked for users without Write, the permissions
/// only looked up for the Stacks whose contents hold a secret.
pub async fn mask_stack_list_for_user(
  stacks: &mut [Stack],
  user: &User,
) -> anyhow::Result<()> {
  if user.admin || stacks.is_empty() {
    return Ok(());
  }
  let masker = SecretMasker::load().await?;
  for stack in stacks {
    mask_stack_info(&masker, &mut stack.info);
    let file_contents = masker.mask(&stack.config.file_contents);
    if file_contents != stack.config.file_contents
      && get_user_permission_on_resource::<Stack>(user, &stack.id)
        .await?
        .level
        < PermissionLevel::Write
    {
      stack.config.file_contents = file_contents;
    }
  }
  Ok(())
}

/// Masks the file contents on the Stack info,
/// and the resolved compose config.
pub fn mask_stack_info(masker: &SecretMasker, info: &mut StackInfo) {
  if masker.is_empty() {
    return;
  }
  for file in info.deployed_contents.iter_mut().flatten() {
    file.contents = masker.mask(&file.contents);
  }
  for file in info.remote_contents.iter_mut().flatten() {
    file.contents = masker.mask(&file.contents);
  }
  // A parse error can quote the file.
  for file in info.remote_errors.iter_mut().flatten() {
    file.contents = masker.mask(&file.contents);
  }
  if let Some(config) = &mut info.deployed_config {
    *config = masker.mask(config);
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    FileContents, stack::StackRemoteFileContents,
  };

  use super::*;

  fn masker(secrets: &[(&str, &str)]) -> SecretMasker {
    SecretMasker::new(
      &secrets
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect(),
    )
  }

  #[test]
  fn masks_all_stack_info_contents() {
    let masker = masker(&[("DB_PASSWORD", "hunter2")]);
    let file = |path: &str| FileContents {
      path: path.to_string(),
      contents: String::from("DB_PASSWORD=hunter2\n"),
    };
    let mut info = StackInfo {
      deployed_contents: Some(vec![file("compose.yaml")]),
      remote_contents: Some(vec![StackRemoteFileContents {
        path: String::from(".env"),
        contents: String::from("DB_PASSWORD=hunter2\n"),
        ..Default::default()
      }]),
      remote_errors: Some(vec![file("bad.yaml")]),
      deployed_config: Some(String::from("DB_PASSWORD: hunter2\n")),
      ..Default::default()
    };
    mask_stack_info(&masker, &mut info);
    let masked = "DB_PASSWORD=<DB_PASSWORD>\n";
    assert_eq!(info.deployed_contents.unwrap()[0].contents, masked);
    assert_eq!(info.remote_contents.unwrap()[0].contents, masked);
    assert_eq!(info.remote_errors.unwrap()[0].contents, masked);
    assert_eq!(
      info.deployed_config.unwrap(),
      "DB_PASSWORD: <DB_PASSWORD>\n"
    );
  }
}
