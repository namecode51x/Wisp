use std::{iter, net::SocketAddr};

use anyhow::{bail, Context};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use tokio::{
  net::{TcpListener, TcpStream},
  sync::{broadcast, mpsc},
  task,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use tracing::{info, warn};
use uuid::Uuid;
use wm_common::{
  AppCommand, AppMetadataData, BindingModesData, ClientResponseData,
  ClientResponseMessage, CommandData, EventSubscribeData,
  EventSubscriptionMessage, FocusedData, MonitorsData, QueryCommand,
  ServerMessage, StartupCommand, StartupData, SubscribableEvent,
  TilingDirectionData, WindowsData, WmEvent, WorkspacesData,
  DEFAULT_IPC_PORT,
};

use crate::{
  event_subscribers::EventSubscribers,
  traits::{CommonGetters, TilingDirectionGetters},
  user_config::UserConfig,
  wm::WindowManager,
};

/// Clears the handle-inheritance flag on the IPC listening socket.
///
/// Windows child processes inherit inheritable handles. The watcher process is
/// spawned after the socket is bound, so without this it inherits the
/// listener. If the watcher then outlives the WM, the port stays bound and the
/// next WM start fails with "Only one usage of each socket address"
/// (`os error 10048`).
#[cfg(target_os = "windows")]
fn make_socket_non_inheritable(socket: &TcpListener) {
  use std::os::windows::io::AsRawSocket;

  #[link(name = "kernel32")]
  extern "system" {
    fn SetHandleInformation(
      h_object: isize,
      dw_mask: u32,
      dw_flags: u32,
    ) -> i32;
  }

  // `HANDLE_FLAG_INHERIT`.
  const HANDLE_FLAG_INHERIT: u32 = 0x1;

  // SAFETY: `SetHandleInformation` only modifies the flags of the given,
  // still-alive handle. On failure inheritance is simply left unchanged, which
  // matches the previous behavior.
  unsafe {
    SetHandleInformation(
      socket.as_raw_socket() as isize,
      HANDLE_FLAG_INHERIT,
      0,
    );
  }
}

pub struct IpcServer {
  abort_handle: task::AbortHandle,
  pub message_rx: mpsc::UnboundedReceiver<(
    String,
    mpsc::UnboundedSender<Message>,
    broadcast::Sender<()>,
  )>,
  _event_rx: broadcast::Receiver<(SubscribableEvent, WmEvent)>,
  event_tx: broadcast::Sender<(SubscribableEvent, WmEvent)>,
  _unsubscribe_rx: broadcast::Receiver<Uuid>,
  unsubscribe_tx: broadcast::Sender<Uuid>,
  event_subscribers: EventSubscribers,
}

impl IpcServer {
  pub async fn start(
    event_subscribers: EventSubscribers,
  ) -> anyhow::Result<Self> {
    let (message_tx, message_rx) = mpsc::unbounded_channel();
    let (event_tx, _event_rx) = broadcast::channel(16);
    let (unsubscribe_tx, _unsubscribe_rx) = broadcast::channel(16);

    let server_addr = format!("127.0.0.1:{DEFAULT_IPC_PORT}");
    let server = TcpListener::bind(server_addr.clone()).await?;

    // Keep the listener out of any child process' handle table so a watcher
    // that outlives the WM can't hold the port hostage.
    #[cfg(target_os = "windows")]
    make_socket_non_inheritable(&server);

    info!("IPC server started on: '{}'.", server_addr);

    let task = task::spawn(async move {
      while let Ok((stream, addr)) = server.accept().await {
        let message_tx = message_tx.clone();

        task::spawn(async move {
          if let Err(err) =
            Self::handle_connection(stream, addr, message_tx).await
          {
            warn!("Error handling connection: {}", err);
          }
        });
      }
    });

    Ok(Self {
      abort_handle: task.abort_handle(),
      #[allow(clippy::used_underscore_binding)]
      _event_rx,
      event_tx,
      message_rx,
      unsubscribe_tx,
      #[allow(clippy::used_underscore_binding)]
      _unsubscribe_rx,
      event_subscribers,
    })
  }

  async fn handle_connection(
    stream: TcpStream,
    addr: SocketAddr,
    message_tx: mpsc::UnboundedSender<(
      String,
      mpsc::UnboundedSender<Message>,
      broadcast::Sender<()>,
    )>,
  ) -> anyhow::Result<()> {
    info!("Incoming IPC connection from: {}.", addr);

    let ws_stream = accept_async(stream)
      .await
      .context("Error during websocket handshake.")?;

    let (mut outgoing, mut incoming) = ws_stream.split();
    let (response_tx, mut response_rx) = mpsc::unbounded_channel();
    let (disconnection_tx, _) = broadcast::channel(16);

    let res = async {
      loop {
        tokio::select! {
          Some(response) = response_rx.recv() => {
            outgoing.send(response).await?;
          }
          message = incoming.next() => {
            match message {
              Some(Ok(message)) => {
                if message.is_text() || message.is_binary() {
                  message_tx.send((
                    message.to_text()?.to_string(),
                    response_tx.clone(),
                    disconnection_tx.clone(),
                  ))?;
                }
              }
              Some(Err(err)) => bail!("WebSocket error: {}", err),
              None => {
                // WebSocket connection closed.
                break Ok(());
              },
            }
          }
        }
      }
    }
    .await;

    info!("IPC disconnection from: {}.", addr);

    if let Err(err) = disconnection_tx.send(()) {
      warn!("Failed to broadcast disconnection: {}", err);
    }

    res
  }

  pub fn process_message(
    &self,
    message: String,
    response_tx: &mpsc::UnboundedSender<Message>,
    disconnection_tx: &broadcast::Sender<()>,
    wm: &mut WindowManager,
    config: &mut UserConfig,
  ) -> anyhow::Result<()> {
    let app_command = AppCommand::try_parse_from(
      iter::once("").chain(message.split_whitespace()),
    );

    // Whether the command acknowledges itself (see `sub`).
    let sends_own_response =
      matches!(app_command.as_ref(), Ok(AppCommand::Sub { .. }));

    let response_data =
      app_command
        .map_err(anyhow::Error::msg)
        .and_then(|app_command| {
          self.handle_app_command(
            app_command,
            &message,
            response_tx,
            disconnection_tx,
            wm,
            config,
          )
        });

    // `sub` acknowledges itself (before replaying initial state), so skip
    // the generic response for it.
    if !sends_own_response {
      // Respond to the client with the result of the command.
      response_tx
        .send(Self::to_client_response_msg(message, response_data)?)
        .map_err(|err| {
          anyhow::anyhow!("Failed to send response: {}", err)
        })?;
    }

    Ok(())
  }

  #[allow(clippy::too_many_arguments)]
  #[allow(clippy::too_many_lines)]
  fn handle_app_command(
    &self,
    app_command: AppCommand,
    client_message: &str,
    response_tx: &mpsc::UnboundedSender<Message>,
    disconnection_tx: &broadcast::Sender<()>,
    wm: &mut WindowManager,
    config: &mut UserConfig,
  ) -> anyhow::Result<ClientResponseData> {
    let response_data = match app_command {
      AppCommand::Query { command } => match command {
        QueryCommand::Windows => {
          ClientResponseData::Windows(WindowsData {
            windows: wm
              .state
              .windows()
              .into_iter()
              .map(|window| window.to_dto())
              .try_collect()?,
          })
        }
        QueryCommand::Workspaces => {
          ClientResponseData::Workspaces(WorkspacesData {
            workspaces: wm
              .state
              .workspaces()
              .into_iter()
              .map(|workspace| workspace.to_dto())
              .try_collect()?,
          })
        }
        QueryCommand::Monitors => {
          ClientResponseData::Monitors(MonitorsData {
            monitors: wm
              .state
              .monitors()
              .into_iter()
              .map(|monitor| monitor.to_dto())
              .try_collect()?,
          })
        }
        QueryCommand::BindingModes => {
          ClientResponseData::BindingModes(BindingModesData {
            binding_modes: wm.state.binding_modes.clone(),
          })
        }
        QueryCommand::Focused => {
          let focused_container = wm
            .state
            .focused_container()
            .context("No focused container.")?;

          ClientResponseData::Focused(FocusedData {
            focused: focused_container.to_dto()?,
          })
        }
        QueryCommand::AppMetadata => {
          ClientResponseData::AppMetadata(AppMetadataData {
            version: env!("VERSION_NUMBER").to_string(),
          })
        }
        QueryCommand::TilingDirection => {
          let direction_container = wm
            .state
            .focused_container()
            .and_then(|focused| focused.direction_container())
            .context("No direction container.")?;

          ClientResponseData::TilingDirection(TilingDirectionData {
            direction_container: direction_container.to_dto()?,
            tiling_direction: direction_container.tiling_direction(),
          })
        }
        QueryCommand::Paused => {
          ClientResponseData::Paused(wm.state.is_paused)
        }
      },
      AppCommand::Command {
        subject_container_id,
        command,
      } => {
        let subject_container_id = wm.process_commands(
          &vec![command],
          subject_container_id,
          config,
        )?;

        ClientResponseData::Command(CommandData {
          subject_container_id,
        })
      }
      AppCommand::Sub { events } => {
        let subscription_id = Uuid::new_v4();
        info!("New event subscription {}: {:?}", subscription_id, events);

        // Acknowledge the subscription before replaying initial state, so
        // that the client's `client_response` sees the ack before any
        // event frames (it discards events received before the ack).
        response_tx
          .send(Self::to_client_response_msg(
            client_message.to_string(),
            Ok(ClientResponseData::EventSubscribe(EventSubscribeData {
              subscription_id,
            })),
          )?)?;

        let response_tx = response_tx.clone();
        let mut event_rx = self.event_tx.subscribe();
        let mut unsubscribe_rx = self.unsubscribe_tx.subscribe();
        let mut disconnection_rx = disconnection_tx.subscribe();

        // Replay current state to the new subscriber before streaming live
        // events, so it can build its initial state without a separate
        // `query`.
        let initial_events = Self::initial_state_events(wm);

        // Mark that a subscriber is active so the WM stops skipping event
        // DTO construction. The guard decrements the count once the task
        // below ends.
        let subscriber_guard = self.event_subscribers.register();

        task::spawn(async move {
          let _subscriber_guard = subscriber_guard;

          for event in initial_events {
            let event_type = IpcServer::event_type(&event);

            if !events.contains(&event_type)
              && !events.contains(&SubscribableEvent::All)
            {
              continue;
            }

            let send_result = Self::to_event_subscription_msg(
              subscription_id,
              event,
            )
            .and_then(|event_msg| {
              response_tx.send(event_msg).map_err(anyhow::Error::from)
            });

            if let Err(err) = send_result {
              warn!("Error replaying initial WM state: {}", err);
              break;
            }
          }

          loop {
            tokio::select! {
              Ok(()) = disconnection_rx.recv() => {
                break;
              }
              Ok(id) = unsubscribe_rx.recv() => {
                if id == subscription_id {
                  break;
                }
              }
              Ok((event_type, event)) = event_rx.recv() => {
                // Check whether the event is one of the subscribed events.
                if events.contains(&event_type)
                  || events.contains(&SubscribableEvent::All)
                {
                  let send_result = Self::to_event_subscription_msg(
                    subscription_id,
                    event,
                  )
                  .and_then(|event_msg| {
                    response_tx
                      .send(event_msg)
                      .map_err(anyhow::Error::from)
                  });

                  if let Err(err) = send_result {
                    warn!("Error emitting WM event: {}", err);
                    break;
                  }
                }
              }
            }
          }
        });

        ClientResponseData::EventSubscribe(EventSubscribeData {
          subscription_id,
        })
      }
      AppCommand::Unsub { subscription_id } => {
        self
          .unsubscribe_tx
          .send(subscription_id)
          .context("Failed to unsubscribe from event.")?;

        ClientResponseData::EventUnsubscribe
      }
      AppCommand::Startup { command } => {
        let command = command.unwrap_or(StartupCommand::Status);

        let enabled = match command {
          StartupCommand::Status => crate::auto_start::is_enabled(),
          StartupCommand::Enable => {
            crate::auto_start::set_enabled(true)?;
            true
          }
          StartupCommand::Disable => {
            crate::auto_start::set_enabled(false)?;
            false
          }
          StartupCommand::Toggle => crate::auto_start::toggle()?,
        };

        ClientResponseData::Startup(StartupData { enabled })
      }
      AppCommand::Start { .. } => bail!("Unsupported IPC command."),
    };

    Ok(response_data)
  }

  fn to_client_response_msg(
    client_message: String,
    response_data: anyhow::Result<ClientResponseData>,
  ) -> anyhow::Result<Message> {
    let error = response_data.as_ref().err().map(ToString::to_string);
    let success = response_data.as_ref().is_ok();

    let message = ServerMessage::ClientResponse(ClientResponseMessage {
      client_message,
      data: response_data.ok(),
      error,
      success,
    });

    let message_json = serde_json::to_string(&message)?;
    Ok(Message::Text(message_json.into()))
  }

  fn to_event_subscription_msg(
    subscription_id: Uuid,
    event: WmEvent,
  ) -> anyhow::Result<Message> {
    let message =
      ServerMessage::EventSubscription(EventSubscriptionMessage {
        data: Some(event),
        error: None,
        subscription_id,
        success: true,
      });

    let message_json = serde_json::to_string(&message)?;
    Ok(Message::Text(message_json.into()))
  }

  /// Maps a `WmEvent` to its subscribable event type.
  fn event_type(event: &WmEvent) -> SubscribableEvent {
    match event {
      WmEvent::ApplicationExiting => SubscribableEvent::ApplicationExiting,
      WmEvent::BindingModesChanged { .. } => {
        SubscribableEvent::BindingModesChanged
      }
      WmEvent::FocusChanged { .. } => SubscribableEvent::FocusChanged,
      WmEvent::FocusedContainerMoved { .. } => {
        SubscribableEvent::FocusedContainerMoved
      }
      WmEvent::MonitorAdded { .. } => SubscribableEvent::MonitorAdded,
      WmEvent::MonitorUpdated { .. } => SubscribableEvent::MonitorUpdated,
      WmEvent::MonitorRemoved { .. } => SubscribableEvent::MonitorRemoved,
      WmEvent::TilingDirectionChanged { .. } => {
        SubscribableEvent::TilingDirectionChanged
      }
      WmEvent::UserConfigChanged { .. } => {
        SubscribableEvent::UserConfigChanged
      }
      WmEvent::WindowManaged { .. } => SubscribableEvent::WindowManaged,
      WmEvent::WindowTitleChanged { .. } => {
        SubscribableEvent::WindowTitleChanged
      }
      WmEvent::WindowUnmanaged { .. } => {
        SubscribableEvent::WindowUnmanaged
      }
      WmEvent::WorkspaceActivated { .. } => {
        SubscribableEvent::WorkspaceActivated
      }
      WmEvent::WorkspaceDeactivated { .. } => {
        SubscribableEvent::WorkspaceDeactivated
      }
      WmEvent::WorkspaceUpdated { .. } => {
        SubscribableEvent::WorkspaceUpdated
      }
      WmEvent::PauseChanged { .. } => SubscribableEvent::PauseChanged,
    }
  }

  /// Builds the current state as a list of events.
  ///
  /// These are replayed to new subscribers so that they don't need to run a
  /// separate `query` to build their initial state (like Hyprland's socket2
  /// clients get on connect).
  fn initial_state_events(wm: &WindowManager) -> Vec<WmEvent> {
    let mut events = Vec::new();

    for monitor in wm.state.monitors() {
      if let Ok(dto) = monitor.to_dto() {
        events.push(WmEvent::MonitorAdded {
          added_monitor: dto,
        });
      }
    }

    for workspace in wm.state.workspaces() {
      if let Ok(dto) = workspace.to_dto() {
        events.push(WmEvent::WorkspaceActivated {
          activated_workspace: dto,
        });
      }
    }

    if let Some(focused) = wm.state.focused_container() {
      if let Ok(dto) = focused.to_dto() {
        events.push(WmEvent::FocusChanged {
          focused_container: dto,
        });
      }
    }

    if !wm.state.binding_modes.is_empty() {
      events.push(WmEvent::BindingModesChanged {
        new_binding_modes: wm.state.binding_modes.clone(),
      });
    }

    if wm.state.is_paused {
      events.push(WmEvent::PauseChanged { is_paused: true });
    }

    events
  }

  pub fn process_event(&mut self, event: WmEvent) -> anyhow::Result<()> {
    let event_type = Self::event_type(&event);

    self
      .event_tx
      .send((event_type, event))
      .map_err(|err| anyhow::anyhow!("Failed to send event: {}", err))?;

    Ok(())
  }

  pub fn stop(&self) {
    info!("Shutting down IPC server.");
    self.abort_handle.abort();
  }
}

impl Drop for IpcServer {
  fn drop(&mut self) {
    self.stop();
  }
}
