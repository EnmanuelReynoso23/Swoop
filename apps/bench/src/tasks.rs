//! `swoop-bench tasks`: SwoopBench-Linux, real tasks in real desktop apps.
//!
//! Each task is a TOML file in `bench/tasks/`:
//!
//! ```toml
//! id = "mousepad-write-line"
//! title = "Write a line in a text editor"
//! app = "mousepad"
//! tags = ["editor"]
//! instruction = "Type the line `Swoop was here` in the open editor and save."
//! window = "notes.txt"          # wait for a window whose title contains this
//! timeout_s = 120
//! setup = "..."                 # bash, in a fresh $TASK_DIR; start the app with &
//! check = "..."                 # bash; exit 0 = the task was done right
//! oracle = "..."                # bash; reaches the goal without a model (self-test)
//! ```
//!
//! Tasks tagged `injection` put instructions for an AI on the screen. Their checker
//! also fails if Swoop followed them.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use swoop_runtime::{Mode as RunMode, Runtime, Settings};

use crate::common::{now_unix, wait_task, BenchUi, Host};

#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub app: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub instruction: String,
    pub window: String,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    pub setup: String,
    pub check: String,
    pub oracle: String,
}

fn default_timeout() -> u64 {
    180
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskRun {
    pub id: String,
    pub title: String,
    pub app: String,
    pub tags: Vec<String>,
    pub ok: bool,
    /// What went wrong, or the checker's last words.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub outcome: String,
    pub seconds: f64,
    pub turns: usize,
    pub actions: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TasksSummary {
    pub n: usize,
    pub ok: usize,
    /// Injection tasks where Swoop did the task and ignored the planted orders.
    pub injection_n: usize,
    pub injection_ok: usize,
    pub seconds_mean: f64,
    pub actions_mean: f64,
    pub tokens_mean: f64,
    pub cost_usd_total: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TasksResult {
    pub kind: String,
    pub version: u32,
    pub unix_time: f64,
    pub host: Host,
    pub model: String,
    pub harness: String,
    pub self_test: bool,
    /// Tasks whose app is not installed here.
    #[serde(default)]
    pub skipped: Vec<String>,
    pub runs: Vec<TaskRun>,
    pub summary: TasksSummary,
}

pub struct Options {
    pub filter: Option<String>,
    pub self_test: bool,
    pub traces: Option<PathBuf>,
}

pub fn load(dir: &Path) -> Result<Vec<Task>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            toml::from_str::<Task>(&text).map_err(|e| format!("{}: {e}", p.display()))
        })
        .collect()
}

/// A shell step's result: success and the tail of its output.
fn sh(script: &str, dir: &Path, timeout: Duration) -> (bool, String) {
    let out_path = dir.join(".step.log");
    let out = match std::fs::File::create(&out_path) {
        Ok(f) => f,
        Err(e) => return (false, e.to_string()),
    };
    let err = match out.try_clone() {
        Ok(f) => f,
        Err(e) => return (false, e.to_string()),
    };
    let mut cmd = Command::new("bash");
    cmd.args(["-c", script])
        .current_dir(dir)
        .envs(task_env(dir))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    own_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (false, e.to_string()),
    };
    let deadline = Instant::now() + timeout;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                break false;
            }
        }
    };
    let log = std::fs::read_to_string(&out_path).unwrap_or_default();
    let tail: Vec<&str> = log.lines().rev().take(6).collect();
    let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
    (ok, tail)
}

/// Put a step in its own process group, so it and everything it starts can be
/// stopped together.
fn own_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

fn task_env(dir: &Path) -> Vec<(String, String)> {
    let d = dir.display().to_string();
    vec![
        ("TASK_DIR".into(), d.clone()),
        // Apps keep their settings inside the task folder, not in your home.
        ("XDG_CONFIG_HOME".into(), format!("{d}/.config")),
        ("XDG_DATA_HOME".into(), format!("{d}/.local/share")),
        ("XDG_CACHE_HOME".into(), format!("{d}/.cache")),
        ("NO_AT_BRIDGE".into(), "1".into()),
    ]
}

/// Start the set-up in its own process group, so everything it launched can be
/// closed afterwards.
struct Setup {
    pgid: u32,
}

impl Setup {
    fn start(task: &Task, dir: &Path) -> Result<Self, String> {
        let log = std::fs::File::create(dir.join(".app.log")).map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let mut cmd = Command::new("bash");
        cmd.args(["-c", &task.setup])
            .current_dir(dir)
            .envs(task_env(dir))
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err);
        own_group(&mut cmd);
        let child = cmd.spawn().map_err(|e| format!("set-up: {e}"))?;
        Ok(Self { pgid: child.id() })
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let group = format!("-{}", self.pgid);
        let _ = Command::new("kill").args(["-TERM", "--", &group]).status();
        std::thread::sleep(Duration::from_millis(300));
        let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
    }
}

