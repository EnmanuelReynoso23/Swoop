// The live layer over the screen: where Swoop is about to act, what it draws and
// says, and a way to stop it. The window lets clicks through except on its buttons,
// and on macOS and Windows it is invisible to screen capture, so the model never
// sees it.
import { StrictMode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  api,
  duration,
  on,
  type ActionEvent,
  type Annotation,
  type ConfirmRequest,
  type Outcome,
  type Point,
  type Snapshot,
  type Status,
  type TraceSummary,
} from "./api";
import { t } from "./i18n";
import { Logo } from "./logo";
import "./styles.css";

type Phase = "hidden" | "running" | "finished";
type Halo = { x: number; y: number; ms: number; pulse: number };
type Drawn = Annotation & { id: number };
type Bubble = { id: number; text: string };
type Confirm = { req: ConfirmRequest; endsAt: number | null };

const QUIET = ["idle", "done", "cancelled", "error"];
let nextId = 1;

function Overlay() {
  const [snap, setSnap] = useState<Snapshot | null>(null);
  const [phase, setPhase] = useState<Phase>("hidden");
  const [status, setStatus] = useState<{ status: Status; detail: string }>({
    status: "idle",
    detail: "",
  });
  const [instruction, setInstruction] = useState("");
  const [text, setText] = useState("");
  const [lastAction, setLastAction] = useState("");
  const [halo, setHalo] = useState<Halo | null>(null);
  const [drawn, setDrawn] = useState<Drawn[]>([]);
  const [bubbles, setBubbles] = useState<Bubble[]>([]);
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [took, setTook] = useState<number | null>(null);
  const [atBottom, setAtBottom] = useState(false);
  const [now, setNow] = useState(Date.now());

  const pill = useRef<HTMLDivElement>(null);
  const snapRef = useRef<Snapshot | null>(null);
  const haloRef = useRef<Halo | null>(null);
  const phaseRef = useRef<Phase>(phase);
  snapRef.current = snap;
  haloRef.current = halo;
  phaseRef.current = phase;

  // Screen coordinates (what the mouse uses) → this window's CSS pixels.
  const toCss = (p: Point): Point => {
    const m = snapRef.current?.monitor;
    if (!m) return p;
    const k = window.innerWidth / m.width;
    return { x: (p.x - m.x) * k, y: (p.y - m.y) * k };
  };

  const reset = () => {
    setText("");
    setLastAction("");
    setDrawn([]);
    setBubbles([]);
    setConfirm(null);
    setOutcome(null);
    setTook(null);
    setHalo(null);
  };

  // The backend decides when the overlay goes away (after a task, or on ×).
  const close = () => api.hideOverlay();

  useEffect(() => {
    const subs = [
      on<Snapshot>("swoop:state", setSnap),
      on("swoop:overlay-hidden", () => {
        setPhase("hidden");
        setInstruction("");
        reset();
      }),
      on<string>("swoop:submitted", (instr) => {
        if (phaseRef.current !== "running") reset();
        setInstruction(instr);
        setPhase("running");
      }),
      on<{ status: Status; detail: string }>("swoop:status", (s) => {
        setStatus(s);
        if (!QUIET.includes(s.status)) setPhase("running");
      }),
      on<string>("swoop:text", (d) => setText((prev) => (prev + d).slice(-1200))),
      on<ActionEvent>("swoop:action", (a) => {
        setLastAction(a.description);
        if (!a.target) return;
        const p = toCss(a.target);
        const prev = haloRef.current;
        const speed = snapRef.current?.settings.mouse_speed ?? 4000;
        const max = snapRef.current?.settings.max_glide_ms ?? 150;
        const dist = prev ? Math.hypot(p.x - prev.x, p.y - prev.y) : 0;
        // The same timing as the real pointer (swoop_input::glide_path).
        const ms = speed <= 0 || max <= 0 || !prev ? 0 : Math.min(max, Math.max(40, (dist / speed) * 1000));
        setHalo({ x: p.x, y: p.y, ms, pulse: Date.now() });
        // Never sit where Swoop is about to click.
        const r = pill.current?.getBoundingClientRect();
        if (r && p.x > r.left - 48 && p.x < r.right + 48 && p.y > r.top - 48 && p.y < r.bottom + 48) {
          setAtBottom((b) => !b);
        }
      }),
      on<Annotation>("swoop:annotate", (a) => {
        if (a.shape === "clear") setDrawn([]);
        else setDrawn((d) => [...d.slice(-11), { ...a, id: nextId++ }]);
      }),
      on<string>("swoop:say", (s) => {
        const id = nextId++;
        setBubbles((b) => [...b.slice(-2), { id, text: s }]);
        window.setTimeout(() => setBubbles((b) => b.filter((x) => x.id !== id)), 8000);
      }),
      on<ConfirmRequest>("swoop:confirm", (req) => {
        setConfirm({
          req,
          endsAt: req.mode.mode === "countdown" ? Date.now() + req.mode.seconds * 1000 : null,
        });
        // Show where it would happen.
        if (req.at) {
          const p = toCss({ x: req.at[0], y: req.at[1] });
          setHalo({ x: p.x, y: p.y, ms: 0, pulse: Date.now() });
        }
      }),
      on<boolean>("swoop:confirm-resolved", () => setConfirm(null)),
      on<Outcome>("swoop:finished", (o) => {
        setOutcome(o);
        setConfirm(null);
        setPhase("finished");
      }),
      on<TraceSummary>("swoop:trace", (tr) => setTook(tr.total_ms)),
    ];
    // This page may load after a task started (hidden windows can start late):
    // catch up with what is happening now.
    api.state().then(setSnap);
    api.live().then((l) => {
      if (!l.busy) return;
      setInstruction((i) => i || l.instruction);
      setStatus((s) => (s.status === "idle" ? { status: l.status, detail: l.detail } : s));
      setPhase("running");
    });
    return () => subs.forEach((u) => u());
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Countdown ticks.
  useEffect(() => {
    if (!confirm?.endsAt) return;
    const i = window.setInterval(() => setNow(Date.now()), 100);
    return () => window.clearInterval(i);
  }, [confirm]);

  // Tell the backend which part of the screen takes clicks.
  const sent = useRef("");
  useLayoutEffect(() => {
    const r = pill.current?.getBoundingClientRect();
    const rects =
      phase === "hidden" || !r ? [] : [{ x: r.left, y: r.top, width: r.width, height: r.height }];
    const key = JSON.stringify(rects);
    if (key !== sent.current) {
      sent.current = key;
      api.setInteractive(rects);
    }
  });

  if (phase === "hidden" || !snap) return null;

  const full = snap.overlay_full;
  const accent = snap.settings.overlay_color || "#3b82f6";
  const ink = snap.settings.overlay_text_color || "#ffffff";
  const running = phase === "running";
  const label =
    phase === "finished" && outcome
      ? t.finished[outcome.kind] + (took != null ? ` · ${duration(took)}` : "")
      : t.status[status.status] ?? "";
  const detail =
    phase === "finished" && outcome
      ? "detail" in outcome && typeof outcome.detail === "string" && outcome.kind !== "answered"
        ? outcome.detail
        : ""
      : status.status === "paused" || status.status === "error"
        ? status.detail
        : lastAction || status.detail;
  const shownText =
    phase === "finished" && outcome?.kind === "answered" ? outcome.detail || text : text;
  const left = confirm?.endsAt ? Math.max(0, confirm.endsAt - now) : 0;
  const total = confirm?.req.mode.mode === "countdown" ? confirm.req.mode.seconds * 1000 : 1;

  return (
    <div
      className={`overlay-root ${full ? "full" : "compact"}`}
      style={{ ["--accent" as string]: accent, ["--ink" as string]: ink }}
    >
      {full && running && <div className="edge-glow" />}

      {full && (
        <svg className="drawings" width="100%" height="100%">
          {drawn.map((a) => (
            <Drawing key={a.id} a={a} toCss={toCss} color={a.color || accent} ink={ink} />
          ))}
        </svg>
      )}

      {full && halo && (
        <div
          className="halo"
          style={{
            transform: `translate(${halo.x}px, ${halo.y}px)`,
            transitionDuration: `${halo.ms}ms`,
          }}
        >
          <span key={halo.pulse} className="halo-ring" />
          <span className="halo-dot" />
        </div>
      )}

      <div ref={pill} className={`pill ${atBottom ? "bottom" : "top"} ${status.status}`}>
        <div className="pill-row">
          <Logo size={22} busy={running && status.status !== "paused"} />
          <span className="pill-status">{label}</span>
          <span className="pill-detail">{detail}</span>
          {running ? (
            <button className="pill-stop" onClick={() => api.stop()}>
              ■ {t.stop} <kbd>{t.stopHint}</kbd>
            </button>
          ) : (
            <button className="pill-close" onClick={close} title={t.close}>
              ×
            </button>
          )}
        </div>
        {instruction && <div className="pill-instruction">“{instruction}”</div>}
        {shownText && <div className="pill-text">{shownText.slice(-420)}</div>}
        {confirm && (
          <div className="confirm">
            <div className="confirm-what">
              <strong>{t.wantsTo}:</strong> {confirm.req.action}
            </div>
            <div className="confirm-why">{confirm.req.reason}</div>
            {confirm.endsAt ? (
              <>
                <div className="countdown">
                  <div style={{ width: `${(left / total) * 100}%` }} />
                </div>
                <div className="confirm-hint">{t.autoIn(Math.ceil(left / 1000))}</div>
              </>
            ) : (
              <div className="confirm-hint">{t.waiting}</div>
            )}
            <div className="confirm-buttons">
              <button className="allow" onClick={() => api.decide(true)}>
                {t.allow}
              </button>
              <button className="deny" onClick={() => api.decide(false)}>
                {confirm.endsAt ? t.stop : t.deny}
              </button>
            </div>
          </div>
        )}
        {!full &&
          bubbles.map((b) => (
            <div key={b.id} className="pill-text say-inline">
              {b.text}
            </div>
          ))}
      </div>

      {full && (
        <div className={`bubbles ${atBottom ? "top" : "bottom"}`}>
          {bubbles.map((b) => (
            <div key={b.id} className="bubble">
              {b.text}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function Drawing({
  a,
  toCss,
  color,
  ink,
}: {
  a: Drawn;
  toCss: (p: Point) => Point;
  color: string;
  ink: string;
}) {
  const at = toCss(a.at);
  const to = a.to ? toCss(a.to) : null;
  const label = a.text ? (
    <g className="label">
      <rect
        x={at.x + 14}
        y={at.y - 40}
        width={Math.min(420, a.text.length * 8.4 + 20)}
        height="28"
        rx="8"
        fill={color}
      />
      <text x={at.x + 24} y={at.y - 21} fill={ink}>
        {a.text}
      </text>
    </g>
  ) : null;
  switch (a.shape) {
    case "circle": {
      const r = to ? Math.max(14, Math.hypot(to.x - at.x, to.y - at.y)) : 36;
      return (
        <g className="drawing">
          <circle cx={at.x} cy={at.y} r={r} stroke={color} />
          {label}
        </g>
      );
    }
    case "box": {
      const b = to ?? { x: at.x + 120, y: at.y + 60 };
      return (
        <g className="drawing">
          <rect
            x={Math.min(at.x, b.x)}
            y={Math.min(at.y, b.y)}
            width={Math.abs(b.x - at.x)}
            height={Math.abs(b.y - at.y)}
            rx="10"
            stroke={color}
          />
          {label}
        </g>
      );
    }
    case "arrow": {
      const tip = to ?? at;
      const from = to ? at : { x: at.x - 80, y: at.y - 80 };
      // The head is drawn by hand: SVG markers can't take the line's color everywhere.
      const angle = Math.atan2(tip.y - from.y, tip.x - from.x);
      const head = [-0.45, 0.45]
        .map((d) => `${tip.x - 18 * Math.cos(angle + d)},${tip.y - 18 * Math.sin(angle + d)}`)
        .join(" ");
      return (
        <g className="drawing">
          <line x1={from.x} y1={from.y} x2={tip.x} y2={tip.y} stroke={color} />
          <polygon className="arrow-head" points={`${tip.x},${tip.y} ${head}`} fill={color} />
          {label}
        </g>
      );
    }
    default:
      return <g className="drawing">{label}</g>;
  }
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Overlay />
  </StrictMode>,
);
