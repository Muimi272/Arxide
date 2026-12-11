//! Invoke an explicitly configured Poppler executable with bounded I/O.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::timeout;

use super::cache::{MAX_BYTES, MAX_EDGE};

pub(super) type RenderFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<u8>, &'static str>> + Send + 'a>>;

pub(super) trait Renderer: Send + Sync {
    fn render<'a>(&'a self, pdf: &'a [u8]) -> RenderFuture<'a>;
}

pub(super) struct Poppler {
    executable: PathBuf,
}

impl Poppler {
    pub fn configure(executable: &Path) -> Option<Self> {
        if !executable.is_absolute() {
            return None;
        }
        let metadata = executable.metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            if metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
        }
        // On Windows, Command has special handling for .cmd and .bat scripts.
        #[cfg(windows)]
        if !executable
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            return None;
        }
        Some(Self {
            executable: executable.to_path_buf(),
        })
    }

    async fn invoke(&self, pdf: &[u8]) -> Result<Vec<u8>, &'static str> {
        let mut command = Command::new(&self.executable);
        command.env_clear();
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                command.env("SystemRoot", system_root);
            }
        }
        let mut child = command
            .args([
                "-f",
                "1",
                "-l",
                "1",
                "-singlefile",
                "-scale-to",
                &MAX_EDGE.to_string(),
                "-png",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "renderer_start_failed")?;
        let mut input = child.stdin.take().expect("piped input");
        let mut output = child
            .stdout
            .take()
            .expect("piped output")
            .take(MAX_BYTES as u64 + 1);
        let result = timeout(Duration::from_secs(10), async {
            let write = async move {
                input
                    .write_all(pdf)
                    .await
                    .map_err(|_| "renderer_input_failed")
            };
            let read = async {
                let mut bytes = Vec::new();
                output
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| "renderer_output_failed")?;
                if bytes.len() > MAX_BYTES {
                    return Err("renderer_output_limit");
                }
                Ok(bytes)
            };
            let ((), bytes) = tokio::try_join!(write, read)?;
            if child.wait().await.is_ok_and(|status| status.success()) {
                Ok(bytes)
            } else {
                Err("renderer_failed")
            }
        })
        .await;
        if !matches!(&result, Ok(Ok(_))) {
            // Reap the process after a timeout or broken pipe as well as on success.
            let _ = child.start_kill();
            let _ = timeout(Duration::from_secs(1), child.wait()).await;
        }
        result.unwrap_or(Err("renderer_timeout"))
    }
}

impl Renderer for Poppler {
    fn render<'a>(&'a self, pdf: &'a [u8]) -> RenderFuture<'a> {
        Box::pin(self.invoke(pdf))
    }
}
