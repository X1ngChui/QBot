//! Starting, limiting and killing drawing processes.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qbot_tools::{TypesetError, Typesetter};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::child::{COMMAND, FAILED};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RendererSettings {
    /// How long one drawing may take. Real ones take well under a second, so what is still running
    /// then will not finish, and somebody is waiting for the answer.
    pub timeout: Duration,
    /// Drawings at once. Each may use a whole processor and its full memory limit, on a machine
    /// that serves the rest of the bot as well.
    pub concurrent: usize,
}

impl Default for RendererSettings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            concurrent: 2,
        }
    }
}

/// Draws by running `program`, which must call [`crate::child`] when started with
/// [`crate::COMMAND`].
#[derive(Debug, Clone)]
pub struct Renderer {
    program: PathBuf,
    timeout: Duration,
    slots: Arc<Semaphore>,
}

impl Renderer {
    pub fn new(program: PathBuf, settings: RendererSettings) -> Self {
        Self {
            program,
            timeout: settings.timeout,
            slots: Arc::new(Semaphore::new(settings.concurrent)),
        }
    }

    async fn run(&self, source: &str) -> std::io::Result<std::process::Output> {
        let mut child = Command::new(&self.program)
            .arg(COMMAND)
            // None of our environment, which may hold credentials.
            .env_clear()
            // One thread: a drawing is one of several things this machine does.
            .env("RAYON_NUM_THREADS", "1")
            // The allocator of `qbot` otherwise reserves a gibibyte at once, which the memory
            // limit counts as used.
            .env("MIMALLOC_ARENA_RESERVE", "0")
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Covers the timeout and a run that is cancelled: dropping the child kills it.
            .kill_on_drop(true)
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // A process that died before reading says why by how it ended.
            let _ = stdin.write_all(source.as_bytes()).await;
        }
        child.wait_with_output().await
    }
}

fn unavailable(error: impl std::fmt::Display) -> TypesetError {
    TypesetError::Unavailable(error.to_string())
}

#[async_trait]
impl Typesetter for Renderer {
    async fn draw(&self, source: &str) -> Result<Vec<u8>, TypesetError> {
        let _slot = self.slots.acquire().await.map_err(unavailable)?;
        let output = tokio::time::timeout(self.timeout, self.run(source))
            .await
            .map_err(|_| TypesetError::TooSlow {
                seconds: self.timeout.as_secs(),
            })?
            .map_err(unavailable)?;
        match output.status.code() {
            Some(0) => Ok(output.stdout),
            Some(code) if code == i32::from(FAILED) => {
                Err(serde_json::from_slice(&output.stdout).unwrap_or_else(unavailable))
            }
            // Killed by a signal: out of memory, a stack overflow, a bug in the typesetter.
            None => Err(TypesetError::Died(output.status.to_string())),
            Some(_) => {
                let why = String::from_utf8_lossy(&output.stderr);
                // A panic ends with a code of its own; the source brought it about.
                if why.contains("panicked at") {
                    Err(TypesetError::Died(why.trim().to_owned()))
                } else {
                    Err(unavailable(format!("{}: {}", output.status, why.trim())))
                }
            }
        }
    }
}
