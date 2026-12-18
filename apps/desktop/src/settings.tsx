// Settings: connect an AI (sign in, paste a key, or run one locally) and tune how
// Swoop behaves. Keys go to the system keychain through the backend.
import { StrictMode, useEffect, useMemo, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import {
  api,
  errorText,
  on,
  type Check,
  type ProviderInfo,
  type Settings,
  type Snapshot,
} from "./api";
import { t } from "./i18n";
import { SpeedPanel } from "./speed";
import { Logo } from "./logo";
import "./styles.css";

const LOCAL = ["ollama", "lmstudio", "vllm", "custom"];

function SettingsPage() {
  const [snap, setSnap] = useState<Snapshot | null>(null);
  const [form, setForm] = useState<Settings | null>(null);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);
  const [checks, setChecks] = useState<Check[] | null>(null);

  const load = (s: Snapshot) => {
    setSnap(s);
    setForm((f) => f ?? s.settings);
  };

  useEffect(() => {
    api.state().then(load);
    api.providers().then(setProviders);
    return on<Snapshot>("swoop:state", setSnap);
  }, []);

  const provider = useMemo(
    () => providers.find((p) => p.id === form?.provider),
    [providers, form?.provider],
  );

  if (!form || !snap) return null;

  const set = <K extends keyof Settings>(k: K, v: Settings[K]) => setForm({ ...form, [k]: v });
  const nullable = (v: string) => (v.trim() === "" ? null : v.trim());

  const run = async (label: string, job: () => Promise<Snapshot | void>, ok?: string) => {
    setBusy(label);
    setMessage(null);
    try {
      const s = await job();
      if (s) setSnap(s);
      if (ok) setMessage({ ok: true, text: ok });
      setProviders(await api.providers());
    } catch (e) {
      setMessage({ ok: false, text: errorText(e) });
    } finally {
      setBusy(null);
    }
  };

  const save = () => run("save", () => api.saveSettings(form), t.saved);
  const saveKey = () =>
    run("key", async () => {
      // Save the provider choice too, so the new key is used right away.
      await api.saveSettings(form);
      const s = await api.setApiKey(form.provider, key);
      setKey("");
      return s;
    }, t.saved);

  const keyStatus = !provider
    ? null
    : !provider.needs_key
      ? t.noKeyNeeded
      : provider.key_source === "env"
        ? t.keyFromEnv
        : provider.key_source === "keychain"
          ? t.keyInKeychain
          : t.noKey;

  return (
    <div className="settings">
      <header>
        <Logo size={40} />
        <div>
          <h1>{t.title}</h1>
          <div className={snap.ready ? "state ok" : "state bad"}>
            {snap.ready ? t.ready(snap.model) : (snap.error ?? t.notReady)}
          </div>
        </div>
      </header>

      {snap.warnings.length > 0 && (
        <div className="notes">
          <strong>{t.warnings}:</strong>
          <ul>
            {snap.warnings.map((w) => (
              <li key={w}>{w}</li>
            ))}
          </ul>
        </div>
      )}

      <section>
        <h2>{t.sectionAi}</h2>
        <p className="help">{t.sectionAiHelp}</p>
        <Field label={t.provider}>
          <select value={form.provider} onChange={(e) => set("provider", e.target.value)}>
            {providers.map((p) => (
              <option key={p.id} value={p.id}>
                {p.label}
              </option>
            ))}
          </select>
        </Field>

        {provider?.oauth && (
          <div className="row">
            <button
              className="primary"
              disabled={!!busy}
              onClick={() =>
                run("login", async () => {
                  await api.saveSettings(form);
                  return api.loginOpenRouter();
                }, t.saved)
              }
            >
              {busy === "login" ? t.signingIn : t.signInOpenRouter}
            </button>
          </div>
        )}

        {provider?.needs_key && (
          <Field label={t.apiKey} help={keyStatus ?? undefined}>
            <div className="row">
              <input
                type="password"
                value={key}
                autoComplete="off"
                placeholder="sk-…"
                onChange={(e) => setKey(e.target.value)}
              />
              <button disabled={!key.trim() || !!busy} onClick={saveKey}>
                {t.saveKey}
              </button>
              {provider.key_source === "keychain" && (
                <button
                  className="quiet"
                  disabled={!!busy}
                  onClick={() => run("del", () => api.deleteApiKey(form.provider))}
                >
                  {t.removeKey}
                </button>
              )}
            </div>
            {provider.key_url && (
              <button className="link" onClick={() => api.openKeyPage(provider.id)}>
                {t.getKey} ↗
              </button>
            )}
          </Field>
        )}
        {provider && !provider.needs_key && <p className="help">{t.noKeyNeeded}</p>}

        <Field label={t.model} help={t.modelHelp}>
          <input
            value={form.model ?? ""}
            placeholder={provider?.default_model ?? "provider/model"}
            onChange={(e) => set("model", nullable(e.target.value))}
          />
        </Field>

        {provider && LOCAL.includes(provider.id) && (
          <Field label={t.baseUrl}>
            <input
              value={form.base_url ?? ""}
              placeholder={provider.base_url || "http://localhost:8000/v1"}
              onChange={(e) => set("base_url", nullable(e.target.value))}
            />
          </Field>
        )}
      </section>

      <section>
        <h2>{t.sectionBehavior}</h2>
        <Field label={t.language} help={t.languageHelp}>
          <input
            value={form.language ?? ""}
            placeholder="auto"
            onChange={(e) => set("language", nullable(e.target.value))}
          />
        </Field>
        <Field label={`${t.mouseSpeed}: ${form.mouse_speed <= 0 ? t.instant : `${Math.round(form.mouse_speed)} px/s`}`}>
          <input
            type="range"
            min={0}
            max={8000}
            step={250}
            value={form.mouse_speed}
            onChange={(e) => set("mouse_speed", Number(e.target.value))}
          />
        </Field>
        <Field
          label={`${t.maxGlide}: ${form.max_glide_ms <= 0 ? t.instant : `${form.max_glide_ms} ms`}`}
          help={t.maxGlideHelp}
        >
          <input
            type="range"
            min={0}
            max={800}
            step={25}
            value={form.max_glide_ms}
            onChange={(e) => set("max_glide_ms", Number(e.target.value))}
          />
        </Field>
        <Field label={t.reasoningEffort} help={t.reasoningEffortHelp}>
          <select value={form.reasoning_effort} onChange={(e) => set("reasoning_effort", e.target.value)}>
            <option value="">{t.reasoningDefault}</option>
            <option value="minimal">minimal</option>
            <option value="low">low</option>
            <option value="medium">medium</option>
            <option value="high">high</option>
          </select>
        </Field>
        <label className="check-row">
          <input
            type="checkbox"
            checked={form.accessibility}
            onChange={(e) => set("accessibility", e.target.checked)}
          />
          {t.accessibility}
        </label>
        <p className="help">{t.accessibilityHelp}</p>
        <Field label={t.grounder} help={t.grounderHelp}>
          <select value={form.grounder} onChange={(e) => set("grounder", e.target.value)}>
            <option value="">{t.grounderOff}</option>
            <option value="ollama">Ollama</option>
            <option value="custom">{t.grounderCustom}</option>
          </select>
        </Field>
        {form.grounder !== "" && (
          <div className="row">
            <input
              value={form.grounder_model ?? ""}
              placeholder="qwen3-vl:8b"
              onChange={(e) => set("grounder_model", nullable(e.target.value))}
            />
            <input
              value={form.grounder_url ?? ""}
              placeholder={form.grounder === "ollama" ? "http://localhost:11434/v1" : "http://localhost:8000/v1"}
              onChange={(e) => set("grounder_url", nullable(e.target.value))}
            />
          </div>
        )}
        <Field label={t.confirm}>
          <select value={form.confirm} onChange={(e) => set("confirm", e.target.value)}>
            <option value="countdown">{t.confirmCountdown}</option>
            <option value="ask">{t.confirmAsk}</option>
          </select>
        </Field>
        {form.confirm === "countdown" && (
          <Field label={t.confirmSeconds}>
            <input
              type="number"
              min={1}
              max={30}
              value={form.confirm_seconds}
              onChange={(e) => set("confirm_seconds", Math.max(1, Number(e.target.value) || 3))}
            />
          </Field>
        )}
        <Field label={t.safety}>
          <select value={form.safety} onChange={(e) => set("safety", e.target.value)}>
            <option value="standard">{t.safetyStandard}</option>
            <option value="strict">{t.safetyStrict}</option>
          </select>
        </Field>
      </section>

      <section>
        <h2>{t.sectionLook}</h2>
        <Field label={t.hotkey} help={t.hotkeyHelp}>
          <input value={form.hotkey} onChange={(e) => set("hotkey", e.target.value)} />
        </Field>
        <div className="row">
          <Field label={t.color}>
            <input
              type="color"
              value={form.overlay_color}
              onChange={(e) => set("overlay_color", e.target.value)}
            />
          </Field>
          <Field label={t.textColor}>
            <input
              type="color"
              value={form.overlay_text_color}
              onChange={(e) => set("overlay_text_color", e.target.value)}
            />
          </Field>
          <div className="preview" style={{ background: form.overlay_color, color: form.overlay_text_color }}>
            Swoop
          </div>
        </div>
      </section>

      <section>
        <h2>{t.sectionSpeed}</h2>
        <p className="help">{t.speedHelp}</p>
        <SpeedPanel />
        <label className="check-row">
          <input
            type="checkbox"
            checked={form.traces}
            onChange={(e) => set("traces", e.target.checked)}
          />
          {t.saveTraces}
        </label>
        <Field label={t.prices} help={t.pricesHelp}>
          <div className="row prices">
            {(
              [
                ["price_input_per_mtok", t.priceInput],
                ["price_output_per_mtok", t.priceOutput],
                ["price_cached_per_mtok", t.priceCached],
              ] as const
            ).map(([k, label]) => (
              <input
                key={k}
                type="number"
                min={0}
                step="0.01"
                placeholder={label}
                aria-label={label}
                title={label}
                value={form[k] ?? ""}
                onChange={(e) => set(k, e.target.value === "" ? null : Math.max(0, Number(e.target.value)))}
              />
            ))}
          </div>
        </Field>
      </section>

      {checks && (
        <section>
          <ul className="checks">
            {checks.map((c) => (
              <li key={c.name} className={c.ok ? "ok" : "bad"}>
                <span>{c.ok ? "✓" : "✗"}</span> <strong>{c.name}</strong> — {c.detail}
              </li>
            ))}
          </ul>
        </section>
      )}

      <footer>
        {message && <span className={message.ok ? "msg ok" : "msg bad"}>{message.text}</span>}
        <button
          className="quiet"
          disabled={!!busy}
          onClick={() => run("check", async () => setChecks(await api.doctor()))}
        >
          {t.check}
        </button>
        <button className="primary" disabled={!!busy} onClick={save}>
          {t.save}
        </button>
      </footer>
      {snap.config_path && <p className="help path">{snap.config_path}</p>}
    </div>
  );
}

function Field({ label, help, children }: { label: string; help?: string; children: ReactNode }) {
  return (
    <label className="field">
      <span className="field-label">{label}</span>
      {children}
      {help && <span className="help">{help}</span>}
    </label>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <SettingsPage />
  </StrictMode>,
);
