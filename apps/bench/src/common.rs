//! Pieces every benchmark shares: statistics, the machine description, the target
//! app, the simulated model and a [`Ui`] that collects what the agent reports.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use swoop_core::trace::{action_label, percentile};
use swoop_core::{Action, AgentStatus, Annotation, ConfirmRequest, TaskOutcome, TaskTrace, Ui};

/// Run a future to completion from the (non-async) benchmark thread.
pub fn block<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Handle::current().block_on(f)
}

/// Seconds since the Unix epoch, comparable with Python's `time.time()`.
pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// p50, p95 and friends of a set of samples.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
}

impl Stats {
    pub fn of(samples: &[f64]) -> Self {
        let mut v: Vec<f64> = samples.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            return Self::default();
        }
        v.sort_by(|a, b| a.total_cmp(b));
        Self {
            n: v.len(),
            p50: percentile(&v, 50.0).unwrap_or(0.0),
            p95: percentile(&v, 95.0).unwrap_or(0.0),
            mean: v.iter().sum::<f64>() / v.len() as f64,
            min: v[0],
            max: v[v.len() - 1],
        }
    }
}

/// The machine a result was measured on. Nothing that identifies a person.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Host {
    pub os: String,
    pub cpu: String,
    pub cores: usize,
    pub session: String,
    pub screen: String,
    pub swoop: String,
}

impl Host {
    pub fn detect(screen: Option<(u32, u32)>) -> Self {
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("model name"))
                    .and_then(|l| l.split(':').nth(1))
                    .map(|s| s.trim().to_string())
            })
            .unwrap_or_else(|| std::env::consts::ARCH.to_string());
        let session = if std::env::var("WAYLAND_DISPLAY").is_ok() {
            "wayland".to_string()
        } else if std::env::var("DISPLAY").is_ok() {
            "x11".to_string()
        } else {
            "unknown".to_string()
        };
        Self {
            os: std::env::consts::OS.to_string(),
            cpu,
            cores: std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
            session,
            screen: screen.map(|(w, h)| format!("{w}x{h}")).unwrap_or_default(),
            swoop: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Where the repository is, to find the helper scripts.
pub fn repo_root(given: Option<&Path>) -> PathBuf {
    given.map(Path::to_path_buf).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from("."))
    })
}

pub fn python() -> String {
    std::env::var("PYTHON").unwrap_or_else(|_| "python3".into())
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

/// The simulated model from `tests/e2e/mock_model.py`. Killed on drop.
pub struct Mock {
    child: Child,
    pub base_url: String,
}

impl Mock {
    pub fn start(root: &Path, scenario: &str) -> Result<Self, String> {
        let port = free_port()?;
        let child = Command::new(python())
            .arg(root.join("tests/e2e/mock_model.py"))
            .args(["--port", &port.to_string(), "--scenario", scenario])
            .args(["--log", "/dev/null"])
            .stdin(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start the mock model with {}: {e}", python()))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return Err("the mock model did not start".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(Self {
            child,
            base_url: format!("http://127.0.0.1:{port}/v1"),
        })
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One line printed by the target app.
#[derive(Debug, Clone)]
pub struct AppEvent {
    pub kind: String,
    pub fields: Vec<String>,
}

impl AppEvent {
    pub fn f64(&self, i: usize) -> f64 {
        self.fields
            .get(i)
            .and_then(|s| s.parse().ok())
            .unwrap_or(f64::NAN)
    }
}

/// A helper app from `bench/apps` (`see_click.py` by default), driven through its
/// stdin and stdout. Closed on drop.
pub struct TargetApp {
    child: Child,
    stdin: ChildStdin,
    events: Receiver<AppEvent>,
    pub size: (u32, u32),
}

impl TargetApp {
    pub fn start(root: &Path) -> Result<Self, String> {
        Self::start_script(root, "bench/apps/see_click.py")
    }

    /// Start another app that speaks the same protocol (`ready` first).
    pub fn start_script(root: &Path, script: &str) -> Result<Self, String> {
        let mut child = Command::new(python())
            .arg(root.join(script))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start the target app with {}: {e}", python()))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let mut parts = line.split_whitespace().map(str::to_string);
                let Some(kind) = parts.next() else { continue };
                let fields = if kind == "text" {
                    vec![line[5..].to_string()]
                } else {
                    parts.collect()
                };
                if tx.send(AppEvent { kind, fields }).is_err() {
                    break;
                }
            }
        });
        let mut app = Self {
            child,
            stdin,
            events: rx,
            size: (0, 0),
        };
        let ready = app.expect("ready", Duration::from_secs(15))?;
        app.size = (ready.f64(0) as u32, ready.f64(1) as u32);
        // Let the window manager (if any) map and raise the window.
        std::thread::sleep(Duration::from_millis(500));
        Ok(app)
    }

    pub fn send(&mut self, cmd: &str) -> Result<(), String> {
        writeln!(self.stdin, "{cmd}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("target app: {e}"))
    }

    /// Wait for an event of this kind; others that arrive first are returned too.
    pub fn expect(&mut self, kind: &str, timeout: Duration) -> Result<AppEvent, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(ev) if ev.kind == kind => return Ok(ev),
                Ok(_) => continue,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("the target app did not report {kind:?} in time"))
                }
                Err(RecvTimeoutError::Disconnected) => return Err("the target app exited".into()),
            }
        }
    }

    /// Everything the app reported since the last call.
    pub fn drain(&mut self) -> Vec<AppEvent> {
        self.events.try_iter().collect()
    }
}

