use std::{sync::Arc, time::Duration};

/// How long to wait for Core to send the Begin trigger
/// before giving up on a terminal connection / execution.
const BEGIN_TRIGGER_TIMEOUT: Duration = Duration::from_secs(60);
/// How long to wait for the start sentinel of a terminal execution.
const START_SENTINEL_TIMEOUT: Duration = Duration::from_secs(30);

use anyhow::{Context, anyhow};
use futures_util::{Stream, StreamExt, TryStreamExt};
use komodo_client::entities::{
  KOMODO_EXIT_CODE, NoData, optional_string,
  terminal::{Terminal, TerminalStdinMessage, TerminalTarget},
};
use mogh_resolver::Resolve;
use periphery_client::{
  api::terminal::*, transport::EncodedTransportMessage,
};
use tokio_util::{codec::LinesCodecError, sync::CancellationToken};
use transport::channel::{BufferedChannel, Sender};
use uuid::Uuid;

use crate::{
  config::periphery_config,
  state::{
    TerminalChannel, core_connections, terminal_channels,
    terminal_triggers,
  },
  terminal::*,
};

//

impl Resolve<crate::api::Args> for ListTerminals {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Vec<Terminal>> {
    clean_up_terminals().await;
    Ok(list_terminals(self.target.as_ref()).await)
  }
}

//

impl Resolve<crate::api::Args> for CreateServerTerminal {
  #[instrument(
    "CreateServerTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      terminal = self.name,
      command = self.command,
      recreate = format!("{:?}", self.recreate),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Terminal> {
    if periphery_config().disable_terminals {
      return Err(anyhow!(
        "Terminals are disabled in the Periphery config"
      ));
    }
    let existing =
      list_terminals(Some(&TerminalTarget::Server { server: None }))
        .await;
    create_terminal(
      self
        .name
        .and_then(optional_string)
        .unwrap_or_else(|| format!("term-{}", existing.len())),
      TerminalTarget::Server { server: None },
      self.command,
      self.recreate,
    )
    .await
    .map(|terminal| Terminal {
      name: terminal.name.clone(),
      target: TerminalTarget::Server { server: None },
      target_name: None,
      command: terminal.command.clone(),
      stored_size_kb: terminal.history.size_kb(),
      created_at: terminal.created_at,
    })
  }
}

//

impl Resolve<crate::api::Args> for CreateContainerExecTerminal {
  #[instrument(
    "CreateContainerExecTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      terminal = self.name,
      target = format!("{:?}", self.target),
      command = self.command,
      recreate = format!("{:?}", self.recreate),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Terminal> {
    if periphery_config().disable_container_terminals {
      return Err(anyhow!(
        "Container Terminals are disabled in the Periphery config"
      ));
    }
    let CreateContainerExecTerminal {
      name,
      target,
      container,
      command,
      recreate,
    } = self;
    validate_container_name(&container)?;
    // The command runs inside the container, docker exec runs it
    // there directly (the terminal command is split shell style, but
    // run without a shell on the host).
    let command = command.unwrap_or_else(|| String::from("sh"));
    let existing = list_terminals(Some(&target)).await;
    create_terminal(
      name.and_then(optional_string).unwrap_or_else(|| {
        format!("exec-{container}-{}", existing.len())
      }),
      target,
      Some(format!("docker exec -it -- {container} {command}")),
      recreate,
    )
    .await
    .map(|terminal| Terminal {
      name: terminal.name.clone(),
      target: terminal.target.clone(),
      target_name: None,
      command: terminal.command.clone(),
      stored_size_kb: terminal.history.size_kb(),
      created_at: terminal.created_at,
    })
  }
}

//

