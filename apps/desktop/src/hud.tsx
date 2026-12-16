// The command bar: type what you want, press Enter. Esc or clicking away hides it.
import { StrictMode, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { getCurrentWindow, LogicalSize } from "@tauri-apps/api/window";
import { api, errorText, on, type Snapshot } from "./api";
import { t } from "./i18n";
import { Logo } from "./logo";
import "./styles.css";

const WIDTH = 680;
const BAR = 72;

function Hud() {
  const [snap, setSnap] = useState<Snapshot | null>(null);
  const [busy, setBusy] = useState(false);
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const refresh = () =>
      api.state().then((s) => {
        setSnap(s);
        setBusy(s.busy);
      });
    refresh();
    const subs = [
      on<Snapshot>("swoop:state", (s) => {
        setSnap(s);
        setBusy(s.busy);
      }),
      on("swoop:hud-shown", () => {
        setError(null);
        refresh();
        input.current?.focus();
        input.current?.select();
      }),
      on<{ status: string }>("swoop:status", ({ status }) =>
        setBusy(!["idle", "done", "cancelled", "error"].includes(status)),
      ),
      on("swoop:finished", () => setBusy(false)),
    ];
    const blur = getCurrentWindow().onFocusChanged(({ payload: focused }) => {
      if (!focused) api.hideHud();
    });
    input.current?.focus();
    return () => {
      subs.forEach((u) => u());
      blur.then((u) => u());
    };
  }, []);

  useEffect(() => {
    // Without a compositor (some Linux desktops) windows can't be see-through.
    document.body.classList.toggle("opaque", snap ? !snap.overlay_full : false);
  }, [snap]);

  const note = error ?? (snap && !snap.ready ? (snap.error ?? t.notReady) : null);

  useEffect(() => {
    getCurrentWindow().setSize(new LogicalSize(WIDTH, note ? BAR + 58 : BAR));
  }, [note]);

  const submit = async () => {
    const value = text.trim();
    if (!value) return;
    try {
      await api.submit(value);
      setText("");
      setError(null);
    } catch (e) {
      setError(errorText(e));
    }
  };

  return (
    <div className="hud-wrap">
      <div className="hud-bar" data-tauri-drag-region>
        <Logo size={30} busy={busy} />
        <input
          ref={input}
          value={text}
          spellCheck={false}
          autoFocus
          placeholder={busy ? t.placeholderBusy : t.placeholder}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") submit();
            if (e.key === "Escape") api.hideHud();
          }}
        />
        {busy && (
          <button className="pill-stop" onClick={() => api.stop()} title={t.stopHint}>
            ■ {t.stop}
          </button>
        )}
        <button className="icon-button" title={t.settings} onClick={() => api.openSettings()}>
          <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden>
            <path
              fill="currentColor"
              d="M19.4 13a7.6 7.6 0 0 0 0-2l2.1-1.6-2-3.5-2.5 1a7.4 7.4 0 0 0-1.7-1L15 3h-4l-.4 2.9a7.4 7.4 0 0 0-1.7 1l-2.5-1-2 3.5L6.6 11a7.6 7.6 0 0 0 0 2l-2.1 1.6 2 3.5 2.5-1c.5.4 1.1.7 1.7 1L11 21h4l.4-2.9c.6-.3 1.2-.6 1.7-1l2.5 1 2-3.5ZM13 15.5a3.5 3.5 0 1 1 0-7 3.5 3.5 0 0 1 0 7Z"
              transform="translate(-1 0)"
            />
          </svg>
        </button>
      </div>
      {note && (
        <div className="hud-note">
          <span>{note}</span>
          {snap && !snap.ready && (
            <button className="link" onClick={() => api.openSettings()}>
              {t.connect} →
            </button>
          )}
        </div>
      )}
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Hud />
  </StrictMode>,
);
