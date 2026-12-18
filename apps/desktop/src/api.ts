// Types and calls shared by Swoop's windows. They mirror the Rust side
// (swoop-core, swoop-runtime and src-tauri/src/commands.rs).
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Rect = { x: number; y: number; width: number; height: number };
export type Point = { x: number; y: number };

export type Status =
  | "idle"
  | "thinking"
  | "acting"
  | "observing"
  | "paused"
  | "confirming"
  | "done"
  | "cancelled"
  | "error";

export interface Settings {
  provider: string;
  model: string | null;
  reasoning_effort: string;
  base_url: string | null;
  coord_mode: string | null;
  max_tokens: number;
  max_steps: number;
  keep_frames: number;
  language: string | null;
  accessibility: boolean;
  grounder: string;
  grounder_model: string | null;
  grounder_url: string | null;
  fps: number;
  max_image_width: number;
  jpeg_quality: number;
  settle_timeout_ms: number;
  settle_threshold: number;
  monitor: number | null;
  mouse_speed: number;
  max_glide_ms: number;
  typing_delay_ms: number;
  repeat_key_gap_ms: number;
  safety: "standard" | "strict" | string;
  confirm: "countdown" | "ask" | string;
  confirm_seconds: number;
  takeover_resume_ms: number;
  hotkey: string;
  overlay_color: string;
  overlay_text_color: string;
  traces: boolean;
  price_input_per_mtok: number | null;
  price_output_per_mtok: number | null;
  price_cached_per_mtok: number | null;
  /** "swoop", or "naive" for benchmarks only. */
  harness: string;
}

/** One task's timings (see swoop-core's trace module). */
export interface TraceSummary {
  id: string;
  model: string;
  outcome: string;
  total_ms: number;
  first_action_ms: number | null;
  turns: number;
  actions: number;
  tokens: number;
  cost_usd: number | null;
  stages: Record<string, number>;
  overhead_ms: number;
  summary: string;
}

export interface SpeedReport {
  tasks: TraceSummary[];
  total_p50: number | null;
  total_p95: number | null;
  first_action_p50: number | null;
  first_action_p95: number | null;
  overhead_p50: number | null;
  traces_dir: string | null;
}

/** "840 ms" or "1.3 s". */
export function duration(ms: number | null | undefined): string {
  if (ms == null || !isFinite(ms)) return "–";
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`;
}

export interface Snapshot {
  ready: boolean;
  error: string | null;
  warnings: string[];
  model: string;
  busy: boolean;
  monitor: Rect | null;
  overlay_full: boolean;
  settings: Settings;
  platform: "macos" | "windows" | "linux";
  config_path: string | null;
}

export interface ProviderInfo {
  id: string;
  label: string;
  base_url: string;
  default_model: string | null;
  needs_key: boolean;
  oauth: boolean;
  key_url: string | null;
  key_source: "env" | "keychain" | null;
}

export type Shape = "circle" | "box" | "arrow" | "text" | "clear";
export interface Annotation {
  shape: Shape;
  at: Point;
  to: Point | null;
  text: string | null;
  color: string | null;
}

export interface ConfirmRequest {
  action: string;
  reason: string;
  mode: { mode: "countdown"; seconds: number } | { mode: "ask" };
  at: [number, number] | null;
}

export type Outcome =
  | { kind: "completed"; detail: string }
  | { kind: "answered"; detail: string }
  | { kind: "cancelled" }
  | { kind: "step_limit"; detail?: unknown }
  | { kind: "failed"; detail: string };

export interface ActionEvent {
  description: string;
  target: Point | null;
  action: { type: string } & Record<string, unknown>;
}

export interface Live {
  instruction: string;
  status: Status;
  detail: string;
  busy: boolean;
}

export interface Check {
  name: string;
  ok: boolean;
  detail: string;
}

export const api = {
  state: () => invoke<Snapshot>("get_state"),
  live: () => invoke<Live>("get_live"),
  submit: (text: string) => invoke<void>("submit", { text }),
  stop: () => invoke<void>("stop"),
  decide: (approve: boolean) => invoke<boolean>("decide", { approve }),
  newConversation: () => invoke<void>("new_conversation"),
  hideHud: () => invoke<void>("hide_hud"),
  hideOverlay: () => invoke<void>("hide_overlay"),
  openSettings: () => invoke<void>("open_settings"),
  setInteractive: (rects: Rect[]) => invoke<void>("set_interactive", { rects }),
  providers: () => invoke<ProviderInfo[]>("providers"),
  saveSettings: (settings: Settings) => invoke<Snapshot>("save_settings", { settings }),
  setApiKey: (provider: string, key: string) => invoke<Snapshot>("set_api_key", { provider, key }),
  deleteApiKey: (provider: string) => invoke<Snapshot>("delete_api_key", { provider }),
  loginOpenRouter: () => invoke<Snapshot>("login_openrouter"),
  openKeyPage: (provider: string) => invoke<void>("open_key_page", { provider }),
  doctor: () => invoke<Check[]>("doctor"),
  speed: () => invoke<SpeedReport>("speed"),
};

/** Listen to a backend event; returns a function that stops listening. */
export function on<T>(event: string, fn: (payload: T) => void): () => void {
  const p: Promise<UnlistenFn> = listen<T>(event, (e) => fn(e.payload));
  return () => void p.then((un) => un());
}

export function errorText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}