impl Resolve<crate::api::Args> for CreateContainerAttachTerminal {
  #[instrument(
    "CreateContainerAttachTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      terminal = self.name,
      target = format!("{:?}", self.target),
      recreate = format!("{:?}", self.recreate),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Terminal> {
    if periphery_config().disable_container_terminals {
      return Err(anyhow!(
        "Container Terminals are disabled in the Periphery config"
      ));
    }
    let CreateContainerAttachTerminal {
      name,
      target,
      container,
      recreate,
    } = self;
    validate_container_name(&container)?;
    let existing = list_terminals(Some(&target)).await;
    create_terminal(
      name.and_then(optional_string).unwrap_or_else(|| {
        format!("attach-{container}-{}", existing.len())
      }),
      target,
      Some(format!("docker attach --sig-proxy=false -- {container}")),
      recreate,
    )
    .await
    .map(|terminal| Terminal {
      name: terminal.name.clone(),
      target: terminal.target.clone(),
      target_name: None,
      command: terminal.command.clone(),
      stored_size_kb: terminal.history.size_kb(),
      created_at: terminal.created_at,
    })
  }
}

/// A container is given by its name or id: docker's form for both is
/// `[a-zA-Z0-9][a-zA-Z0-9_.-]+`. It goes on the docker command line
/// (after `--` as well): unchecked, a value like `-u 0 --privileged
/// app` set `docker exec` flags, giving a root process with every
/// capability in any container to a user with Terminal on the Server
/// (also with general terminals disabled).
fn validate_container_name(container: &str) -> anyhow::Result<()> {
  let mut chars = container.chars();
  let valid = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
    && !chars.as_str().is_empty()
    && chars.all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
  if valid {
    Ok(())
  } else {
    Err(anyhow!(
      "Invalid container name {container:?}: expected a docker container name or id"
    ))
  }
}

//

impl Resolve<crate::api::Args> for DeleteTerminal {
  #[instrument(
    "DeleteTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      terminal = self.terminal,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    delete_terminal(&self.target, &self.terminal).await;
    Ok(NoData {})
  }
}

//

impl Resolve<crate::api::Args> for DeleteAllTerminals {
  #[instrument(
    "DeleteAllTerminals",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    delete_all_terminals().await;
    Ok(NoData {})
  }
}

//

impl Resolve<crate::api::Args> for ConnectTerminal {
  #[instrument(
    "ConnectTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      terminal = self.terminal,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Uuid> {
    let connection =
      core_connections().get(&args.core).await.with_context(
        || format!("Failed to find channel for {}", args.core),
      )?;

    clean_up_terminals().await;

    let terminal = get_terminal(&self.terminal, &self.target).await?;

    let channel =
      spawn_terminal_forwarding(connection, terminal).await;

    Ok(channel)
  }
}

//

impl Resolve<crate::api::Args> for DisconnectTerminal {
  #[instrument(
    "DisconnectTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      channel_id = self.channel.to_string(),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    terminal_channels().remove(&self.channel).await;
    Ok(NoData {})
  }
}

//

impl Resolve<crate::api::Args> for ExecuteTerminal {
  #[instrument(
    "ExecuteTerminal",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      terminal = self.terminal,
      command = self.command,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Uuid> {
    let channel =
      core_connections().get(&args.core).await.with_context(
        || format!("Failed to find channel for {}", args.core),
      )?;

    let terminal = get_terminal(&self.terminal, &self.target).await?;

    let channel_id = Uuid::new_v4();

    let (stdout, execution) = setup_execute_command_on_terminal(
      channel_id,
      &terminal,
      &self.command,
    )
    .await?;

    tokio::spawn(async move {
      forward_execute_command_on_terminal_response(
        &channel.sender,
        channel_id,
        stdout,
        execution,
      )
      .await
    });

    Ok(channel_id)
  }
}

#[instrument("SpawnTerminalForwarding", skip_all)]
async fn spawn_terminal_forwarding(
  connection: Arc<BufferedChannel<EncodedTransportMessage>>,
  terminal: Arc<PeripheryTerminal>,
) -> Uuid {
  let channel = Uuid::new_v4();
  let cancel = CancellationToken::new();

  tokio::join!(
    terminal_channels().insert(
      channel,
      Arc::new(TerminalChannel {
        sender: terminal.stdin.clone(),
        cancel: cancel.clone(),
      }),
    ),
    terminal_triggers().insert(channel),
  );

  tokio::spawn(async move {
    handle_terminal_forwarding(
      &connection.sender,
      channel,
      terminal,
      cancel,
    )
    .await
  });

  channel
}

