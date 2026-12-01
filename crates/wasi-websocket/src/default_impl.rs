//! Default implementation for `omnia:websocket`.
//!
//! This implementation runs a real tungstenite WebSocket server that external
//! clients can connect to. Each connection gets a random id, and each message
//! a client sends reaches the guest handler as an event in its frame type.
//! The event's route is the path the client connected on, its segments joined
//! by dots, or none when the client connected at `/`. The guest sends to one
//! connection or to every open one, closes a connection, and checks whether
//! one is open.
//!
//! For production use, use a backend with proper WebSocket connection
//! management and authentication.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use dashmap::DashMap;
use futures::FutureExt;
use futures::future::BoxFuture;
use futures_channel::mpsc;
use futures_util::future::{self, Either};
use futures_util::stream::TryStreamExt;
use futures_util::{StreamExt, pin_mut};
use omnia_core::{Connect, FromEnv, FutureResult};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::{self, Sender};
use tokio::sync::{Notify, Semaphore};
use tokio_stream::wrappers::BroadcastStream;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame as WsCloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async_with_config};
use tracing::instrument;

use crate::resource::{CloseFrame, Endpoint, Event, Events, Frame};
use crate::{Error, WebSocketClient};

/// Options for the built-in WebSocket server.
///
/// [`Connect::connect`] loads them from the environment, and
/// [`Connect::connect_with`] and [`WebSocketDefault::with_listener`] take them
/// in code.
#[derive(Clone, Debug, FromEnv)]
#[env(validate = Self::validate)]
pub struct ConnectOptions {
    /// The address the server listens on (`WEBSOCKET_ADDR`, default `0.0.0.0:8081`).
    ///
    /// [`WebSocketDefault::with_listener`] serves a listener its caller has
    /// bound, and reads no address.
    #[env(from = "WEBSOCKET_ADDR", default = "0.0.0.0:8081")]
    pub socket_addr: String,
    /// The most connections the server holds at once (`WEBSOCKET_MAX_CONNECTIONS`, default 1024).
    ///
    /// A connection counts from when it is accepted, before its handshake. At
    /// the cap, the server closes a new connection without a reply. Keep it
    /// below the descriptors the process may hold.
    #[env(from = "WEBSOCKET_MAX_CONNECTIONS", default = "1024")]
    pub max_connections: NonZeroUsize,
    /// The largest message a client may send, in bytes (`WEBSOCKET_MAX_MESSAGE_BYTES`, default 1048576).
    ///
    /// It caps each frame too. A larger message closes its connection with
    /// status 1009, a message too big.
    #[env(from = "WEBSOCKET_MAX_MESSAGE_BYTES", default = "1048576")]
    pub max_message_bytes: NonZeroUsize,
    /// How long a new connection has to finish its handshake (default 10s).
    ///
    /// No variable sets it. A connection whose handshake is unfinished at the
    /// limit is closed.
    #[env(default = "10000", with = omnia_core::env::millis)]
    pub handshake_timeout: Duration,
}

impl ConnectOptions {
    /// Checks that the server can run under these options.
    ///
    /// [`load_env`](Self::load_env), [`with_env`](Self::with_env), and
    /// [`load_from`](Self::load_from) run it on what they load, and
    /// [`Connect::connect_with`] and [`WebSocketDefault::with_listener`] run it
    /// on the options they are given.
    ///
    /// # Errors
    ///
    /// Returns an error when the [handshake timeout](Self::handshake_timeout)
    /// is zero.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.handshake_timeout.is_zero(),
            "the websocket handshake timeout must be at least 1ms"
        );
        Ok(())
    }

    // a frame within its cap is read whole beside the message so far, so the
    // frame cap is the message cap
    fn config(&self) -> WebSocketConfig {
        let max = Some(self.max_message_bytes.get());
        WebSocketConfig::default().max_message_size(max).max_frame_size(max)
    }
}

const BROADCAST_CAPACITY: usize = 256;
const CLIENT_CAPACITY: usize = 256;

/// Default implementation for `omnia:websocket`.
#[derive(Clone, Debug)]
pub struct WebSocketDefault {
    event_tx: Sender<Event>,
    connections: ConnectionMap,
    server: Server,
}

