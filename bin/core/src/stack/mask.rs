//! Masks secret values in the Stack file contents on the Stack info
//! (`deployed_contents`, `remote_contents`, `remote_errors`,
//! `deployed_config`) for users without Write on the Stack. The UI
//! defined `config.file_contents` and the environment are masked like
//! every resource's config contents
//! ([crate::resource::contents::mask_config]).
//!
//! The files can hold secrets in plaintext: the compose file Komodo
//! writes for a UI defined Stack, the env file Komodo writes (when it
//! is tracked in `additional_env_files`), or anything in a repo / on
//! the host. Every secret (secret Variables and the Core config
//! secrets) is replaced with `<SECRET_NAME>`, the same placeholder the
//! interpolator's secret replacers put in logs.
//!
//! The contents are stored encrypted ([crate::resource::contents]),
//! opened when a Stack is returned to a user who may see them, and
//! masked for one without Write (see [stack_contents_for_access]). Users with Write see (and edit, then
//! write back with WriteStackFileContents) the real files, and
//! DeployStackIfChanged and the Sync deploy check compare the real
//! deployed contents with the real remote contents.
//!
//! The logs Periphery returns for Stack executions (like the
//! 'Compose Config' log of a deploy, the whole resolved compose
//! config) are masked before they are stored on the Update, which
//! every user with Read on the Stack can see (see
//! [crate::helpers::mask::mask_logs]); the ones quoting file contents
//! are hidden from users without Write or Inspect when read
//! ([crate::helpers::update::mask_update_for_access]).
//!
//! Masking replaces the secret values Core knows now. After a secret
//! is rotated, contents still holding the old value (the deployed
//! contents, and the env file Komodo wrote, until the Stack is
//! redeployed) show it to users without Write.
//!
//! Masking only covers the secrets Core knows about, so the contents
//! on the info are only returned to users with Write or Inspect on
//! the Stack, see [crate::helpers::contents].

use komodo_client::entities::{
  stack::{Stack, StackInfo},
  user::User,
};

use crate::{
  helpers::{
    contents::{
      FileContentsAccess, FileContentsPermits,
      strip_stack_info_contents, user_file_contents_access,
    },
    mask::SecretMasker,
  },
  resource::contents::open_info,
};

/// Opens the Stack file contents for an api response: as they are
/// for admins and users with Write on the Stack, masked for a user
/// with Inspect, and removed for a user with neither
/// ([stack_contents_for_access]).
pub async fn mask_stack_for_user(
  stack: &mut Stack,
  user: &User,
) -> anyhow::Result<()> {
  let access = if user.admin {
    FileContentsAccess::Write
  } else {
    user_file_contents_access::<Stack>(user, &stack.id).await?
  };
  stack_contents_for_access(stack, access, &mut None).await
}

/// For full Stack lists: the same as [mask_stack_for_user], with the
/// permissions loaded once for the list.
pub async fn mask_stack_list_for_user(
  stacks: &mut [Stack],
  user: &User,
) -> anyhow::Result<()> {
  if stacks.is_empty() {
    return Ok(());
  }
  let mut masker = None;
  if user.admin {
    for stack in stacks {
      stack_contents_for_access(
        stack,
        FileContentsAccess::Write,
        &mut masker,
      )
      .await?;
    }
    return Ok(());
  }
  let mut permits = FileContentsPermits::load::<Stack>(user).await?;
  for stack in stacks {
    let access = permits.access::<Stack>(stack).await?;
    stack_contents_for_access(stack, access, &mut masker).await?;
  }
  Ok(())
}

/// The (encrypted) Stack info contents for a user with `access`, what
/// GetStack and ListFullStacks return: for Write opened; for Inspect
/// opened and masked; for anyone else removed. The config contents
/// (the environment and `config.file_contents`) are masked without
/// Write by the generic helper
/// ([crate::resource::contents::config_contents_for_access]). The
/// masker is loaded on first use into `masker`, so a list loads it
/// once, and only when a Stack needs it.
pub async fn stack_contents_for_access(
  stack: &mut Stack,
  access: FileContentsAccess,
  masker: &mut Option<SecretMasker>,
) -> anyhow::Result<()> {
  match access {
    FileContentsAccess::Write => {
      open_info::<Stack>(&stack.id, &mut stack.info)
    }
    FileContentsAccess::Inspect => {
      open_info::<Stack>(&stack.id, &mut stack.info);
      let masker = match masker {
        Some(masker) => masker,
        None => masker.insert(SecretMasker::load().await?),
      };
      mask_stack_info(masker, &mut stack.info);
    }
    FileContentsAccess::None => {
      strip_stack_info_contents(&mut stack.info)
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

  /// K2-10: what GetStack / ListFullStacks return of the (sealed)
  /// cached contents, by access: opened for Write, opened and masked
  /// for Inspect, removed for anyone else; the config contents
  /// masked without Write.
  #[tokio::test]
  async fn stack_contents_by_access() {
    crate::encryption::init_test_keys();
    let id = "65f0c0ffee65f0c0ffee65f1";
    let file = |path: &str| FileContents {
      path: path.to_string(),
      contents: String::from("DB_PASSWORD=hunter2\n"),
    };
    let info = || StackInfo {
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
    let mut sealed = Stack {
      id: id.to_string(),
      info: info(),
      ..Default::default()
    };
    sealed.config.file_contents =
      String::from("DB_PASSWORD=hunter2\n");
    crate::resource::contents::seal_info::<Stack>(
      id,
      &mut sealed.info,
    )
    .unwrap();
    let json = |info: &StackInfo| serde_json::to_value(info).unwrap();
    let leaks = |stack: &Stack| {
      serde_json::to_string(stack).unwrap().contains("hunter2")
    };
    // Loaded already: no database needed.
    let loaded = || Some(masker(&[("DB_PASSWORD", "hunter2")]));

    // What GetStack does: the info by access, the config contents
    // masked without Write.
    async fn respond(
      stack: &mut Stack,
      access: FileContentsAccess,
      masker: &mut Option<SecretMasker>,
    ) {
      stack_contents_for_access(stack, access, masker)
        .await
        .unwrap();
      crate::resource::contents::config_contents_for_access::<Stack>(
        &mut stack.config,
        access == FileContentsAccess::Write,
        masker,
      )
      .await
      .unwrap();
    }

    let mut stack = sealed.clone();
    respond(&mut stack, FileContentsAccess::Write, &mut None).await;
    assert_eq!(json(&stack.info), json(&info()));
    assert_eq!(stack.config.file_contents, "DB_PASSWORD=hunter2\n");

    let mut stack = sealed.clone();
    respond(&mut stack, FileContentsAccess::Inspect, &mut loaded())
      .await;
    let mut masked = info();
    mask_stack_info(&loaded().unwrap(), &mut masked);
    assert_eq!(json(&stack.info), json(&masked));
    assert_eq!(
      stack.config.file_contents,
      "DB_PASSWORD=<DB_PASSWORD>\n"
    );
    assert!(!leaks(&stack));

    let mut stack = sealed.clone();
    respond(&mut stack, FileContentsAccess::None, &mut loaded())
      .await;
    let mut stripped = sealed.info.clone();
    strip_stack_info_contents(&mut stripped);
    assert_eq!(json(&stack.info), json(&stripped));
    assert!(stack.info.deployed_contents.is_none());
    assert!(stack.info.deployed_config.is_none());
    assert_eq!(
      stack.config.file_contents,
      "DB_PASSWORD=<DB_PASSWORD>\n"
    );
    assert!(!leaks(&stack));
  }
}