async fn handle_terminal_forwarding(
  sender: &Sender<EncodedTransportMessage>,
  channel: Uuid,
  terminal: Arc<PeripheryTerminal>,
  cancel: CancellationToken,
) {
  // This waits to begin forwarding until Core sends the None byte start trigger.
  // This ensures no messages are lost before channels on both sides are set up.
  // Bounded, so a Begin which never arrives cannot leak this task and the terminal.
  let trigger = tokio::select! {
    res = terminal_triggers().recv(&channel) => res,
    _ = cancel.cancelled() => Err(anyhow!("Cancelled before begin trigger")),
    _ = terminal.cancel.cancelled() => Err(anyhow!("Terminal exited before begin trigger")),
    _ = tokio::time::sleep(BEGIN_TRIGGER_TIMEOUT) => Err(anyhow!("Timed out waiting for begin trigger")),
  };
  if let Err(e) = trigger {
    warn!(
      "Failed to init terminal | Failed to receive begin trigger | {e:#}"
    );
    terminal_channels().remove(&channel).await;
    terminal_triggers().remove(&channel).await;
    return;
  }

  let init_res = async {
    let (a, b) = terminal.history.bytes_parts();
    if !a.is_empty() {
      sender
        .send_terminal(channel, Ok(a.into()))
        .await
        .context("Failed to send history part a")?;
    }
    if !b.is_empty() {
      sender
        .send_terminal(channel, Ok(b.into()))
        .await
        .context("Failed to send history part b")?;
    }
    anyhow::Ok(())
  }
  .await;

  if let Err(e) = init_res {
    // TODO: Handle error
    warn!("Failed to init terminal | {e:#}");
    terminal_channels().remove(&channel).await;
    return;
  }

  // Forward stdout -> WS
  let Some(mut stdout) = terminal.subscribe() else {
    let _ = sender.send_terminal_exited(channel).await;
    terminal_channels().remove(&channel).await;
    clean_up_terminals().await;
    return;
  };

  loop {
    let res = tokio::select! {
      res = next_output(&mut stdout) => res,
      _ = terminal.cancel.cancelled() => {
        let _ = sender.send_terminal_exited(channel).await;
        break
      },
      _ = cancel.cancelled() => {
        break
      }
    };

    // A connection which fell behind skips ahead in `next_output`,
    // None is the end of the output: the shell exited.
    let Some(bytes) = res else {
      let _ = sender.send_terminal_exited(channel).await;
      break;
    };

    if let Err(e) =
      sender.send_terminal(channel, Ok(bytes.into())).await
    {
      debug!("Failed to send to WS: {e:?}");
      cancel.cancel();
      break;
    }
  }

  // Clean up
  terminal_channels().remove(&channel).await;
  clean_up_terminals().await;
}

/// An execution running on a terminal, see [setup_execute_command_on_terminal].
struct Execution {
  /// The line which ends the execution's output.
  end: String,
  /// Executions on a terminal run one at a time,
  /// see [PeripheryTerminal::executions].
  _running: tokio::sync::OwnedMutexGuard<()>,
}

