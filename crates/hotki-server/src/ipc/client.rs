//! MRPC connection implementation for the hotkey server

use std::result::Result as StdResult;

use async_trait::async_trait;
use hotki_protocol::{
    MsgToUI,
    rpc::{
        HotkeyNotification, HotkeyRequest, InjectKeyReq, InjectKind, ServerStatusLite,
        WorldSnapshotLite, decode_rpc_failure,
    },
};
use mrpc::{Client as MrpcClient, Connection as MrpcConnection, RpcError, RpcSender, Value};
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tracing::{debug, error, info, trace};

use crate::{Error, Result, process::ServerProcess};

const CLIENT_EVENT_CAPACITY: usize = 256;

/// Active IPC connection.
///
/// Holds the MRPC client and an event receiver for server→client notifications.
pub struct Connection {
    // Drop order matters: `client` must be released before `event_rx` so the
    // MRPC connection closes before we tear down the receive channel. Otherwise
    // in-flight notifications arrive after the receiver disappears, spamming
    // "Failed to send event to channel" errors during normal shutdown.
    // When present, `server` drops last, terminating the child process.
    client: MrpcClient,
    event_rx: mpsc::Receiver<MsgToUI>,
    server: Option<ServerProcess>,
}

impl Connection {
    /// Connect to the server and return a connection handle
    pub async fn connect_unix(socket_path: &str) -> Result<Self> {
        debug!("Connecting to MRPC server at: {}", socket_path);

        let (event_tx, event_rx) = mpsc::channel(CLIENT_EVENT_CAPACITY);
        let handler = ClientHandler { event_tx };

        // Connect to server
        let client = MrpcClient::connect_unix(socket_path, handler)
            .await
            .map_err(|e| Error::Ipc(format!("Failed to connect: {}", e)))?;

        info!("IPC client connected");

        Ok(Self {
            client,
            event_rx,
            server: None,
        })
    }

    /// Attach a managed server child process to this connection.
    pub(crate) fn set_server(&mut self, server: Option<ServerProcess>) {
        self.server = server;
    }

    /// Construct an in-memory test connection handle.
    #[doc(hidden)]
    pub async fn test_connection() -> Self {
        let (stream_a, _stream_b) = mrpc::duplex(1024);
        let (event_tx, event_rx) = mpsc::channel(CLIENT_EVENT_CAPACITY);
        let client = MrpcClient::from_stream(stream_a, ClientHandler { event_tx })
            .await
            .expect("test connection client");
        Self {
            client,
            event_rx,
            server: None,
        }
    }

    /// Call an RPC method on the server using typed `HotkeyRequest`.
    pub async fn call<R: DeserializeOwned>(&mut self, req: &HotkeyRequest) -> Result<R> {
        let (method, params) = mrpc::encode_request(req)
            .map_err(|e| Error::Ipc(format!("Failed to encode request: {e}")))?;
        let value = self
            .client
            .send_request(&method, &params)
            .await
            .map_err(|err| request_error(&method, err))?;
        mrpc::deserialize_response(&value)
            .map_err(|e| Error::Ipc(format!("{method} response decode error: {e}")))
    }

    /// Send shutdown request to server (typed convenience method).
    pub async fn shutdown(&mut self) -> Result<()> {
        debug!("Sending shutdown request");
        self.call(&HotkeyRequest::Shutdown).await
    }

    /// Close this client connection without sending a server shutdown request.
    pub async fn close(mut self) -> Result<()> {
        let res = self
            .client
            .close()
            .await
            .map_err(|err| Error::Ipc(format!("Failed to close connection: {err}")));
        if let Some(mut server) = self.server.take() {
            let _ = server.stop().await;
        }
        res
    }

    /// Set the config file path (server loads config from disk).
    pub async fn set_config_path(&mut self, path: &str) -> Result<()> {
        debug!("Sending set_config_path request");
        self.call(&HotkeyRequest::SetConfigPath(path.to_string()))
            .await
    }

    /// Receive the next UI/log event from the server.
    ///
    /// Returns a `MsgToUI` value, or `None` when the event channel closes
    /// (server disconnect).
    pub async fn recv_event(&mut self) -> Option<MsgToUI> {
        self.event_rx.recv().await
    }

    /// Return the next queued UI/log event without waiting.
    pub fn try_recv_event(&mut self) -> Option<MsgToUI> {
        self.event_rx.try_recv().ok()
    }

    /// Inject a synthetic key event for a bound identifier.
    pub async fn inject_key(&mut self, ident: &str, kind: InjectKind, repeat: bool) -> Result<()> {
        let req = InjectKeyReq {
            ident: ident.to_string(),
            kind,
            repeat,
        };
        self.call(&HotkeyRequest::InjectKey(req)).await
    }

    /// Get a snapshot of currently bound identifiers (sorted).
    pub async fn get_bindings(&mut self) -> Result<Vec<String>> {
        self.call(&HotkeyRequest::GetBindings).await
    }

    /// Get the current depth (0 = root).
    pub async fn get_depth(&mut self) -> Result<usize> {
        self.call(&HotkeyRequest::GetDepth).await
    }

