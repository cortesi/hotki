use std::{
    path::PathBuf,
    process::{Child, Command, ExitStatus},
    thread,
    time::{self, Duration},
};

use tokio::time::{Instant, sleep};
use tracing::{debug, info, warn};

use crate::{Error, Result};

/// Time to wait for graceful shutdown after SIGTERM before escalating.
const TERM_WAIT_TIMEOUT_MS: u64 = 300;
/// Poll interval while waiting for graceful exit.
const TERM_POLL_INTERVAL_MS: u64 = 10;
const SERVER_FLAG: &str = "--server";
const SOCKET_FLAG: &str = "--socket";
const DISABLE_EVENT_TAP_FLAG: &str = "--disable-event-tap";

pub(crate) const PARENT_PID_FLAG: &str = "--parent-pid";
pub(crate) const LOG_FILTER_FLAG: &str = "--log-filter";

#[inline]
fn send_sigterm(pid: libc::pid_t) {
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
}

async fn wait_exit_async(child: &mut Child, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_status)) => return true,
            Ok(None) => sleep(Duration::from_millis(TERM_POLL_INTERVAL_MS)).await,
            Err(_) => break,
        }
    }
    false
}

fn wait_exit_sync(child: &mut Child, timeout_ms: u64) -> bool {
    let start = time::Instant::now();
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        thread::sleep(Duration::from_millis(TERM_POLL_INTERVAL_MS));
    }
    false
}

async fn terminate_child_async(child: &mut Child) -> Result<()> {
    let pid = child.id() as libc::pid_t;
    send_sigterm(pid);
    if wait_exit_async(child, TERM_WAIT_TIMEOUT_MS).await {
        info!("Server process exited gracefully");
        return Ok(());
    }
    warn!("Graceful stop timed out; escalating to SIGKILL");
    child.kill().map_err(Error::Io)?;
    match child.wait() {
        Ok(status) => info!("Server process killed: {:?}", status),
        Err(e) => warn!("Failed to wait for killed process: {}", e),
    }
    Ok(())
}

fn terminate_child_sync(mut child: Child) {
    let pid = child.id() as libc::pid_t;
    send_sigterm(pid);
    if wait_exit_sync(&mut child, TERM_WAIT_TIMEOUT_MS) {
        return;
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Configuration for launching a hotkey server process.
///
/// The server is spawned with the parent's unmodified environment. All
/// server-specific state (parent PID, log filter) is passed via CLI
/// arguments so nothing hotki wants the backend to know ever leaks into
/// grandchild processes such as shell actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessConfig {
    /// Path to the executable
    executable: PathBuf,
    /// Socket path for IPC communication
    socket_path: String,
    /// PID of the parent client process
    parent_pid: u32,
    /// Optional log filter directive
    log_filter: Option<String>,
    /// Whether the keyboard event tap is enabled
    event_tap_enabled: bool,
}

impl ProcessConfig {
    /// Create a new process configuration with typed options.
    pub(crate) fn new(
        executable: impl Into<PathBuf>,
        socket_path: impl Into<String>,
        parent_pid: u32,
        log_filter: Option<String>,
        event_tap_enabled: bool,
    ) -> Self {
        Self {
            executable: executable.into(),
            socket_path: socket_path.into(),
            parent_pid,
            log_filter,
            event_tap_enabled,
        }
    }

    /// Return the executable path.
    #[cfg(test)]
    pub(crate) fn executable(&self) -> &PathBuf {
        &self.executable
    }

    /// Return the socket path.
    #[cfg(test)]
    pub(crate) fn socket_path(&self) -> &str {
        &self.socket_path
    }

    /// Return the parent PID.
    #[cfg(test)]
    pub(crate) fn parent_pid(&self) -> u32 {
        self.parent_pid
    }

    /// Return the log filter, if set.
    #[cfg(test)]
    pub(crate) fn log_filter(&self) -> Option<&str> {
        self.log_filter.as_deref()
    }

    /// Return whether the keyboard event tap is enabled.
    #[cfg(test)]
    pub(crate) fn event_tap_enabled(&self) -> bool {
        self.event_tap_enabled
    }

    /// Build the command-line arguments in a single pass.
    pub(crate) fn args(&self) -> Vec<String> {
        let mut args = vec![
            SERVER_FLAG.to_string(),
            SOCKET_FLAG.to_string(),
            self.socket_path.clone(),
            PARENT_PID_FLAG.to_string(),
            self.parent_pid.to_string(),
        ];
        if let Some(log_filter) = &self.log_filter {
            args.push(LOG_FILTER_FLAG.to_string());
            args.push(log_filter.clone());
        }
        if !self.event_tap_enabled {
            args.push(DISABLE_EVENT_TAP_FLAG.to_string());
        }
        args
    }

    /// Build a `Command` configured to launch the server process.
    pub(crate) fn to_command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command.args(self.args());
        command
    }
}

/// A managed server process for hotkey handling
pub struct ServerProcess {
    child: Option<Child>,
    config: ProcessConfig,
}

impl ServerProcess {
    /// Create a new server process with the given configuration
    pub(crate) fn new(config: ProcessConfig) -> Self {
        Self {
            child: None,
            config,
        }
    }

