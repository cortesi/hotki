//! Client implementation for connecting to and managing the Hotki server.

use std::{
    env,
    process::{self, ExitStatus},
    time::Duration,
};

use tokio::time::{sleep, timeout};
use tracing::{debug, error, info, warn};

use crate::{
    Error, Result,
    ipc::Connection,
    process::{ProcessConfig, ServerProcess},
};

const DEFAULT_RETRY_POLICY: RetryPolicy = RetryPolicy {
    startup_poll_timeout: Duration::from_millis(1000),
    startup_initial_delay: Duration::from_millis(10),
    startup_max_delay: Duration::from_millis(100),
    startup_delay_step: Duration::from_millis(10),
    connect_timeout: Duration::from_secs(5),
    connect_attempts: 5,
    connect_retry_delay: Duration::from_millis(200),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    startup_poll_timeout: Duration,
    startup_initial_delay: Duration,
    startup_max_delay: Duration,
    startup_delay_step: Duration,
    connect_timeout: Duration,
    connect_attempts: u32,
    connect_retry_delay: Duration,
}

impl RetryPolicy {
    fn next_startup_delay(self, current: Duration) -> Duration {
        current
            .saturating_add(self.startup_delay_step)
            .min(self.startup_max_delay)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        DEFAULT_RETRY_POLICY
    }
}

/// Options for auto-spawning a hotkey server process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnOptions {
    /// Optional log filter directive to pass to the spawned server.
    pub log_filter: Option<String>,
    /// Whether the keyboard event tap is enabled.
    pub event_tap_enabled: bool,
}

impl Default for SpawnOptions {
    fn default() -> Self {
        Self {
            log_filter: None,
            event_tap_enabled: true,
        }
    }
}

/// A client for connecting to a hotkey server.
///
/// Connects to a server at `socket_path`, optionally spawning a managed
/// server process first according to `spawn`.
#[derive(Debug, Clone)]
pub struct Client {
    socket_path: String,
    spawn: Option<SpawnOptions>,
    retry_policy: RetryPolicy,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    /// Create a new client targeting the default per-process socket path.
    pub fn new() -> Self {
        Self::new_with_socket(crate::default_socket_path())
    }