/// This is run before spawning task handler
#[instrument("SetupExecuteTerminal", skip(terminal))]
async fn setup_execute_command_on_terminal(
  channel_id: Uuid,
  terminal: &PeripheryTerminal,
  command: &str,
) -> anyhow::Result<(
  impl Stream<Item = Result<String, LinesCodecError>> + 'static + use<>,
  Execution,
)> {
  // Bounded, like the wait for the start sentinel below: the
  // execution before may run for long.
  let running = tokio::select! {
    running = terminal.executions.clone().lock_owned() => running,
    _ = terminal.cancel.cancelled() => {
      return Err(anyhow!("Terminal exited before the command started"));
    }
    _ = tokio::time::sleep(START_SENTINEL_TIMEOUT) => {
      return Err(anyhow!(
        "Timed out waiting for the command executing on the terminal before this one to finish"
      ));
    }
  };

  let Some(output) = terminal.subscribe() else {
    return Err(anyhow!(
      "Terminal exited before the command started"
    ));
  };
  // The output as a stream which ends with the terminal's output. A
  // subscriber which fell behind skips ahead (see [next_output])
  // rather than failing the execution.
  let output = Box::pin(futures_util::stream::unfold(
    output,
    |mut output| async move {
      let bytes = next_output(&mut output).await?;
      Some((Ok::<_, std::io::Error>(bytes), output))
    },
  ));
  // Read the bytes into lines
  // This is done to check the lines for the EOF sentinal
  let mut stdout = tokio_util::codec::FramedRead::new(
    tokio_util::io::StreamReader::new(output),
    tokio_util::codec::LinesCodec::new(),
  );

  // The sentinels of this execution: a line printed by the
  // execution of another request on the terminal, or by a command
  // queued in the shell before, never matches them.
  let start = format!("{START_OF_OUTPUT}{channel_id}");
  let end = format!("{END_OF_OUTPUT}{channel_id}");

  // Build the command as a single physical line: use `\n` escapes that `printf`
  // expands, rather than real newline bytes. A multi-line command is echoed back
  // by the PTY (local echo is on for interactive use) with the sentinels on their
  // own lines, and the reader below matches those *echoed* lines instead of the
  // real command output (issue #1289). A single-line command cannot produce a bare
  // sentinel line in its echo, while `printf` still emits the sentinels on their
  // own lines in the actual output.
  let full_command = format!(
    "printf '\\n{start}\\n\\n'; {command}; rc=$?; printf '\\n{KOMODO_EXIT_CODE}%d\\n{end}\\n' \"$rc\"\n"
  );

  terminal
    .stdin
    .send(TerminalStdinMessage::forward(full_command.into()))
    .await
    .context("Failed to send command to terminal stdin")?;

  // Only start the response AFTER the start sentinel is printed.
  // Bounded, a terminal which is not at a prompt (eg. running another
  // program) would otherwise hang the execution forever.
  let wait_for_start = async {
    loop {
      match stdout
        .try_next()
        .await
        .context("Failed to read stdout line")?
      {
        Some(line) if line == start => break,
        // Keep looping until the start sentinel received.
        Some(_) => {}
        None => {
          return Err(anyhow!(
            "Stdout stream terminated before start sentinel received"
          ));
        }
      }
    }
    anyhow::Ok(())
  };

  tokio::select! {
    res = wait_for_start => res?,
    _ = terminal.cancel.cancelled() => {
      return Err(anyhow!("Terminal exited before the command started"));
    }
    _ = tokio::time::sleep(START_SENTINEL_TIMEOUT) => {
      return Err(anyhow!(
        "Timed out waiting for the terminal to be ready to run the command. The terminal may be busy running another program."
      ));
    }
  }

  terminal_triggers().insert(channel_id).await;

  Ok((
    stdout,
    Execution {
      end,
      _running: running,
    },
  ))
}