    /// Start the server process
    pub(crate) async fn start(&mut self) -> Result<()> {
        if self.is_running()? {
            return Err(Error::HotkeyOperation(
                "Server is already running".to_string(),
            ));
        }
        self.child = None;

        debug!("Starting server process: {:?}", self.config.executable);
        debug!("Server args: {:?}", self.config.args());

        let mut command = self.config.to_command();
        let mut child = command.spawn().map_err(Error::Io)?;

        let pid = child.id();
        debug!("Server process spawned with PID: {}", pid);

        if let Some(status) = child.try_wait().map_err(Error::Io)? {
            return Err(Error::HotkeyOperation(format!(
                "Server process died during startup: {status}"
            )));
        }

        self.child = Some(child);
        Ok(())
    }

    /// Stop the server process
    pub(crate) async fn stop(&mut self) -> Result<()> {
        let Some(child) = self.child.as_mut() else {
            return Ok(());
        };

        info!("Stopping server process");
        if let Some(status) = child.try_wait().map_err(Error::Io)? {
            info!("Server process already exited: {:?}", status);
            self.child = None;
            return Ok(());
        }

        let res = terminate_child_async(child).await;
        if res.is_ok() {
            self.child = None;
        }
        res
    }

    /// Poll for process exit without blocking.
    pub(crate) fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        child.try_wait().map_err(Error::Io)
    }

    /// Check if the server process is currently running.
    pub(crate) fn is_running(&mut self) -> Result<bool> {
        let Some(child) = self.child.as_mut() else {
            return Ok(false);
        };
        Ok(child.try_wait().map_err(Error::Io)?.is_none())
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take()
            && let Ok(None) = child.try_wait()
        {
            debug!("ServerProcess dropped while still running, attempting to stop");
            terminate_child_sync(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_config_args() {
        let config = ProcessConfig::new(
            "/usr/bin/test",
            "/tmp/test.sock",
            1234,
            Some("debug".to_string()),
            true,
        );

        assert_eq!(config.executable(), &PathBuf::from("/usr/bin/test"));
        assert_eq!(config.socket_path(), "/tmp/test.sock");
        assert_eq!(config.parent_pid(), 1234);
        assert_eq!(config.log_filter(), Some("debug"));
        assert!(config.event_tap_enabled());
        assert_eq!(
            config.args(),
            vec![
                "--server",
                "--socket",
                "/tmp/test.sock",
                "--parent-pid",
                "1234",
                "--log-filter",
                "debug",
            ]
        );
    }

    #[test]
    fn test_process_config_disable_event_tap() {
        let config = ProcessConfig::new("/usr/bin/test", "/tmp/test.sock", 1234, None, false);

        assert_eq!(
            config.args(),
            vec![
                "--server",
                "--socket",
                "/tmp/test.sock",
                "--parent-pid",
                "1234",
                "--disable-event-tap",
            ]
        );
    }

    #[tokio::test]
    async fn test_server_process_lifecycle_and_stop() {
        use std::os::unix::fs::PermissionsExt;

        let tmp_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let script_path = tmp_dir.join(format!("test_sleep_{}.sh", std::process::id()));
        std::fs::write(&script_path, "#!/bin/sh\nsleep 10\n").unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let config = ProcessConfig::new(
            &script_path,
            "/tmp/test.sock",
            std::process::id(),
            None,
            true,
        );
        let mut proc = ServerProcess::new(config);
        assert!(!proc.is_running().unwrap());
        assert_eq!(proc.try_wait().unwrap(), None);

        proc.start().await.unwrap();
        assert!(proc.is_running().unwrap());
        assert_eq!(proc.try_wait().unwrap(), None);

        assert!(proc.stop().await.is_ok());
        assert!(!proc.is_running().unwrap());
        assert_eq!(proc.try_wait().unwrap(), None);

        // Idempotent stop
        assert!(proc.stop().await.is_ok());

        let _ = std::fs::remove_file(&script_path);
    }

    #[tokio::test]
    async fn test_server_process_drop_cleans_up_child() {
        use std::os::unix::fs::PermissionsExt;

        let tmp_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let script_path = tmp_dir.join(format!("test_drop_{}.sh", std::process::id()));
        std::fs::write(&script_path, "#!/bin/sh\nsleep 10\n").unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let config = ProcessConfig::new(
            &script_path,
            "/tmp/test.sock",
            std::process::id(),
            None,
            true,
        );
        let mut proc = ServerProcess::new(config);
        proc.start().await.unwrap();
        let pid = proc.child.as_ref().unwrap().id() as libc::pid_t;
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);

        drop(proc);

        // Child process should be terminated by drop
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);

        let _ = std::fs::remove_file(&script_path);
    }

    #[tokio::test]
    async fn test_server_process_startup_nonexistent() {
        let config = ProcessConfig::new(
            "/nonexistent/hotki_test_bin",
            "/tmp/test.sock",
            1234,
            None,
            true,
        );
        let mut proc = ServerProcess::new(config);
        assert!(proc.start().await.is_err());
        assert!(!proc.is_running().unwrap());
    }

    #[tokio::test]
    async fn test_server_process_already_stopped() {
        let config = ProcessConfig::new("/bin/echo", "/tmp/test.sock", 1234, None, true);
        let mut proc = ServerProcess::new(config);
        // echo will run and exit quickly
        let _ = proc.start().await;
        // stop on an already exited or empty process is Ok
        assert!(proc.stop().await.is_ok());
    }
}