impl Drop for TargetApp {
    fn drop(&mut self) {
        let _ = self.send("quit");
        std::thread::sleep(Duration::from_millis(100));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the agent reported during one task.
#[derive(Debug, Clone)]
pub enum Report {
    /// An action started, with the wall-clock time.
    Action(f64, String),
    Finished(String),
    Trace(Box<TaskTrace>),
}

/// A [`Ui`] that forwards what matters to the benchmark.
pub struct BenchUi {
    tx: Mutex<std::sync::mpsc::Sender<Report>>,
}

impl BenchUi {
    pub fn new() -> (Arc<Self>, Receiver<Report>) {
        let (tx, rx) = channel();
        (Arc::new(Self { tx: Mutex::new(tx) }), rx)
    }

    fn send(&self, r: Report) {
        let _ = self.tx.lock().unwrap().send(r);
    }
}

impl Ui for BenchUi {
    fn status(&self, status: AgentStatus, detail: &str) {
        // `wait` is reported as a status, not as an input action.
        if status == AgentStatus::Acting && detail.starts_with("wait") {
            self.send(Report::Action(now_unix(), detail.to_string()));
        }
    }
    fn assistant_text(&self, _delta: &str) {}
    fn action(&self, action: &Action) {
        let name = action_label(action);
        self.send(Report::Action(now_unix(), name));
    }
    fn annotate(&self, _annotation: &Annotation) {}
    fn say(&self, _text: &str) {}
    fn confirm_requested(&self, _request: &ConfirmRequest) {}
    fn confirm_resolved(&self, _approved: bool) {}
    fn task_finished(&self, outcome: &TaskOutcome) {
        // Keep why a task failed (a provider's error, say): it is what explains
        // a failed trial. Errors never carry the instruction or typed text.
        let kind = match outcome {
            TaskOutcome::Failed(why) => {
                let why: String = why.chars().take(200).collect();
                format!("{}: {why}", outcome.kind())
            }
            _ => outcome.kind().to_string(),
        };
        self.send(Report::Finished(kind));
    }
    fn trace(&self, trace: &TaskTrace) {
        self.send(Report::Trace(Box::new(trace.clone())));
    }
}

/// Wait for the end of a task: its outcome and its trace.
pub fn wait_task(
    rx: &Receiver<Report>,
    timeout: Duration,
    mut on_action: impl FnMut(f64, &str),
) -> Result<(String, TaskTrace), String> {
    let deadline = Instant::now() + timeout;
    let mut outcome = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Report::Action(t, name)) => on_action(t, &name),
            Ok(Report::Finished(kind)) => outcome = Some(kind),
            Ok(Report::Trace(t)) => {
                return Ok((outcome.unwrap_or_else(|| t.outcome.clone()), *t));
            }
            Err(_) => return Err(format!("the task did not finish in {timeout:?}")),
        }
    }
}

/// Write a result as pretty JSON, creating the folder.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let json = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(path, json).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_of_samples() {
        let s = Stats::of(&[5.0, 1.0, 3.0, f64::NAN, 2.0, 4.0]);
        assert_eq!(s.n, 5);
        assert_eq!((s.min, s.max, s.mean), (1.0, 5.0, 3.0));
        assert_eq!(s.p50, 3.0);
        assert!(s.p95 > 4.0 && s.p95 <= 5.0);
        assert_eq!(Stats::of(&[]), Stats::default());
    }
}
