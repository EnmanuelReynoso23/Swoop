// Swoop's mark: a cursor diving along an arc.
export function Logo({ size = 28, busy = false }: { size?: number; busy?: boolean }) {
  return (
    <svg
      className={busy ? "logo busy" : "logo"}
      width={size}
      height={size}
      viewBox="0 0 64 64"
      aria-label="Swoop"
    >
      <defs>
        <linearGradient id="swoop-g" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="#60a5fa" />
          <stop offset="1" stopColor="#8b5cf6" />
        </linearGradient>
      </defs>
      <rect width="64" height="64" rx="16" fill="url(#swoop-g)" />
      <path
        d="M14 22c10-8 30-8 36 6"
        stroke="#fff"
        strokeWidth="5"
        strokeLinecap="round"
        fill="none"
        opacity=".9"
      />
      <path d="M33 30 49 45l-7 1 4 8-4 2-4-8-5 5Z" fill="#fff" />
    </svg>
  );
}
