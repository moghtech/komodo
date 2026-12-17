#[derive(Debug, Clone, clap::Parser)]
pub struct Connect {
  /// The server to connect to.
  pub server: String,

  /// Custom command to use to start the shell, eg `bash`.
  /// Defaults to Periphery default.
  pub command: Option<String>,

  /// The terminal name to connect to. Default: `ssh`
  #[arg(long, short = 'n', default_value_t = String::from("ssh"))]
  pub name: String,

  /// Force fresh terminal to replace existing one.
  #[arg(long, short = 'r', default_value_t = false)]
  pub recreate: bool,
}

#[derive(Debug, Clone, clap::Parser)]
pub struct Exec {
  /// The name of the container to connect to, matched exactly.
  /// Will error if containers with this name run on multiple
  /// Servers and no Server is given.
  /// With `--stack`, the name of the Stack service instead.
  /// With `--deployment`, the name of the Deployment instead.
  pub container: String,
  /// The shell, eg `bash`.
  pub shell: String,
  /// Specify Server.
  /// Required if multiple servers have same container name.
  /// (alias: `s`)
  #[arg(long, short = 's', conflicts_with_all = ["stack", "deployment"])]
  pub server: Option<String>,
  /// Connect to the container of a service of this Stack,
  /// given as the first argument. Needs Terminal permission on
  /// the Stack, not on its Server.
  #[arg(long, conflicts_with = "deployment")]
  pub stack: Option<String>,
  /// Connect to the container of the Deployment given as the
  /// first argument. Needs Terminal permission on the Deployment,
  /// not on its Server. (alias: `d`)
  #[arg(long, short = 'd', default_value_t = false)]
  pub deployment: bool,
  /// Force fresh terminal to replace existing one.
  #[arg(long, short = 'r', default_value_t = false)]
  pub recreate: bool,
}

#[derive(Debug, Clone, clap::Parser)]
pub struct Attach {
  /// The name of the container to attach to, matched exactly.
  /// Will error if containers with this name run on multiple
  /// Servers and no Server is given.
  /// With `--stack`, the name of the Stack service instead.
  /// With `--deployment`, the name of the Deployment instead.
  pub container: String,
  /// Specify Server.
  /// Required if multiple servers have same container name.
  /// (alias: `s`)
  #[arg(long, short = 's', conflicts_with_all = ["stack", "deployment"])]
  pub server: Option<String>,
  /// Attach to the container of a service of this Stack,
  /// given as the first argument. Needs Terminal permission on
  /// the Stack, not on its Server.
  #[arg(long, conflicts_with = "deployment")]
  pub stack: Option<String>,
  /// Attach to the container of the Deployment given as the
  /// first argument. Needs Terminal permission on the Deployment,
  /// not on its Server. (alias: `d`)
  #[arg(long, short = 'd', default_value_t = false)]
  pub deployment: bool,
  /// Force fresh terminal to replace existing one.
  #[arg(long, short = 'r', default_value_t = false)]
  pub recreate: bool,
}
