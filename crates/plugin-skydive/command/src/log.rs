//! A task's log: every message Jush and Skydive's service sent each other, as
//! it was sent, for whoever wants to know what a task's texts don't say.
//!
//! One JSON object a line: `at`, in milliseconds since the Unix epoch, `from`,
//! which is `jush` or `skydive`, and the `message`. The first of a connection
//! is the session as the service gets it. It holds no sign-in, which the
//! backend adds, and none of the pictures; of a binary message, a page of the
//! task's memory, it says the size.

use std::{io, path::Path};

use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use tokio::{io::AsyncWriteExt as _, sync::mpsc, task::JoinHandle};

use crate::tasks::now;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum From {
    Jush,
    Skydive,
}

#[derive(Serialize)]
struct Entry<'a, M: Serialize> {
    at: u64,
    from: From,
    message: &'a M,
}

pub struct Log {
    lines: mpsc::UnboundedSender<String>,
    writing: JoinHandle<()>,
}

impl Log {
    /// The log at `path`, which goes on where it ended.
    pub async fn open(path: &Path) -> io::Result<Self> {
        if let Some(directory) = path.parent() {
            tokio::fs::create_dir_all(directory).await?;
        }
        let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(path).await?;
        let (lines, mut written) = mpsc::unbounded_channel::<String>();
        let writing = tokio::spawn(async move {
            while let Some(line) = written.recv().await {
                let wrote = async {
                    file.write_all(line.as_bytes()).await?;
                    file.flush().await
                };
                if let Err(error) = wrote.await {
                    tracing::error!(event = "skydive_task.failed", op = "log", %error, "a task's log goes no further");
                    return;
                }
            }
        });
        Ok(Self { lines, writing })
    }

    /// Jush sent `message`.
    pub fn sent(&self, message: &Value) {
        self.line(From::Jush, message);
    }

    /// Jush sent a binary message of `bytes` bytes.
    pub fn sent_binary(&self, bytes: usize) {
        self.line(From::Jush, &json!({"bytes": bytes}));
    }

    /// The service sent `message`.
    pub fn heard(&self, message: &[u8]) {
        // A line break in JSON stands between its tokens alone.
        let message = String::from_utf8_lossy(message).replace(['\r', '\n'], " ");
        match serde_json::from_str::<&RawValue>(&message) {
            Ok(message) => self.line(From::Skydive, &message),
            Err(_) => self.line(From::Skydive, &message),
        }
    }

    fn line(&self, from: From, message: &impl Serialize) {
        let mut line = serde_json::to_string(&Entry { at: now(), from, message }).expect("a message is JSON");
        line.push('\n');
        // One that can't be written said so.
        let _gone = self.lines.send(line);
    }

    /// Resolves once all of it is written.
    pub async fn close(self) {
        drop(self.lines);
        let _written = self.writing.await;
    }
}