    /// Create a new client targeting the given socket path.
    pub fn new_with_socket(socket_path: impl Into<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
            spawn: None,
            retry_policy: RetryPolicy::default(),
        }
    }

    /// Set spawn options to enable auto-spawning the server if not running.
    pub fn with_spawn(mut self, spawn: SpawnOptions) -> Self {
        self.spawn = Some(spawn);
        self
    }

    /// Return the target socket path.
    pub fn socket_path(&self) -> &str {
        &self.socket_path
    }

    /// Return the spawn options, if configured.
    pub fn spawn_options(&self) -> Option<&SpawnOptions> {
        self.spawn.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy
    }

    /// Connect to the server, spawning a managed process if configured.
    ///
    /// On success, returns an active `Connection` which owns the spawned child
    /// process (if one was spawned) so dropping the connection cleans up the child.
    pub async fn connect(self) -> Result<Connection> {
        let mut spawned_server = None;
        if let Some(spawn) = &self.spawn {
            let current_exe = env::current_exe().map_err(Error::Io)?;
            let config = ProcessConfig::new(
                current_exe,
                &self.socket_path,
                process::id(),
                spawn.log_filter.clone(),
                spawn.event_tap_enabled,
            );
            debug!("Spawning new server at {}", self.socket_path);
            let mut server = ServerProcess::new(config);
            server.start().await?;
            spawned_server = Some(server);
        }

        match self.try_connect_with_retries(spawned_server.as_mut()).await {
            Ok(mut connection) => {
                connection.set_server(spawned_server);
                Ok(connection)
            }
            Err(err) => {
                error!("Failed to connect to server: {}", err);
                let input_ok = permissions::input_monitoring_ok();
                let ax_ok = permissions::accessibility_ok();
                if !input_ok {
                    warn!("Input Monitoring not granted (CGPreflightListenEventAccess=false)");
                }
                if !ax_ok {
                    warn!("Accessibility not granted (AXIsProcessTrusted=false)");
                }
                if let Some(mut server) = spawned_server {
                    let _ = server.stop().await;
                }
                Err(err)
            }
        }
    }

    async fn try_connect(&self) -> Result<Connection> {
        match timeout(
            self.retry_policy.connect_timeout,
            Connection::connect_unix(&self.socket_path),
        )
        .await
        {
            Ok(Ok(connection)) => Ok(connection),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(Error::Ipc(format!(
                "Connection timeout after {:?}",
                self.retry_policy.connect_timeout
            ))),
        }
    }

    async fn try_connect_with_retries(
        &self,
        mut spawned_server: Option<&mut ServerProcess>,
    ) -> Result<Connection> {
        let mut last_error = None;

        if spawned_server.is_some() {
            debug!(
                "Polling for server readiness (timeout: {:?})",
                self.retry_policy.startup_poll_timeout
            );
            let start_time = tokio::time::Instant::now();
            let mut poll_interval = self.retry_policy.startup_initial_delay;
            while start_time.elapsed() < self.retry_policy.startup_poll_timeout {
                self.check_spawned_server(spawned_server.as_deref_mut())?;
                match self.try_connect().await {
                    Ok(connection) => {
                        info!("Connected to spawned server in {:?}", start_time.elapsed());
                        return Ok(connection);
                    }
                    Err(err) => {
                        last_error = Some(err);
                        self.check_spawned_server(spawned_server.as_deref_mut())?;
                        sleep(poll_interval).await;
                        poll_interval = self.retry_policy.next_startup_delay(poll_interval);
                    }
                }
            }
            debug!("Startup poll window elapsed; falling back to standard retries");
        }

        for attempt in 1..=self.retry_policy.connect_attempts {
            self.check_spawned_server(spawned_server.as_deref_mut())?;
            debug!(
                "Connection attempt {}/{}",
                attempt, self.retry_policy.connect_attempts
            );
            match self.try_connect().await {
                Ok(connection) => return Ok(connection),
                Err(err) => {
                    debug!("Connection attempt {} failed: {}", attempt, err);
                    last_error = Some(err);
                    self.check_spawned_server(spawned_server.as_deref_mut())?;
                    if attempt < self.retry_policy.connect_attempts {
                        sleep(self.retry_policy.connect_retry_delay).await;
                    }
                }
            }
        }

        Err(last_error.unwrap_or_else(|| {
            Error::Ipc("Failed to connect after all retry attempts".to_string())
        }))
    }

    fn check_spawned_server(&self, server: Option<&mut ServerProcess>) -> Result<()> {
        let Some(server) = server else {
            return Ok(());
        };
        match server.try_wait()? {
            Some(status) => Err(self.server_exited_before_connect(status)),
            None => Ok(()),
        }
    }

    fn server_exited_before_connect(&self, status: ExitStatus) -> Error {
        Error::ServerExitedBeforeConnect {
            socket_path: self.socket_path.clone(),
            status: status.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Read,
        os::unix::{net::UnixListener, process::ExitStatusExt},
        path::PathBuf,
        process, thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    use mrpc::{Message, Response};

    use super::*;

    #[tokio::test]
    async fn disconnecting_one_client_leaves_shared_server_for_another() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let tmp_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
        fs::create_dir_all(&tmp_dir).expect("create repository tmp directory");
        let tmp_dir = tmp_dir.canonicalize().expect("canonical repository tmp");
        let socket_path = tmp_dir.join(format!("c{}-{unique:x}.sock", process::id()));
        let listener = UnixListener::bind(&socket_path).expect("bind shared test socket");
        let server = thread::spawn(move || {
            let (mut first, _) = listener.accept().expect("accept first client");
            let (mut second, _) = listener.accept().expect("accept second client");
            let mut byte = [0_u8; 1];
            assert_eq!(first.read(&mut byte).expect("read first disconnect"), 0);

            let Message::Request(request) =
                Message::decode(&mut second).expect("decode second-client shutdown")
            else {
                panic!("expected shutdown request");
            };
            assert_eq!(request.method, "shutdown");
            Message::Response(Response {
                id: request.id,
                result: Ok(mrpc::serialize_value(&()).expect("serialize unit")),
            })
            .encode(&mut second)
            .expect("encode shutdown response");
        });

        let path = socket_path.to_str().expect("utf8 socket");
        let first = Client::new_with_socket(path)
            .connect()
            .await
            .expect("connect first client");
        let mut second = Client::new_with_socket(path)
            .connect()
            .await
            .expect("connect second client");

        first.close().await.expect("disconnect first client");
        second.shutdown().await.expect("second client shutdown");

        server.join().expect("shared server thread");
        let _ = fs::remove_file(socket_path);
    }

    #[test]
    fn default_retry_policy_preserves_existing_timing_contract() {
        let policy = Client::new_with_socket("/tmp/hotki.sock").retry_policy();

        assert_eq!(policy.startup_poll_timeout, Duration::from_millis(1000));
        assert_eq!(policy.startup_initial_delay, Duration::from_millis(10));
        assert_eq!(policy.startup_max_delay, Duration::from_millis(100));
        assert_eq!(policy.startup_delay_step, Duration::from_millis(10));
        assert_eq!(policy.connect_timeout, Duration::from_secs(5));
        assert_eq!(policy.connect_attempts, 5);
        assert_eq!(policy.connect_retry_delay, Duration::from_millis(200));
    }

    #[test]
    fn startup_poll_delay_caps_at_policy_maximum() {
        let policy = RetryPolicy::default();

        assert_eq!(
            policy.next_startup_delay(Duration::from_millis(10)),
            Duration::from_millis(20)
        );
        assert_eq!(
            policy.next_startup_delay(Duration::from_millis(100)),
            Duration::from_millis(100)
        );
    }

    #[test]
    fn server_exit_before_connect_error_is_typed() {
        let client = Client::new_with_socket("/tmp/hotki.sock");

        let Error::ServerExitedBeforeConnect {
            socket_path,
            status,
        } = client.server_exited_before_connect(ExitStatus::from_raw(7 << 8))
        else {
            panic!("expected typed early-exit error");
        };

        assert_eq!(socket_path, "/tmp/hotki.sock");
        assert!(status.contains('7'));
    }
}
