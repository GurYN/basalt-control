//! Line logs and one-shot commands (uv sync, doctor, convert) whose output the UI follows.

use serde::Serialize;
use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// A bounded log; every line has a sequence number so a client can ask for what is new.
#[derive(Default)]
pub struct LogBuf {
    lines: VecDeque<(u64, String)>,
    next: u64,
}
pub type Log = Arc<Mutex<LogBuf>>;

#[derive(Serialize)]
pub struct LogPage {
    pub next: u64,
    pub lines: Vec<String>,
}

impl LogBuf {
    const CAP: usize = 4000;
    pub fn push(&mut self, line: String) {
        if self.lines.len() == Self::CAP {
            self.lines.pop_front();
        }
        self.lines.push_back((self.next, line));
        self.next += 1;
    }
    pub fn tail(&self, n: usize) -> Vec<String> {
        self.lines
            .iter()
            .rev()
            .take(n)
            .rev()
            .map(|(_, l)| l.clone())
            .collect()
    }
    pub fn since(&self, seq: u64) -> LogPage {
        LogPage {
            next: self.next,
            lines: self
                .lines
                .iter()
                .filter(|(n, _)| *n >= seq)
                .map(|(_, l)| l.clone())
                .collect(),
        }
    }
}

/// Drops ANSI colour sequences and control characters from one line.
fn clean(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

const MAX_LINE: usize = 64 * 1024;

async fn pump(mut r: impl AsyncRead + Unpin, log: Log) {
    let mut buf = [0u8; 8192];
    let mut line: Vec<u8> = Vec::new();
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &buf[..n] {
            // A carriage return ends a progress line as a newline does.
            if b == b'\n' || b == b'\r' {
                if !line.is_empty() {
                    log.lock().unwrap().push(clean(&line));
                    line.clear();
                }
            } else if line.len() < MAX_LINE {
                // A program that never ends its line must not grow this without end.
                line.push(b);
            }
        }
    }
    if !line.is_empty() {
        log.lock().unwrap().push(clean(&line));
    }
}

/// Starts a command with no window and no stdin, its two outputs going to the log.
pub fn spawn_logged(mut cmd: Command, log: &Log) -> std::io::Result<Child> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = cmd.spawn()?;
    if let Some(o) = child.stdout.take() {
        tokio::spawn(pump(o, log.clone()));
    }
    if let Some(e) = child.stderr.take() {
        tokio::spawn(pump(e, log.clone()));
    }
    Ok(child)
}

pub struct Job {
    pub id: u64,
    pub title: String,
    pub log: Log,
    /// "running", "done" or "failed (...)".
    pub status: Mutex<String>,
}

#[derive(Serialize)]
pub struct JobView {
    pub id: u64,
    pub title: String,
    pub status: String,
}

#[derive(Default)]
pub struct Jobs {
    list: Mutex<Vec<Arc<Job>>>,
}

impl Jobs {
    pub fn views(&self) -> Vec<JobView> {
        let l = self.list.lock().unwrap();
        l.iter()
            .rev()
            .map(|j| JobView {
                id: j.id,
                title: j.title.clone(),
                status: j.status.lock().unwrap().clone(),
            })
            .collect()
    }
    pub fn get(&self, id: u64) -> Option<Arc<Job>> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }
    /// Runs the command in the background and returns the job's id.
    pub fn run(&self, title: String, cmd: Command) -> u64 {
        let mut l = self.list.lock().unwrap();
        let id = l.last().map_or(1, |j| j.id + 1);
        let job = Arc::new(Job {
            id,
            title,
            log: Log::default(),
            status: Mutex::new("running".into()),
        });
        if l.len() >= 30 {
            l.remove(0);
        }
        l.push(job.clone());
        drop(l);
        tokio::spawn(async move {
            let status = match spawn_logged(cmd, &job.log) {
                Err(e) => format!("failed (could not start: {e})"),
                Ok(mut child) => match child.wait().await {
                    Ok(s) if s.success() => "done".to_string(),
                    Ok(s) => format!(
                        "failed (exit code {})",
                        s.code().map_or("?".into(), |c| c.to_string())
                    ),
                    Err(e) => format!("failed ({e})"),
                },
            };
            // The readers may still hold the last lines; give them a moment before the verdict shows.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            job.log.lock().unwrap().push(format!("[{status}]"));
            *job.status.lock().unwrap() = status;
        });
        id
    }
}
