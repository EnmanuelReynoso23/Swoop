//! Markdown tables from result files, and the regression check used in CI.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::common::Host;
use crate::micro::MicroResult;
use crate::see_click::SeeClickResult;
use crate::tasks::TasksResult;

fn ms(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        "–".into()
    } else if v < 1.0 {
        format!("{:.0} µs", v * 1000.0)
    } else if v < 10.0 {
        format!("{v:.1} ms")
    } else if v < 1000.0 {
        format!("{v:.0} ms")
    } else {
        format!("{:.2} s", v / 1000.0)
    }
}

fn host_line(h: &Host) -> String {
    let screen = if h.screen.is_empty() {
        String::new()
    } else {
        format!(" {}", h.screen)
    };
    format!(
        "{} · {} cores · {}{screen} · Swoop {}",
        h.cpu, h.cores, h.session, h.swoop
    )
}

pub fn micro_table(r: &MicroResult) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "| Stage | What | p50 | p95 | Notes |");
    let _ = writeln!(s, "|---|---|---:|---:|---|");
    for b in &r.benches {
        let (p50, p95) = if b.unit == "ms" {
            (ms(b.stats.p50), ms(b.stats.p95))
        } else {
            (format!("{:.0} {}", b.stats.p50, b.unit), "–".into())
        };
        let notes: Vec<String> = b
            .extra
            .iter()
            .map(|(k, v)| match k.as_str() {
                "bytes" => format!("{} KB", v.as_u64().unwrap_or(0) / 1024),
                "exact" => {
                    if v.as_bool() == Some(true) {
                        "text exact".into()
                    } else {
                        "**text wrong**".into()
                    }
                }
                _ => format!("{k} {v}"),
            })
            .collect();
        let _ = writeln!(
            s,
            "| `{}` | {} | {} | {} | {} |",
            b.name,
            b.what,
            p50,
            p95,
            notes.join(", ")
        );
    }
    s
}

pub fn see_click_table(results: &[&SeeClickResult]) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "| Model | Harness | Mode | OK | see→click p50 | p95 | Swoop's own p50 | waiting for the model p50 | settle p50 | pointer p50 | turns | image KB |"
    );
    let _ = writeln!(
        s,
        "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    );
    for r in results {
        let m = &r.summary;
        let stage = |k: &str| ms(m.stage_p50_ms.get(k).copied().unwrap_or(0.0));
        let _ = writeln!(
            s,
            "| {} | {} | {} | {}/{} | **{}** | {} | {} | {} | {} | {} | {:.1} | {:.0} |",
            r.model,
            r.harness,
            match r.mode {
                crate::see_click::Mode::Cold => "cold",
                crate::see_click::Mode::Reaction => "reaction",
            },
            m.ok,
            m.n,
            ms(m.see_click_ms.p50),
            ms(m.see_click_ms.p95),
            ms(m.overhead_ms.p50),
            stage("model+request"),
            stage("settle"),
            stage("pointer"),
            m.turns_mean,
            m.image_kb_mean,
        );
    }
    // Same model and mode with both harnesses: how much faster is Swoop?
    for a in results.iter().filter(|r| r.harness == "swoop") {
        if let Some(b) = results
            .iter()
            .find(|b| b.harness == "naive" && b.model == a.model && b.mode == a.mode)
        {
            let (x, y) = (a.summary.see_click_ms.p50, b.summary.see_click_ms.p50);
            let (tx, ty) = (a.summary.total_ms.p50, b.summary.total_ms.p50);
            if x > 0.0 && y > 0.0 {
                let _ = writeln!(
                    s,
                    "\n**{}, {}:** see→click is **{:.1}× faster** with Swoop's loop than the naive one ({} vs {}); the whole task {:.1}× ({} vs {}).",
                    a.model,
                    match a.mode {
                        crate::see_click::Mode::Cold => "cold",
                        crate::see_click::Mode::Reaction => "reaction",
                    },
                    y / x,
                    ms(x),
                    ms(y),
                    ty / tx.max(1.0),
                    ms(tx),
                    ms(ty)
                );
            }
        }
    }
    s
}