    /// Get a diagnostic world status snapshot.
    pub async fn get_world_status(&mut self) -> Result<hotki_world::WorldStatus> {
        self.call(&HotkeyRequest::GetWorldStatus).await
    }

    /// Retrieve the current server status snapshot.
    pub async fn get_server_status(&mut self) -> Result<ServerStatusLite> {
        self.call(&HotkeyRequest::GetServerStatus).await
    }

    /// Get a lightweight world snapshot (windows + focused context).
    pub async fn get_world_snapshot(&mut self) -> Result<WorldSnapshotLite> {
        self.call(&HotkeyRequest::GetWorldSnapshot).await
    }
}

/// Convert an MRPC request failure into the server crate's error shape.
fn request_error(method: &str, err: RpcError) -> Error {
    match err {
        RpcError::Service(service) => {
            let failure = decode_rpc_failure(&service);
            Error::Rpc {
                method: method.to_string(),
                failure: Box::new(failure),
            }
        }
        other => Error::Ipc(format!("{method} request failed: {other}")),
    }
}

/// Client-side connection handler for receiving events
#[derive(Clone)]
struct ClientHandler {
    event_tx: mpsc::Sender<MsgToUI>,
}

#[async_trait]
impl MrpcConnection for ClientHandler {
    async fn connected(&self, _client: RpcSender) -> StdResult<(), RpcError> {
        trace!("Client handler connected");
        Ok(())
    }

    async fn handle_request(
        &self,
        _client: RpcSender,
        method: &str,
        _params: Vec<Value>,
    ) -> StdResult<Value, RpcError> {
        // Client doesn't handle requests from server
        error!("Unexpected request from server: {}", method);
        Err(RpcError::Service(mrpc::ServiceError {
            name: "not_implemented".into(),
            value: Value::String("Client doesn't handle requests".into()),
        }))
    }

    async fn handle_notification(
        &self,
        _client: RpcSender,
        method: &str,
        params: Vec<Value>,
    ) -> StdResult<(), RpcError> {
        trace!("Received notification: {}", method);

        if method == HotkeyNotification::Notify.as_str() && !params.is_empty() {
            match mrpc::deserialize_param::<MsgToUI>(params) {
                Ok(msg) => {
                    if let Err(err) = self.event_tx.send(msg).await {
                        debug!("Dropping notify: client event receiver closed: {err}");
                    }
                }
                Err(e) => {
                    error!("Failed to parse event: {}", e);
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        io::Write,
        os::unix::net::UnixListener,
        path::PathBuf,
        process, thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    use hotki_protocol::rpc::{RpcErrorCode, RpcFailure, encode_rpc_failure};
    use mrpc::{Message, Response};

    use super::*;

    #[test]
    fn request_error_preserves_typed_failure() {
        let expected = RpcFailure::new(RpcErrorCode::KeyNotBound, "key is not bound: cmd+k");
        let error = request_error("inject_key", encode_rpc_failure(expected.clone()));

        assert!(matches!(
            error,
            Error::Rpc { method, failure }
                if method == "inject_key" && *failure == expected
        ));
    }

    #[tokio::test]
    async fn notification_forwards_to_recv_event() {
        let (event_tx, mut event_rx) = mpsc::channel(CLIENT_EVENT_CAPACITY);
        let handler = ClientHandler { event_tx };
        let (stream_a, _stream_b) = mrpc::duplex(1024);
        let client = MrpcClient::from_stream(
            stream_a,
            ClientHandler {
                event_tx: mpsc::channel(1).0,
            },
        )
        .await
        .expect("test client");
        let sender = client.sender();

        let msg = MsgToUI::Notify {
            kind: hotki_protocol::NotifyKind::Info,
            title: "test".to_string(),
            text: "message".to_string(),
        };
        let param = mrpc::serialize_value(&msg).expect("serialize msg");
        handler
            .handle_notification(sender, "notify", vec![param])
            .await
            .expect("handle notification");

        assert_eq!(event_rx.recv().await, Some(msg));
    }

    fn tmp_socket_path() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        env::temp_dir().join(format!(
            "hotki-shutdown-{process_id}-{unique}.sock",
            process_id = process::id()
        ))
    }

    #[tokio::test]
    async fn shutdown_succeeds_when_peer_closes_after_ack() {
        let socket_path = tmp_socket_path();
        let listener = UnixListener::bind(&socket_path).expect("bind test socket");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept shutdown client");
            let Message::Request(request) =
                Message::decode(&mut stream).expect("decode shutdown request")
            else {
                panic!("expected shutdown request");
            };
            assert_eq!(request.method, "shutdown");

            Message::Response(Response {
                id: request.id,
                result: Ok(mrpc::serialize_value(&()).expect("serialize unit")),
            })
            .encode(&mut stream)
            .expect("encode shutdown response");
            stream.flush().expect("flush shutdown response");
        });

        let mut connection = Connection::connect_unix(socket_path.to_str().expect("utf8 socket"))
            .await
            .expect("connect to test socket");

        connection.shutdown().await.expect("shutdown ack");
        server.join().expect("server thread");
        let _ = fs::remove_file(socket_path);
    }
}
