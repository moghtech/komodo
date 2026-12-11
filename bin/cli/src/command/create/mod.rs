use anyhow::{Context as _, anyhow};
use komodo_client::entities::{
  config::cli::args::create::CreateCommand, komodo_timestamp,
};

mod api_key;
mod onboarding_key;
mod signing_key;

pub async fn handle(command: &CreateCommand) -> anyhow::Result<()> {
  match command {
    CreateCommand::ApiKey(api_key) => api_key::create(api_key).await,
    CreateCommand::SigningKey(signing_key) => {
      signing_key::create(signing_key).await
    }
    CreateCommand::OnboardingKey(onboarding_key) => {
      onboarding_key::create(onboarding_key).await
    }
  }
}

/// The expiry of a key created now with `--expires <days>`: the time
/// (unix ms) that many days from now, or `0`, which Core reads as
/// "never expires", when `--expires` is left out (the only way to
/// ask for a key which never expires, as before).
///
/// A count below 1 is refused: `0` made a key which expired as it was
/// created, a negative count (eg. a typo of `-e 30`) one which
/// expired days ago, both printed as created and refused at their
/// first request. A count too large for the timestamp is refused
/// rather than wrapped around.
fn expires_at(days: Option<i64>) -> anyhow::Result<i64> {
  expires_at_from(komodo_timestamp(), days)
}

/// [expires_at] with `now` given.
fn expires_at_from(
  now: i64,
  days: Option<i64>,
) -> anyhow::Result<i64> {
  const DAY_MS: i64 = 24 * 60 * 60 * 1000;
  let Some(days) = days else {
    return Ok(0);
  };
  if days < 1 {
    return Err(anyhow!(
      "--expires is the number of days from now until the key expires, at least 1, got {days}. \
      Leave it out for a key which never expires"
    ));
  }
  days
    .checked_mul(DAY_MS)
    .and_then(|ms| now.checked_add(ms))
    .with_context(|| {
      format!(
        "--expires {days} days is further than a timestamp reaches"
      )
    })
}

#[cfg(test)]
mod tests {
  use clap::Parser as _;
  use komodo_client::entities::config::cli::args::{
    CliArgs, Command,
  };

  use super::*;

  #[test]
  fn expiry_is_days_from_now_or_never() {
    let now = 1_700_000_000_000;
    // Left out: never.
    assert_eq!(expires_at_from(now, None).unwrap(), 0);
    assert_eq!(
      expires_at_from(now, Some(1)).unwrap(),
      now + 24 * 60 * 60 * 1000
    );
    assert_eq!(
      expires_at_from(now, Some(30)).unwrap(),
      now + 30 * 24 * 60 * 60 * 1000
    );
    // An expired key, or a timestamp which wraps around.
    for days in [0, -1, -30, i64::MIN] {
      let e = expires_at_from(now, Some(days)).unwrap_err();
      assert!(e.to_string().contains("at least 1"), "{e}");
    }
    for days in [i64::MAX, i64::MAX / (24 * 60 * 60 * 1000)] {
      assert!(expires_at_from(now, Some(days)).is_err(), "{days}");
    }
    assert!(expires_at(Some(1)).unwrap() > komodo_timestamp());
  }

  /// The three key commands take `--expires` / `-e` the same way,
  /// a negative count included (refused by [expires_at]).
  #[test]
  fn every_key_command_takes_the_expiry() {
    use komodo_client::entities::config::cli::args::create::CreateCommand::*;
    for (command, alias) in [
      ("api-key", "ak"),
      ("signing-key", "sk"),
      ("onboarding-key", "ok"),
    ] {
      for name in [command, alias] {
        for args in [["-e", "30"], ["--expires", "30"]] {
          let parsed = CliArgs::try_parse_from(
            ["km", "create", name, "ci"].into_iter().chain(args),
          )
          .unwrap();
          let Command::Create { command } = parsed.command else {
            panic!("not a create: {:?}", parsed.command);
          };
          let expires = match command {
            ApiKey(key) => key.expires,
            SigningKey(key) => key.expires,
            OnboardingKey(key) => key.expires,
          };
          assert_eq!(expires, Some(30), "{name} {args:?}");
        }
        let parsed = CliArgs::try_parse_from([
          "km",
          "create",
          name,
          "ci",
          "--expires=-30",
        ])
        .unwrap();
        let Command::Create { command } = parsed.command else {
          panic!("not a create: {:?}", parsed.command);
        };
        let expires = match command {
          ApiKey(key) => key.expires,
          SigningKey(key) => key.expires,
          OnboardingKey(key) => key.expires,
        };
        assert!(expires_at(expires).is_err(), "{name}");
      }
    }
  }
}