// what `listen` does, by how the backend was built
#[derive(Clone, Debug)]
enum Server {
    // `new`: no clients of its own
    None,
    // `connect_with`: bind the options' address
    Bind(Arc<ConnectOptions>),
    // `with_listener`: serving already, until this is notified
    Serving(Arc<Notify>),
}

impl WebSocketDefault {
    /// Build the backend without a listener.
    ///
    /// Events come only from in-process senders, sends reach no peer, and
    /// [`listen`](WebSocketClient::listen) does nothing. A server calls
    /// [`connect_with`](Connect::connect_with).
    #[must_use]
    pub fn new() -> Self {
        Self::with_server(Server::None)
    }

    /// Build the backend serving on a pre-bound `listener` under `options`.
    ///
    /// It serves at once, for callers that must know the port before the
    /// server starts (no drop-and-rebind race). The
    /// [address](ConnectOptions::socket_addr) in `options` is not read. Once
    /// the future passed to [`listen`](WebSocketClient::listen) resolves, the
    /// server accepts no more connections and drops `listener`.
    ///
    /// # Errors
    ///
    /// Returns an error if `options` do not [validate](ConnectOptions::validate),
    /// or the listener cannot be registered with the tokio runtime.
    pub fn with_listener(listener: std::net::TcpListener, options: ConnectOptions) -> Result<Self> {
        options.validate()?;
        listener.set_nonblocking(true).context("setting listener non-blocking")?;
        let listener = TcpListener::from_std(listener).context("registering listener")?;
        let stop = Arc::new(Notify::new());
        let websocket = Self::with_server(Server::Serving(Arc::clone(&stop)));
        let stopped = async move { stop.notified().await }.boxed();
        tokio::spawn(websocket.clone().accept_loop(listener, Arc::new(options), stopped));
        Ok(websocket)
    }

    fn with_server(server: Server) -> Self {
        let (event_tx, _) = broadcast::channel::<Event>(BROADCAST_CAPACITY);
        Self {
            event_tx,
            connections: Arc::new(DashMap::new()),
            server,
        }
    }