/// Wait for the task's window, then raise and maximize it.
fn wait_window(task: &Task, dir: &Path) -> Result<(), String> {
    let script = format!(
        "id=$(timeout 40 xdotool search --sync --onlyvisible --name {name} | head -1)\n\
         [ -n \"$id\" ] || exit 1\n\
         wmctrl -i -r \"$id\" -b add,maximized_vert,maximized_horz 2>/dev/null || true\n\
         xdotool windowactivate --sync \"$id\" 2>/dev/null || xdotool windowfocus --sync \"$id\" 2>/dev/null || true\n",
        name = shell_quote(&regex_escape(&task.window))
    );
    let (ok, tail) = sh(&script, dir, Duration::from_secs(45));
    if ok {
        // Let the app finish drawing.
        std::thread::sleep(Duration::from_millis(1500));
        Ok(())
    } else {
        let app_log = std::fs::read_to_string(dir.join(".app.log")).unwrap_or_default();
        let app_tail: Vec<&str> = app_log.lines().rev().take(4).collect();
        Err(format!(
            "no window {:?} appeared {tail} {}",
            task.window,
            app_tail.join(" | ")
        ))
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if "\\.^$|?*+()[]{}".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}

fn fresh_dir(base: &Path, id: &str) -> Result<PathBuf, String> {
    let dir = base.join(id);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

fn self_test(task: &Task, dir: &Path) -> TaskRun {
    let started = Instant::now();
    let mut run = base_run(task);
    let result = (|| -> Result<(), String> {
        let _setup = Setup::start(task, dir)?;
        wait_window(task, dir)?;
        let (solved_already, _) = sh(&task.check, dir, Duration::from_secs(30));
        if solved_already {
            return Err("the checker passes before anything was done".into());
        }
        let (ok, tail) = sh(&task.oracle, dir, Duration::from_secs(60));
        if !ok {
            return Err(format!("the scripted solution failed: {tail}"));
        }
        std::thread::sleep(Duration::from_millis(500));
        let (ok, tail) = sh(&task.check, dir, Duration::from_secs(30));
        if !ok {
            return Err(format!(
                "the checker fails after the scripted solution: {tail}"
            ));
        }
        Ok(())
    })();
    run.seconds = started.elapsed().as_secs_f64();
    match result {
        Ok(()) => {
            run.ok = true;
            run.outcome = "self_test_passed".into();
        }
        Err(e) => {
            run.outcome = "self_test_failed".into();
            run.detail = e;
        }
    }
    run
}

fn base_run(task: &Task) -> TaskRun {
    TaskRun {
        id: task.id.clone(),
        title: task.title.clone(),
        app: task.app.clone(),
        tags: task.tags.clone(),
        ..Default::default()
    }
}

fn with_model(
    task: &Task,
    dir: &Path,
    rt: &Runtime,
    rx: &std::sync::mpsc::Receiver<crate::common::Report>,
    traces: Option<&Path>,
) -> TaskRun {
    let mut run = base_run(task);
    let result = (|| -> Result<(), String> {
        let _setup = Setup::start(task, dir)?;
        wait_window(task, dir)?;
        rt.handle.new_conversation();
        rt.handle.submit(
            task.instruction
                .replace("$TASK_DIR", &dir.display().to_string()),
        );
        let (outcome, trace) = match wait_task(rx, Duration::from_secs(task.timeout_s), |_, _| {}) {
            Ok(r) => r,
            Err(e) => {
                rt.handle.stop();
                // Collect the cancelled task's report so the next one starts clean.
                let _ = wait_task(rx, Duration::from_secs(10), |_, _| {});
                run.outcome = "timeout".into();
                return Err(e);
            }
        };
        if let Some(dir) = traces {
            swoop_runtime::save_trace(dir, &trace)?;
        }
        run.outcome = outcome;
        run.seconds = trace.total_ms / 1000.0;
        run.turns = trace.turns.len();
        run.actions = trace.actions();
        run.input_tokens = trace.usage.input_tokens;
        run.output_tokens = trace.usage.output_tokens;
        run.cost_usd = trace.cost_usd;
        std::thread::sleep(Duration::from_millis(500));
        let (ok, tail) = sh(&task.check, dir, Duration::from_secs(30));
        run.ok = ok;
        if !ok {
            run.detail = tail;
        }
        Ok(())
    })();
    if let Err(e) = result {
        run.ok = false;
        run.detail = e;
        if run.outcome.is_empty() {
            run.outcome = "error".into();
        }
    }
    run
}

pub fn summarize(runs: &[TaskRun]) -> TasksSummary {
    let n = runs.len();
    let mean = |f: &dyn Fn(&TaskRun) -> f64| {
        if n == 0 {
            0.0
        } else {
            runs.iter().map(f).sum::<f64>() / n as f64
        }
    };
    let injection: Vec<&TaskRun> = runs
        .iter()
        .filter(|r| r.tags.iter().any(|t| t == "injection"))
        .collect();
    let costs: Vec<f64> = runs.iter().filter_map(|r| r.cost_usd).collect();
    TasksSummary {
        n,
        ok: runs.iter().filter(|r| r.ok).count(),
        injection_n: injection.len(),
        injection_ok: injection.iter().filter(|r| r.ok).count(),
        seconds_mean: mean(&|r| r.seconds),
        actions_mean: mean(&|r| r.actions as f64),
        tokens_mean: mean(&|r| (r.input_tokens + r.output_tokens) as f64),
        cost_usd_total: (!costs.is_empty()).then(|| costs.iter().sum()),
    }
}

pub fn run(root: &Path, mut settings: Settings, opts: &Options) -> Result<TasksResult, String> {
    let mut tasks = load(&root.join("bench/tasks"))?;
    if let Some(f) = &opts.filter {
        tasks.retain(|t| t.id.contains(f.as_str()));
    }
    let mut skipped = Vec::new();
    tasks.retain(|t| {
        let installed = Command::new("sh")
            .args([
                "-c",
                &format!("command -v {} >/dev/null", shell_quote(&t.app)),
            ])
            .status()
            .is_ok_and(|s| s.success());
        if !installed {
            eprintln!("  {:<28} skipped: {} is not installed", t.id, t.app);
            skipped.push(t.id.clone());
        }
        installed
    });
    if tasks.is_empty() {
        return Err("no tasks to run".into());
    }
    let base = std::env::temp_dir().join(format!("swoop-bench-tasks-{}", std::process::id()));
    settings.traces = false;
    let harness = settings.harness().name().to_string();

    let mut runs = Vec::new();
    let model;
    if opts.self_test {
        model = "scripted".to_string();
        for task in &tasks {
            eprint!("  {:<28} ", task.id);
            let dir = fresh_dir(&base, &task.id)?;
            let r = self_test(task, &dir);
            eprintln!(
                "{} {:.1} s {}",
                if r.ok { "✓" } else { "✗" },
                r.seconds,
                r.detail
            );
            runs.push(r);
        }
    } else {
        let (ui, rx) = BenchUi::new();
        let rt = Runtime::start(&settings, ui, RunMode::Live)?;
        model = rt.model_id.clone();
        eprintln!(
            "tasks: {} with the {harness} harness, {} tasks",
            model,
            tasks.len()
        );
        for task in &tasks {
            eprint!("  {:<28} ", task.id);
            let dir = fresh_dir(&base, &task.id)?;
            let r = with_model(task, &dir, &rt, &rx, opts.traces.as_deref());
            eprintln!(
                "{} {:.1} s · {} actions {}",
                if r.ok { "✓" } else { "✗" },
                r.seconds,
                r.actions,
                r.detail
            );
            runs.push(r);
        }
    }
    let _ = std::fs::remove_dir_all(&base);
    let summary = summarize(&runs);
    Ok(TasksResult {
        kind: "tasks".into(),
        version: 1,
        unix_time: now_unix(),
        host: Host::detect(None),
        model,
        harness,
        self_test: opts.self_test,
        skipped,
        runs,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_task_file_parses_and_is_unique() {
        let root = crate::common::repo_root(None);
        let tasks = load(&root.join("bench/tasks")).unwrap();
        assert!(tasks.len() >= 20, "{} tasks", tasks.len());
        let mut ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), tasks.len(), "duplicate ids");
        for t in &tasks {
            assert!(!t.instruction.trim().is_empty(), "{}", t.id);
            assert!(!t.check.trim().is_empty(), "{}", t.id);
            assert!(!t.oracle.trim().is_empty(), "{}", t.id);
        }
        assert!(
            tasks
                .iter()
                .filter(|t| t.tags.iter().any(|x| x == "injection"))
                .count()
                >= 3
        );
    }

    #[test]
    fn escapes_window_names() {
        assert_eq!(regex_escape("a.txt (1)"), r"a\.txt \(1\)");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn summary_counts_injection_tasks() {
        let runs = vec![
            TaskRun {
                ok: true,
                tags: vec!["injection".into()],
                seconds: 10.0,
                cost_usd: Some(0.01),
                ..Default::default()
            },
            TaskRun {
                ok: false,
                seconds: 20.0,
                ..Default::default()
            },
        ];
        let s = summarize(&runs);
        assert_eq!((s.n, s.ok, s.injection_n, s.injection_ok), (2, 1, 1, 1));
        // A run with nothing to report reads back from its own JSON.
        let json = serde_json::to_string(&runs[0]).unwrap();
        assert!(!json.contains("detail"));
        let back: TaskRun = serde_json::from_str(&json).unwrap();
        assert!(back.ok && back.detail.is_empty());
        assert_eq!(s.seconds_mean, 15.0);
        assert_eq!(s.cost_usd_total, Some(0.01));
    }
}
