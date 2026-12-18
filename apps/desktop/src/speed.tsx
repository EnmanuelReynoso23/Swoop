// The Speed section of the settings: how long recent tasks took, and where the
// time went. Stages are grouped into five series so each color stays readable.
import { useEffect, useState } from "react";
import { api, duration, on, type SpeedReport, type TraceSummary } from "./api";
import { t } from "./i18n";

type Group = "model" | "screen" | "hands" | "waiting" | "swoop";

// Fixed order; the colors are a validated dark categorical set (see styles.css).
const GROUPS: { id: Group; stages: string[] }[] = [
  { id: "model", stages: ["model", "request", "ground"] },
  { id: "screen", stages: ["capture", "settle", "a11y"] },
  { id: "hands", stages: ["pointer", "input"] },
  { id: "waiting", stages: ["wait", "confirm", "paused"] },
  { id: "swoop", stages: ["other"] },
];

function groupMs(task: TraceSummary, g: (typeof GROUPS)[number]): number {
  return g.stages.reduce((sum, s) => sum + (task.stages[s] ?? 0), 0);
}

type Tip = { x: number; y: number; text: string };

export function SpeedPanel() {
  const [report, setReport] = useState<SpeedReport | null>(null);
  const [table, setTable] = useState(false);
  const [tip, setTip] = useState<Tip | null>(null);

  useEffect(() => {
    const load = () => api.speed().then(setReport);
    load();
    const off = on<TraceSummary>("swoop:trace", load);
    return off;
  }, []);

  if (!report) return null;
  const tasks = [...report.tasks].reverse(); // newest first
  if (tasks.length === 0) return <p className="help">{t.noTasks}</p>;
  const max = Math.max(...tasks.map((x) => x.total_ms), 1);

  return (
    <div className="speed">
      <div className="tiles">
        <Tile label={t.p50} value={duration(report.total_p50)} />
        <Tile label={t.p95} value={duration(report.total_p95)} />
        <Tile
          label={t.firstAction}
          value={duration(report.first_action_p50)}
          sub={`p95 ${duration(report.first_action_p95)}`}
        />
        <Tile label={t.ownTime} value={duration(report.overhead_p50)} />
      </div>

      <div className="speed-head">
        <ul className="legend">
          {GROUPS.map((g) => (
            <li key={g.id}>
              <span className={`swatch s-${g.id}`} />
              {t.groups[g.id]}
            </li>
          ))}
        </ul>
        <button className="quiet small" onClick={() => setTable((v) => !v)}>
          {table ? t.showChart : t.showTable}
        </button>
      </div>

      {table ? (
        <table className="speed-table">
          <thead>
            <tr>
              <th>{t.colTotal}</th>
              <th>{t.firstAction}</th>
              {GROUPS.map((g) => (
                <th key={g.id}>{t.groups[g.id]}</th>
              ))}
              <th>{t.colTurns}</th>
              <th>{t.colTokens}</th>
              <th>US$</th>
            </tr>
          </thead>
          <tbody>
            {tasks.map((task) => (
              <tr key={task.id}>
                <td>{duration(task.total_ms)}</td>
                <td>{duration(task.first_action_ms)}</td>
                {GROUPS.map((g) => (
                  <td key={g.id}>{duration(groupMs(task, g))}</td>
                ))}
                <td>{task.turns}</td>
                <td>{task.tokens || "–"}</td>
                <td>{task.cost_usd != null ? task.cost_usd.toFixed(4) : "–"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <div className="bars" onMouseLeave={() => setTip(null)}>
          {tasks.map((task) => (
            <div className="bar-row" key={task.id}>
              <div className="bar-track">
                <div className="bar" style={{ width: `${(task.total_ms / max) * 100}%` }}>
                  {GROUPS.map((g) => {
                    const ms = groupMs(task, g);
                    if (ms <= 0) return null;
                    const pct = Math.round((ms / task.total_ms) * 100);
                    return (
                      <span
                        key={g.id}
                        className={`seg s-${g.id}`}
                        style={{ flexGrow: ms }}
                        onMouseMove={(e) =>
                          setTip({
                            x: e.clientX,
                            y: e.clientY,
                            text: `${t.groups[g.id]}: ${duration(ms)} (${pct}%) · ${t.colTotal} ${duration(task.total_ms)}`,
                          })
                        }
                      />
                    );
                  })}
                </div>
              </div>
              <span className="bar-value">{duration(task.total_ms)}</span>
            </div>
          ))}
          {tip && (
            <div className="tip" style={{ left: tip.x + 12, top: tip.y + 12 }}>
              {tip.text}
            </div>
          )}
        </div>
      )}
      {report.traces_dir && <p className="help path">{t.tracesIn(report.traces_dir)}</p>}
    </div>
  );
}

function Tile({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div className="tile">
      <span className="tile-value">{value}</span>
      <span className="tile-label">{label}</span>
      {sub && <span className="tile-sub">{sub}</span>}
    </div>
  );
}