    async fn accept_loop(
        self, listener: TcpListener, options: Arc<ConnectOptions>, mut stop: BoxFuture<'static, ()>,
    ) {
        let max_connections = options.max_connections.get();
        match listener.local_addr() {
            Ok(addr) => tracing::info!(max_connections, "websocket server listening on: {addr}"),
            Err(e) => tracing::warn!("websocket listener address unavailable: {e}"),
        }
        let permits = Arc::new(Semaphore::new(max_connections.min(Semaphore::MAX_PERMITS)));

        // accept until the runtime stops, then drop the listener
        loop {
            let (stream, peer) = tokio::select! {
                biased;
                () = &mut stop => break,
                accepted = listener.accept() => match accepted {
                    Ok(accepted) => accepted,
                    Err(error) if is_connection_error(&error) => {
                        tracing::debug!(%error, "websocket accept error");
                        continue;
                    }
                    Err(error) => {
                        // an error such as running out of descriptors would
                        // otherwise repeat at once
                        tracing::error!(%error, "websocket accept error");
                        tokio::select! {
                            biased;
                            () = &mut stop => break,
                            () = tokio::time::sleep(Duration::from_secs(1)) => continue,
                        }
                    }
                },
            };
            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                tracing::debug!(
                    max_connections,
                    "refusing {peer}: websocket connection cap reached"
                );
                continue;
            };
            tracing::info!("new connection from: {peer}");

            let server = self.clone();
            let options = Arc::clone(&options);
            tokio::spawn(async move {
                server.admit(stream, peer, &options).await;
                drop(permit);
            });
        }
    }

    async fn admit(&self, stream: TcpStream, peer: SocketAddr, options: &ConnectOptions) {
        let route = Arc::new(Mutex::new(None));
        let callback = HandshakeRoute(Arc::clone(&route));
        let handshake = accept_hdr_async_with_config(stream, callback, Some(options.config()));
        match tokio::time::timeout(options.handshake_timeout, handshake).await {
            Ok(Ok(ws_stream)) => {
                let route = route.lock().expect("handshake route").take();
                self.handle_socket(ws_stream, peer.to_string(), route, options.handshake_timeout)
                    .await;
            }
            Ok(Err(e)) => tracing::debug!("handshake failed for {peer}: {e}"),
            Err(_) => tracing::debug!("handshake timed out for {peer}"),
        }
    }

    // `close_timeout` bounds the wait to flush a close frame the server sends
    async fn handle_socket(
        &self, ws_stream: WebSocketStream<TcpStream>, peer: String, route: Option<String>,
        close_timeout: Duration,
    ) {
        let connection = match connection_id() {
            Ok(connection) => connection,
            Err(e) => {
                tracing::error!("issue identifying the connection from {peer}: {e:#}");
                return;
            }
        };
        tracing::info!("connection {connection} opened from {peer}");

        let (tx, rx) = mpsc::channel(CLIENT_CAPACITY);
        self.connections.insert(connection.clone(), tx);

        let (outgoing, incoming) = ws_stream.split();

        let inbound = incoming.try_for_each(|msg| {
            match msg {
                Message::Text(text) => {
                    self.send_to_guest(
                        &connection,
                        Frame::Text,
                        text.as_bytes().to_vec(),
                        route.as_deref(),
                    );
                }
                Message::Binary(data) => {
                    self.send_to_guest(&connection, Frame::Binary, data.to_vec(), route.as_deref());
                }
                Message::Close(_) => {
                    tracing::info!("connection {connection} sent a close frame");
                    return future::err(WsError::ConnectionClosed);
                }
                _ => {}
            }
            future::ok(())
        });

        let outbound = rx.map(Ok).forward(outgoing);

        pin_mut!(inbound, outbound);
        let ended = future::select(inbound, outbound).await;

        // a message over the limit closes its connection with 1009, which the
        // outbound half flushes before the connection drops
        if let Either::Left((Err(WsError::Capacity(e)), outbound)) = ended {
            tracing::debug!("connection {connection} sent a message over the limit: {e}");
            let frame = WsCloseFrame {
                code: CloseCode::Size,
                reason: "message too big".into(),
            };
            if let Some((_, mut sender)) = self.connections.remove(&connection)
                && let Err(e) = sender.try_send(Message::Close(Some(frame)))
            {
                tracing::debug!("failed to queue a close frame for connection {connection}: {e}");
            }
            _ = tokio::time::timeout(close_timeout, outbound).await;
        }
        tracing::info!("connection {connection} closed");

        self.connections.remove(&connection);
    }

    fn send_to_guest(&self, connection: &str, frame: Frame, data: Vec<u8>, route: Option<&str>) {
        let event = Event {
            socket_addr: Some(connection.to_owned()),
            data,
            frame,
            route: route.map(str::to_owned),
        };
        if let Err(e) = self.event_tx.send(event) {
            tracing::debug!("no trigger takes WebSocket events: {e}");
        }
    }

    // queues `message` for each open connection `to` admits, pruning the closed
    fn fan_out(&self, message: &Message, to: impl Fn(&str) -> bool) {
        self.connections.retain(|_, sender| !sender.is_closed());

        for mut entry in self.connections.iter_mut() {
            if !to(entry.key()) {
                continue;
            }
            if let Err(e) = entry.value_mut().try_send(message.clone()) {
                tracing::warn!("failed to send to peer, channel full or disconnected: {e}");
            }
        }
    }
}

impl Connect for WebSocketDefault {
    type ConnectOptions = ConnectOptions;

    #[instrument]
    async fn connect_with(options: Self::ConnectOptions) -> Result<Self> {
        tracing::debug!("using default WebSocket backend");
        options.validate()?;
        Ok(Self::with_server(Server::Bind(Arc::new(options))))
    }
}

impl Default for WebSocketDefault {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSocketClient for WebSocketDefault {
    fn endpoint(&self) -> FutureResult<Arc<dyn Endpoint>> {
        let client = self.clone();
        async move { Ok(Arc::new(client) as Arc<dyn Endpoint>) }.boxed()
    }