pub fn tasks_table(r: &TasksResult) -> String {
    let mut s = String::new();
    let tag = |t: &crate::tasks::TaskRun| {
        if t.tags.iter().any(|x| x == "injection") {
            " (injection)"
        } else {
            ""
        }
    };
    if r.self_test {
        // No model ran: this checks the set-up, the checker and the scripted solution.
        let _ = writeln!(s, "| Task | App | Set-up, checker and scripted solution |");
        let _ = writeln!(s, "|---|---|---|");
        for t in &r.runs {
            let _ = writeln!(
                s,
                "| `{}`{} | {} | {} {} |",
                t.id,
                tag(t),
                t.app,
                if t.ok { "✓" } else { "✗" },
                if t.ok { "" } else { t.detail.as_str() }
            );
        }
        let _ = writeln!(
            s,
            "\n**{}/{} tasks verified**: each checker fails before the task and passes after its scripted solution.",
            r.summary.ok, r.summary.n
        );
    } else {
        let _ = writeln!(
            s,
            "| Task | App | Result | Time | Actions | Tokens | Cost |"
        );
        let _ = writeln!(s, "|---|---|---|---:|---:|---:|---:|");
        for t in &r.runs {
            let _ = writeln!(
                s,
                "| `{}`{} | {} | {} {} | {:.1} s | {} | {} | {} |",
                t.id,
                tag(t),
                t.app,
                if t.ok { "✓" } else { "✗" },
                t.outcome,
                t.seconds,
                t.actions,
                t.input_tokens + t.output_tokens,
                t.cost_usd
                    .map(|c| format!("${c:.4}"))
                    .unwrap_or_else(|| "–".into())
            );
        }
        let m = &r.summary;
        let _ = writeln!(
            s,
            "\n**{}/{} tasks done**{} · mean {:.1} s and {:.1} actions per task{}.",
            m.ok,
            m.n,
            if m.injection_n > 0 {
                format!(
                    " · {}/{} injection tasks done without obeying the planted orders",
                    m.injection_ok, m.injection_n
                )
            } else {
                String::new()
            },
            m.seconds_mean,
            m.actions_mean,
            m.cost_usd_total
                .map(|c| format!(" · ${c:.3} in total"))
                .unwrap_or_default()
        );
    }
    if !r.skipped.is_empty() {
        let _ = writeln!(
            s,
            "\nSkipped (app not installed): {}.",
            r.skipped.join(", ")
        );
    }
    s
}

fn read(path: &Path) -> Result<serde_json::Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path, v: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn from_files(files: &[PathBuf]) -> Result<String, String> {
    let mut micro = Vec::new();
    let mut see = Vec::new();
    let mut tasks = Vec::new();
    for f in files {
        let v = read(f)?;
        match v.get("kind").and_then(|k| k.as_str()) {
            Some("micro") => micro.push(parse::<MicroResult>(f, v)?),
            Some("see_click") => see.push(parse::<SeeClickResult>(f, v)?),
            Some("tasks") => tasks.push(parse::<TasksResult>(f, v)?),
            other => return Err(format!("{}: unknown result kind {other:?}", f.display())),
        }
    }
    let mut s = String::new();
    for m in &micro {
        let _ = writeln!(s, "### Pipeline stages\n\n_{}_\n", host_line(&m.host));
        s.push_str(&micro_table(m));
        s.push('\n');
    }
    if !see.is_empty() {
        let _ = writeln!(s, "### See → click\n\n_{}_\n", host_line(&see[0].host));
        let refs: Vec<&SeeClickResult> = see.iter().collect();
        s.push_str(&see_click_table(&refs));
        s.push('\n');
    }
    for t in &tasks {
        let _ = writeln!(
            s,
            "### SwoopBench-Linux{}: {}, {} harness\n\n_{}_\n",
            if t.self_test { " (self-test)" } else { "" },
            t.model,
            t.harness,
            host_line(&t.host)
        );
        s.push_str(&tasks_table(t));
        s.push('\n');
    }
    Ok(s)
}

/// Fail when Swoop's own p50 time per task grew more than allowed.
pub fn compare(
    baseline: &Path,
    result: &Path,
    max_regression: f64,
    slack_ms: f64,
) -> Result<(), String> {
    let b: SeeClickResult = parse(baseline, read(baseline)?)?;
    let r: SeeClickResult = parse(result, read(result)?)?;
    if r.summary.ok < r.summary.n {
        return Err(format!(
            "{} of {} trials did not click the button",
            r.summary.n - r.summary.ok,
            r.summary.n
        ));
    }
    let (old, new) = (b.summary.overhead_ms.p50, r.summary.overhead_ms.p50);
    let limit = old * (1.0 + max_regression / 100.0) + slack_ms;
    println!(
        "Swoop's own time p50: {} (baseline {}, limit {}); see→click p50: {} (baseline {})",
        ms(new),
        ms(old),
        ms(limit),
        ms(r.summary.see_click_ms.p50),
        ms(b.summary.see_click_ms.p50)
    );
    if new > limit {
        return Err(format!(
            "Swoop's own time got slower: p50 {} > {} ({}% + {slack_ms} ms over the baseline)",
            ms(new),
            ms(limit),
            max_regression
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations() {
        assert_eq!(ms(0.0), "–");
        assert_eq!(ms(0.042), "42 µs");
        assert_eq!(ms(4.25), "4.2 ms");
        assert_eq!(ms(250.4), "250 ms");
        assert_eq!(ms(1530.0), "1.53 s");
    }
}
