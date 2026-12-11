#[derive(Debug, Clone, clap::Subcommand)]
pub enum CreateCommand {
  /// Create a new api key. (alias: `ak`)
  #[clap(alias = "ak")]
  ApiKey(CreateApiKey),
  /// Create a new signing key. (alias: `sk`)
  #[clap(alias = "sk")]
  SigningKey(CreateSigningKey),
  /// Create a new onboarding key. (alias: `ok`)
  #[clap(alias = "ok")]
  OnboardingKey(CreateOnboardingKey),
}

/// Create a new API key.
#[derive(Debug, Clone, clap::Parser)]
pub struct CreateApiKey {
  /// Pass optional name for the api key
  pub name: Option<String>,
  /// The username of the user to create the API key for. REQUIRED.
  /// With `--use-api`, this must name a service user: Komodo refuses
  /// api keys (the km credentials) creating api keys for their own user.
  /// Without `--use-api` (default), this can be any user except Workload users.
  #[arg(long = "for", short = 'f')]
  pub for_user: Option<String>,
  /// The api key's expiry, in days from now (at least 1).
  /// Leave it out for one which never expires.
  #[arg(long, short = 'e')]
  pub expires: Option<i64>,
  /// Use the Komodo API rather than direct database connection.
  /// This requires existing km credentials.
  #[arg(long, short = 'a', default_value_t = false)]
  pub use_api: bool,
}

/// Create a new signing key: an Ed25519 key pair a user signs
/// requests with. Komodo stores the public key, the private key is
/// printed once (or stays with you, when you pass `--public-key`).
#[derive(Debug, Clone, clap::Parser)]
pub struct CreateSigningKey {
  /// Pass optional name for the signing key
  pub name: Option<String>,
  /// The username of the user to create the signing key for. REQUIRED.
  /// With `--use-api`, this must name a service user: Komodo refuses
  /// api keys and signing keys (the km credentials) creating
  /// credentials for their own user.
  /// Without `--use-api` (default), this can be any user except Workload users.
  #[arg(long = "for", short = 'f')]
  pub for_user: Option<String>,
  /// The signing key's expiry, in days from now (at least 1).
  /// Leave it out for one which never expires.
  #[arg(long, short = 'e')]
  pub expires: Option<i64>,
  /// Use an existing key pair: its public key (an Ed25519 key, pem or
  /// base64 spki, or `file:/path/to/key.pub`), so the private key
  /// never leaves your machine. Given as `<public key>.<fingerprint>`
  /// (with the fingerprint of its post-quantum key) the key is
  /// enrolled from the start: Komodo then only takes requests it
  /// signs with both keys. Without `--public-key`, km generates the
  /// pair (enrolled unless `--enrolled false`) and prints the private
  /// key once. (alias: `pub`)
  #[arg(long, alias = "pub", short = 'k', value_name = "PUBLIC_KEY")]
  pub public_key: Option<String>,
  /// Whether the key pair km generates is enrolled for post-quantum
  /// signatures: Komodo stores the fingerprint of its post-quantum
  /// key, and then only takes requests it signs with both keys (as km
  /// and the Rust client sign). `false` makes a key for a client
  /// which signs with the Ed25519 key alone: Komodo takes such
  /// requests until the first one signed with both keys enrolls the
  /// key. Where Core's `signed_request_post_quantum_signatures` is
  /// "required", a key which is not enrolled never authenticates. Not
  /// with `--public-key`, whose value decides
  /// (`<public key>.<fingerprint>` is enrolled).
  #[arg(
    long,
    default_value_t = true,
    action = clap::ArgAction::Set,
    conflicts_with = "public_key"
  )]
  pub enrolled: bool,
  /// Use the Komodo API rather than direct database connection.
  /// This requires existing km credentials.
  #[arg(long, short = 'a', default_value_t = false)]
  pub use_api: bool,
}

/// Create a new onboarding key.
#[derive(Debug, Clone, clap::Parser)]
pub struct CreateOnboardingKey {
  /// Pass optional name for the onboarding key
  pub name: Option<String>,
  /// The onboarding key's expiry, in days from now (at least 1).
  /// Leave it out for one which never expires.
  #[arg(long, short = 'e')]
  pub expires: Option<i64>,
  /// Use an existing private key, otherwise one will be generated:
  /// PKCS#8 (PEM or base64 DER, as `km key gen` writes it) or exactly
  /// 32 raw bytes. Read from `-` (typed hidden, or piped in) or
  /// `file:/path/to/key`, never the key itself. (alias: `pk`)
  #[arg(long, alias = "pk", short = 'k', value_name = "SOURCE")]
  pub private_key: Option<String>,
  /// Add creation tags to onboarding key.
  /// Can be specified multiple times. (alias `t`)
  #[arg(name = "tag", long, short = 't')]
  pub tags: Vec<String>,
  /// Make the onboarding key privileged.
  #[arg(long, short = 'p', default_value_t = false)]
  pub privileged: bool,
  /// Optional. Onboarded Servers copy this Server's config. (aliases: `copy`, `server`)
  #[arg(long, alias = "copy", alias = "server", short = 's')]
  pub copy_server: Option<String>,
  /// Optional. Whether to also create a Builder for the Server. (alias: `builder`)
  #[arg(
    long,
    alias = "builder",
    short = 'b',
    default_value_t = false
  )]
  pub create_builder: bool,
}