    // `stop` holds the runtime, which holds this backend, so it lives in a
    // task and never in the backend's state
    fn listen(&self, stop: BoxFuture<'static, ()>) -> FutureResult<()> {
        let websocket = self.clone();
        async move {
            match &websocket.server {
                Server::None => {}
                Server::Bind(options) => {
                    let addr = &options.socket_addr;
                    let listener = TcpListener::bind(addr)
                        .await
                        .with_context(|| format!("binding {addr} (WEBSOCKET_ADDR)"))?;
                    let options = Arc::clone(options);
                    tokio::spawn(websocket.clone().accept_loop(listener, options, stop));
                }
                Server::Serving(notify) => {
                    let notify = Arc::clone(notify);
                    tokio::spawn(async move {
                        stop.await;
                        notify.notify_one();
                    });
                }
            }
            Ok(())
        }
        .boxed()
    }
}

impl Endpoint for WebSocketDefault {
    fn events(&self) -> FutureResult<Events> {
        let stream = BroadcastStream::new(self.event_tx.subscribe());

        async move {
            let stream = stream.filter_map(|res| async move {
                match res {
                    Ok(event) => Some(event),
                    Err(e) => {
                        tracing::warn!("broadcast lag: {e}");
                        None
                    }
                }
            });
            Ok(Box::pin(stream) as Events)
        }
        .boxed()
    }

    fn send(&self, event: Event, sockets: Option<Vec<String>>) -> FutureResult<()> {
        tracing::debug!("sending event to WebSocket clients, sockets: {sockets:?}");

        let sent = ws_message(event).map(|message| {
            self.fan_out(&message, |connection| {
                sockets.as_ref().is_none_or(|sockets| sockets.iter().any(|id| id == connection))
            });
        });
        future::ready(sent).boxed()
    }

    fn broadcast(&self, event: Event, except: Vec<String>) -> FutureResult<()> {
        tracing::debug!("broadcasting event to WebSocket clients, except: {except:?}");

        let sent = ws_message(event).map(|message| {
            self.fan_out(&message, |connection| !except.iter().any(|id| id == connection));
        });
        future::ready(sent).boxed()
    }

    fn close(&self, connection: String, frame: Option<CloseFrame>) -> FutureResult<()> {
        if let Some(frame) = &frame
            && !CloseCode::from(frame.code).is_allowed()
        {
            let error =
                Error::Invalid(format!("close code {} is not one this server sends", frame.code));
            return future::ready(Err(error.into())).boxed();
        }

        let frame = frame.map(|frame| WsCloseFrame {
            code: frame.code.into(),
            reason: frame.reason.into(),
        });
        if let Some((_, mut sender)) = self.connections.remove(&connection)
            && let Err(e) = sender.try_send(Message::Close(frame))
        {
            tracing::warn!("failed to queue a close frame for connection {connection}: {e}");
        }
        future::ready(Ok(())).boxed()
    }

    fn exists(&self, connection: String) -> FutureResult<bool> {
        let open = self.connections.get(&connection).is_some_and(|sender| !sender.is_closed());
        future::ready(Ok(open)).boxed()
    }
}

// a text event travels in a text frame, so its data must be UTF-8
fn ws_message(event: Event) -> Result<Message> {
    match event.frame {
        Frame::Binary => Ok(Message::binary(event.data)),
        Frame::Text => {
            let text = String::from_utf8(event.data)
                .map_err(|e| Error::Invalid(format!("a text event is not UTF-8: {e}")))?;
            Ok(Message::text(text))
        }
    }
}

// the handshake consumes its callback, so the route is shared out of it
struct HandshakeRoute(Arc<Mutex<Option<String>>>);

impl Callback for HandshakeRoute {
    fn on_request(
        self, request: &Request, response: Response,
    ) -> std::result::Result<Response, ErrorResponse> {
        *self.0.lock().expect("handshake route") = route_of(request.uri().path());
        Ok(response)
    }
}

// segments as the client sent them: no query string, no empty segment, no decoding
fn route_of(path: &str) -> Option<String> {
    let mut route = String::new();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        if !route.is_empty() {
            route.push('.');
        }
        route.push_str(segment);
    }
    (!route.is_empty()).then_some(route)
}

// a client gave up on its own connection, which leaves the listener sound
fn is_connection_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::ConnectionRefused | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
    )
}

// 128 random bits, so no two connections share an id, even across restarts
fn connection_id() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).context("drawing a connection id")?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

type ConnectionMap = Arc<DashMap<String, mpsc::Sender<Message>>>;