/// Forwards the output of the execution until its end sentinel, which
/// is sent on as [END_OF_OUTPUT]: Core ends the execution's stream there.
async fn forward_execute_command_on_terminal_response(
  sender: &Sender<EncodedTransportMessage>,
  channel: Uuid,
  mut stdout: impl Stream<Item = Result<String, LinesCodecError>> + Unpin,
  execution: Execution,
) {
  // This waits to begin forwarding until Core sends the Begin byte start trigger.
  // This ensures no messages are lost before channels on both sides are set up.
  let trigger = tokio::select! {
    res = terminal_triggers().recv(&channel) => res,
    _ = tokio::time::sleep(BEGIN_TRIGGER_TIMEOUT) => Err(anyhow!("Timed out waiting for begin trigger")),
  };
  if let Err(e) = trigger {
    warn!("{e:#}");
    terminal_triggers().remove(&channel).await;
    return;
  }

  loop {
    match stdout.next().await {
      Some(Ok(line)) if line == execution.end => {
        if let Err(e) = sender
          .send_terminal(channel, Ok(END_OF_OUTPUT.into()))
          .await
        {
          warn!("Got ws_sender send error on END_OF_OUTPUT | {e:?}");
        }
        break;
      }
      Some(Ok(line)) => {
        if let Err(e) = sender
          .send_terminal(channel, Ok((line + "\n").into()))
          .await
        {
          warn!("Got ws_sender send error | {e:?}");
          break;
        }
      }
      Some(Err(e)) => {
        warn!("Got stdout stream error | {e:?}");
        // Eg. a line which is not UTF-8. Core's stream
        // would otherwise stay open with nothing to end it.
        let e = anyhow::Error::from(e)
          .context("Failed to read the terminal output");
        let _ = sender.send_terminal(channel, Err(e)).await;
        break;
      }
      None => {
        // The terminal exited before the command finished:
        // the stream ends without an exit code.
        if let Err(e) = sender
          .send_terminal(channel, Ok(END_OF_OUTPUT.into()))
          .await
        {
          warn!("Got ws_sender send error on END_OF_OUTPUT | {e:?}");
        }
        clean_up_terminals().await;
        break;
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use bytes::Bytes;
  use encoding::{Decode as _, WithChannel};
  use komodo_client::entities::terminal::TerminalRecreateMode;
  use periphery_client::transport::TransportMessage;
  use tokio::sync::{broadcast, mpsc};
  use transport::channel::Receiver;

  use super::*;

  /// The output of an execution's stream, until the end marker,
  /// or the error it ended with.
  async fn read_execution(
    channel: Uuid,
    receiver: &mut Receiver<EncodedTransportMessage>,
  ) -> anyhow::Result<String> {
    let mut output = String::new();
    loop {
      let message = receiver.recv().await.unwrap();
      let TransportMessage::Terminal(message) =
        message.decode().unwrap()
      else {
        panic!("not a terminal message");
      };
      let WithChannel {
        channel: message_channel,
        data,
      } = message.decode().unwrap();
      assert_eq!(message_channel, channel);
      let data = data?;
      if data == END_OF_OUTPUT.as_bytes() {
        return Ok(output);
      }
      output.push_str(&String::from_utf8(data).unwrap());
    }
  }

  /// Sets up and forwards an execution of `command` on `terminal`,
  /// returning its output.
  async fn execute(
    terminal: Arc<PeripheryTerminal>,
    command: &str,
  ) -> anyhow::Result<String> {
    let channel = Uuid::new_v4();
    let (stdout, execution) =
      setup_execute_command_on_terminal(channel, &terminal, command)
        .await
        .unwrap();
    let (sender, mut receiver) = transport::channel::channel();
    let forward = tokio::spawn(async move {
      forward_execute_command_on_terminal_response(
        &sender,
        channel,
        Box::pin(stdout),
        execution,
      )
      .await
    });
    terminal_triggers().send(&channel).await.unwrap();
    let output = read_execution(channel, &mut receiver).await;
    forward.await.unwrap();
    output
  }

  /// An execution forwards only the output between its own
  /// sentinels: the lines of another execution printed while it
  /// waited (eg. a command queued in the shell by a request which
  /// gave up) are skipped, sentinels included.
  #[tokio::test]
  async fn an_execution_forwards_only_its_own_output() {
    let (stdin, mut stdin_read) = mpsc::channel(8);
    let (shell_output, _) = broadcast::channel::<Bytes>(64);
    let terminal = Arc::new(PeripheryTerminal {
      name: String::from("fake"),
      target: TerminalTarget::Server { server: None },
      command: String::from("sh"),
      created_at: 0,
      cancel: CancellationToken::new(),
      stdin,
      stdout: shell_output.downgrade(),
      history: Default::default(),
      executions: Default::default(),
    });

    let channel = Uuid::new_v4();
    let setup = tokio::spawn({
      let terminal = terminal.clone();
      async move {
        setup_execute_command_on_terminal(
          channel, &terminal, "./x.sh",
        )
        .await
      }
    });
    // The command reached the shell.
    let Some(TerminalStdinMessage::Forward(command)) =
      stdin_read.recv().await
    else {
      panic!("no command sent");
    };
    let command = String::from_utf8(command.to_vec()).unwrap();
    assert!(command.contains(&format!("{START_OF_OUTPUT}{channel}")));

    let other = Uuid::new_v4();
    let print = |line: String| {
      shell_output
        .send(Bytes::from(format!("{line}\r\n")))
        .unwrap();
    };
    // Another execution's output first, then this one's.
    print(format!("{START_OF_OUTPUT}{other}"));
    print(String::from("other output"));
    print(format!("{KOMODO_EXIT_CODE}0"));
    print(format!("{END_OF_OUTPUT}{other}"));
    print(String::from(START_OF_OUTPUT));
    print(format!("{START_OF_OUTPUT}{channel}"));
    print(String::from("own output"));
    print(format!("{END_OF_OUTPUT}{other}"));
    print(String::from(END_OF_OUTPUT));
    print(format!("{KOMODO_EXIT_CODE}3"));
    print(format!("{END_OF_OUTPUT}{channel}"));
    print(String::from("after"));

    let (stdout, execution) = setup.await.unwrap().unwrap();
    let (sender, mut receiver) = transport::channel::channel();
    tokio::spawn(async move {
      forward_execute_command_on_terminal_response(
        &sender,
        channel,
        Box::pin(stdout),
        execution,
      )
      .await
    });
    terminal_triggers().send(&channel).await.unwrap();
    assert_eq!(
      read_execution(channel, &mut receiver).await.unwrap(),
      format!(
        "own output\n{END_OF_OUTPUT}{other}\n{END_OF_OUTPUT}\n{KOMODO_EXIT_CODE}3\n"
      )
    );
  }

  /// Two executions sent to one shell at once each report their own
  /// output and exit code (they run one after the other).
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn concurrent_executions_on_a_terminal_get_their_own_output()
  {
    let terminal = create_terminal(
      String::from("k5-7-concurrent-executions"),
      TerminalTarget::Server { server: None },
      Some(String::from("sh")),
      TerminalRecreateMode::Always,
    )
    .await
    .unwrap();
    let (first, second) = tokio::join!(
      execute(terminal.clone(), "echo first-out; sleep 1; false"),
      execute(terminal.clone(), "echo second-out")
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(first.contains("first-out"), "{first}");
    assert!(!first.contains("second-out"), "{first}");
    assert!(
      first.contains(&format!("{KOMODO_EXIT_CODE}1")),
      "{first}"
    );
    assert!(second.contains("second-out"), "{second}");
    assert!(!second.contains("first-out"), "{second}");
    assert!(
      second.contains(&format!("{KOMODO_EXIT_CODE}0")),
      "{second}"
    );
    delete_terminal(
      &TerminalTarget::Server { server: None },
      "k5-7-concurrent-executions",
    )
    .await;
  }

  /// The stream of an execution also ends when the shell dies
  /// before the command finished, and when its output can't be read.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn interrupted_executions_end_their_stream() {
    let target = TerminalTarget::Server { server: None };
    let terminal = create_terminal(
      String::from("interrupted-executions"),
      target.clone(),
      Some(String::from("sh")),
      TerminalRecreateMode::Always,
    )
    .await
    .unwrap();

    // Not UTF-8. The terminal stays usable.
    let e = execute(terminal.clone(), "printf '\\377\\n'")
      .await
      .unwrap_err();
    assert!(
      format!("{e:#}").contains("Failed to read the terminal output"),
      "{e:#}"
    );
    let output =
      execute(terminal.clone(), "echo still-here").await.unwrap();
    assert!(
      output.contains(&format!("{KOMODO_EXIT_CODE}0")),
      "{output}"
    );

    // The shell is killed: the output so far, and no exit code.
    let output = execute(terminal.clone(), "echo before; kill -9 $$")
      .await
      .unwrap();
    assert!(output.contains("before"), "{output}");
    assert!(!output.contains(KOMODO_EXIT_CODE), "{output}");

    delete_terminal(&target, "interrupted-executions").await;
  }

  /// A connection which fell behind the terminal's output skips
  /// ahead and goes on forwarding: it is not told the terminal
  /// exited. The end of the output is.
  #[tokio::test]
  async fn a_connection_behind_skips_ahead() {
    let (stdin, _stdin_read) = mpsc::channel(8);
    let (shell_output, _) = broadcast::channel::<Bytes>(4);
    let terminal = Arc::new(PeripheryTerminal {
      name: String::from("fake"),
      target: TerminalTarget::Server { server: None },
      command: String::from("sh"),
      created_at: 0,
      cancel: CancellationToken::new(),
      stdin,
      stdout: shell_output.downgrade(),
      history: Default::default(),
      executions: Default::default(),
    });
    let channel = Uuid::new_v4();
    let cancel = CancellationToken::new();
    terminal_triggers().insert(channel).await;
    let (sender, mut receiver) = transport::channel::channel();
    let forward = tokio::spawn({
      let terminal = terminal.clone();
      let cancel = cancel.clone();
      async move {
        handle_terminal_forwarding(&sender, channel, terminal, cancel)
          .await
      }
    });
    terminal_triggers().send(&channel).await.unwrap();
    // Subscribed.
    tokio::time::timeout(Duration::from_secs(10), async {
      while shell_output.receiver_count() == 0 {
        tokio::task::yield_now().await;
      }
    })
    .await
    .unwrap();

    // The forwarding task can't run in between (one thread):
    // it is 96 chunks behind when it reads again.
    for i in 0..100 {
      shell_output.send(Bytes::from(format!("{i},"))).unwrap();
    }
    let mut next = async || {
      let message = receiver.recv().await.unwrap();
      let TransportMessage::Terminal(message) =
        message.decode().unwrap()
      else {
        panic!("not a terminal message");
      };
      let WithChannel {
        channel: message_channel,
        data,
      } = message.decode().unwrap();
      assert_eq!(message_channel, channel);
      String::from_utf8(data.expect("reported as exited")).unwrap()
    };
    for expected in ["96,", "97,", "98,", "99,"] {
      assert_eq!(next().await, expected);
    }
    shell_output.send(Bytes::from("after")).unwrap();
    assert_eq!(next().await, "after");

    // The end of the output is reported as exited.
    drop(shell_output);
    let message = receiver.recv().await.unwrap();
    let TransportMessage::Terminal(message) =
      message.decode().unwrap()
    else {
      panic!("not a terminal message");
    };
    let WithChannel { data, .. } = message.decode().unwrap();
    assert!(data.is_err());
    forward.await.unwrap();
  }

  #[test]
  fn container_names_are_docker_names() {
    for valid in [
      "web",
      "komodo-core-1",
      "my_app.v2",
      "a1",
      "4f6c1a2b3c4d",
      "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    ] {
      assert!(validate_container_name(valid).is_ok(), "{valid}");
    }
    for invalid in [
      "",
      "a",
      "-u 0 --privileged web",
      "--privileged",
      "web sh",
      "web;id",
      "web && id",
      "_web",
      ".web",
      "web/x",
      "wéb",
    ] {
      assert!(validate_container_name(invalid).is_err(), "{invalid}");
    }
  }

  /// The finding's request: refused before any terminal is created.
  #[tokio::test]
  async fn container_terminals_refuse_flags_as_the_container() {
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let target = TerminalTarget::Container {
      server: String::from("server"),
      container: String::from("-u 0 --privileged web"),
    };
    let e = CreateContainerExecTerminal {
      name: Some(String::from("k5-8-exec")),
      target: target.clone(),
      container: String::from("-u 0 --privileged web"),
      command: None,
      recreate: TerminalRecreateMode::Always,
    }
    .resolve(&args)
    .await
    .unwrap_err();
    assert!(e.to_string().contains("Invalid container name"), "{e}");
    let e = CreateContainerAttachTerminal {
      name: Some(String::from("k5-8-attach")),
      target: target.clone(),
      container: String::from("--privileged"),
      recreate: TerminalRecreateMode::Always,
    }
    .resolve(&args)
    .await
    .unwrap_err();
    assert!(e.to_string().contains("Invalid container name"), "{e}");
    assert!(list_terminals(Some(&target)).await.is_empty());
  }

  /// Concurrent creates of one terminal: the later ones find the
  /// terminal the first one spawned, which stays alive.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn concurrent_creates_of_a_terminal_share_it() {
    let create = || {
      create_terminal(
        String::from("k5-7-concurrent-creates"),
        TerminalTarget::Server { server: None },
        Some(String::from("sh")),
        TerminalRecreateMode::Never,
      )
    };
    let (a, b, c) = tokio::join!(create(), create(), create());
    let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
    assert!(Arc::ptr_eq(&a, &b) && Arc::ptr_eq(&b, &c));
    assert!(!a.cancel.is_cancelled());
    delete_terminal(
      &TerminalTarget::Server { server: None },
      "k5-7-concurrent-creates",
    )
    .await;
  }
}
