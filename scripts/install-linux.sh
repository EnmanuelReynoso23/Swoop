#!/usr/bin/env bash
# Install Swoop on Linux from this checkout: the `swoop` command and the desktop app.
#
#   scripts/install-linux.sh              # both
#   scripts/install-linux.sh --cli-only   # only the command line (no Node.js needed)
#   scripts/install-linux.sh --no-system  # skip installing system libraries
#
# On Debian/Ubuntu (apt), Fedora (dnf) and Arch (pacman) it installs the system
# libraries Swoop builds against. Rust comes from rustup and Node.js (only to build
# the app's interface) from nodejs.org into ~/.cache/swoop, and only when they are
# missing or too old. The command goes to ~/.local/bin; the app is installed as a
# .deb or an .rpm (on Arch and CachyOS, into ~/.local/bin with a menu entry). At
# the end, `swoop doctor` checks everything.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CLI_ONLY=0
SYSTEM=1
for a in "$@"; do
  case "$a" in
    --cli-only) CLI_ONLY=1 ;;
    --no-system) SYSTEM=0 ;;
    -h | --help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

say() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
warn() { printf '\033[33m!\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = Linux ] || die "this script is for Linux"
SUDO=""
[ "$(id -u)" -eq 0 ] || SUDO="sudo"

# --- System libraries -------------------------------------------------------------
PM=""
if command -v apt-get >/dev/null; then PM=apt
elif command -v dnf >/dev/null; then PM=dnf
elif command -v pacman >/dev/null; then PM=pacman
fi

APT_PKGS="build-essential curl file pkg-config clang libclang-dev libssl-dev libdbus-1-dev
  libxdo-dev libxtst-dev libxi-dev libxrandr-dev libxcb1-dev libxcb-randr0-dev libxcb-shm0-dev
  libpipewire-0.3-dev libgbm-dev libegl-dev libwayland-dev at-spi2-core"
APT_APP_PKGS="libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev"
DNF_PKGS="gcc gcc-c++ make curl file pkgconf-pkg-config clang clang-devel openssl-devel dbus-devel
  libxdo-devel libXtst-devel libXi-devel libXrandr-devel libxcb-devel pipewire-devel
  mesa-libgbm-devel mesa-libEGL-devel wayland-devel at-spi2-core"
DNF_APP_PKGS="webkit2gtk4.1-devel gtk3-devel libappindicator-gtk3-devel librsvg2-devel"
PACMAN_PKGS="base-devel curl file pkgconf clang openssl dbus xdotool libxtst libxi libxrandr
  libxcb pipewire mesa wayland at-spi2-core"
PACMAN_APP_PKGS="webkit2gtk-4.1 gtk3 libappindicator-gtk3 librsvg"

if [ "$SYSTEM" = 1 ]; then
  say "System libraries"
  case "$PM" in
    apt)
      pkgs="$APT_PKGS"; [ "$CLI_ONLY" = 1 ] || pkgs="$pkgs $APT_APP_PKGS"
      $SUDO apt-get update
      # shellcheck disable=SC2086
      $SUDO apt-get install -y $pkgs ;;
    dnf)
      pkgs="$DNF_PKGS"; [ "$CLI_ONLY" = 1 ] || pkgs="$pkgs $DNF_APP_PKGS"
      # shellcheck disable=SC2086
      $SUDO dnf install -y $pkgs ;;
    pacman)
      pkgs="$PACMAN_PKGS"; [ "$CLI_ONLY" = 1 ] || pkgs="$pkgs $PACMAN_APP_PKGS"
      # shellcheck disable=SC2086
      $SUDO pacman -S --needed --noconfirm $pkgs ;;
    *)
      warn "unknown package manager: install the equivalents of these Debian packages, then run again with --no-system:"
      echo "  $APT_PKGS $APT_APP_PKGS" | tr -s ' \n' ' '
      echo
      exit 1 ;;
  esac
fi

# --- Rust -------------------------------------------------------------------------
say "Rust"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rust_ok() {
  command -v cargo >/dev/null || return 1
  local v
  v="$(rustc --version | awk '{print $2}')"
  [ "$(printf '%s\n1.85.0\n' "$v" | sort -V | head -1)" = 1.85.0 ]
}
if ! rust_ok; then
  if command -v rustup >/dev/null; then
    rustup update stable
  else
    echo "Installing Rust with rustup (https://rustup.rs)..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  fi
  . "$HOME/.cargo/env"
fi
rustc --version

# --- The command line -------------------------------------------------------------
say "Building the swoop command (a few minutes the first time)"
(cd "$ROOT" && cargo build --release -p swoop-cli)
mkdir -p "$HOME/.local/bin"
install -m 755 "$ROOT/target/release/swoop" "$HOME/.local/bin/swoop"
echo "Installed $HOME/.local/bin/swoop"
case ":$PATH:" in
  *":$HOME/.local/bin:"*) ;;
  *)
    case "${SHELL:-}" in
      *fish) warn "$HOME/.local/bin is not in your PATH: run  fish_add_path ~/.local/bin" ;;
      *zsh) warn "$HOME/.local/bin is not in your PATH: add  export PATH=\"\$HOME/.local/bin:\$PATH\"  to ~/.zshrc" ;;
      *) warn "$HOME/.local/bin is not in your PATH: add  export PATH=\"\$HOME/.local/bin:\$PATH\"  to ~/.bashrc" ;;
    esac ;;
esac

# --- The desktop app --------------------------------------------------------------
if [ "$CLI_ONLY" = 0 ]; then
  say "Node.js (to build the app's interface)"
  node_ok() {
    command -v node >/dev/null || return 1
    local v
    v="$(node --version | tr -d v)"
    # Vite needs 20.19+ or 22.12+.
    [ "$(printf '%s\n20.19.0\n' "$v" | sort -V | head -1)" = 20.19.0 ]
  }
  if ! node_ok; then
    arch="$(uname -m)"
    case "$arch" in x86_64) narch=x64 ;; aarch64) narch=arm64 ;; *) die "no Node.js build for $arch" ;; esac
    dir="$HOME/.cache/swoop/node"
    if [ ! -x "$dir/bin/node" ]; then
      echo "Downloading Node.js 22 into $dir (only used to build Swoop)..."
      base="https://nodejs.org/dist/latest-v22.x"
      file="$(curl -fsSL "$base/SHASUMS256.txt" | awk "/node-v[0-9.]+-linux-$narch.tar.xz\$/ {print \$2}")"
      [ -n "$file" ] || die "could not find Node.js 22 for linux-$narch at $base"
      tmp="$(mktemp -d)"
      curl -fsSL "$base/$file" -o "$tmp/$file"
      (cd "$tmp" && curl -fsSL "$base/SHASUMS256.txt" | grep " $file\$" | sha256sum -c -)
      rm -rf "$dir" && mkdir -p "$dir"
      tar -xJf "$tmp/$file" -C "$dir" --strip-components=1
      rm -rf "$tmp"
    fi
    export PATH="$dir/bin:$PATH"
  fi
  node --version

  # Arch-based systems (Arch, CachyOS, EndeavourOS, Manjaro): no package, the app
  # goes to ~/.local/bin with a menu entry (AppImage tools often fail there).
  case "$PM" in
    apt) bundle=deb ;;
    dnf) bundle=rpm ;;
    *) bundle=none ;;
  esac
  say "Building the desktop app (${bundle/none/binary})"
  if [ "$bundle" = none ]; then
    (cd "$ROOT/apps/desktop" && npm ci && npx tauri build --no-bundle)
  else
    (cd "$ROOT/apps/desktop" && npm ci && npx tauri build --bundles "$bundle")
  fi
  out="$ROOT/target/release/bundle/$bundle"
  case "$bundle" in
    none)
      install -m 755 "$ROOT/target/release/swoop-desktop" "$HOME/.local/bin/swoop-desktop"
      icons="$HOME/.local/share/icons/hicolor/128x128/apps"
      mkdir -p "$icons" "$HOME/.local/share/applications"
      install -m 644 "$ROOT/apps/desktop/src-tauri/icons/128x128.png" "$icons/swoop.png"
      cat > "$HOME/.local/share/applications/swoop.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Swoop
Comment=Tell your computer what to do and watch it happen
Exec=$HOME/.local/bin/swoop-desktop
Icon=swoop
Categories=Utility;
DESKTOP
      pkg="$HOME/.local/bin/swoop-desktop" ;;
    deb)
      pkg="$(ls -t "$out"/*.deb | head -1)"
      $SUDO apt-get install -y "$pkg" ;;
    rpm)
      pkg="$(ls -t "$out"/*.rpm | head -1)"
      $SUDO dnf install -y "$pkg" ;;
    appimage)
      pkg="$(ls -t "$out"/*.AppImage | head -1)"
      install -m 755 "$pkg" "$HOME/.local/bin/Swoop.AppImage"
      pkg="$HOME/.local/bin/Swoop.AppImage" ;;
  esac
  echo "Installed the app from $pkg"
fi

# --- Check ------------------------------------------------------------------------
say "Checking everything (swoop doctor)"
"$HOME/.local/bin/swoop" doctor || true

cat <<'EOF'

Next:
  1. Connect an AI, for example Gemini (free key at https://aistudio.google.com/apikey):
       swoop key gemini
     or a local model with Ollama:  ollama pull qwen3-vl:8b  and  swoop -p ollama
  2. Try it:   swoop -p gemini "open the calculator and compute 17% of 2380"
  3. Or open "Swoop" from your applications menu and press Ctrl+Shift+Space.

On Hyprland, install grim and add yourself to the "input" group.
If `swoop doctor` marks the session with an x (another Wayland desktop), log out and choose an X11 session on the login
screen for full control: "Ubuntu on Xorg", or "Plasma (X11)" on KDE Plasma 6
(on Arch/CachyOS install it first: sudo pacman -S plasma-x11-session).
EOF
