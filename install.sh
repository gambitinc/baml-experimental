#!/usr/bin/env bash
# tower + city installer. Detects the host platform, downloads the matching
# release tarball from GitHub, and installs `tower` and `city` to
# ${INSTALL_DIR:-$HOME/.local/bin}.
#
# Usage:
#   curl -sSf https://raw.githubusercontent.com/<owner>/<repo>/<tag>/install.sh | bash
#
# Env vars:
#   TAG           release tag to install (default: latest)
#   REPO          GitHub repo (default: boundaryml/baml-experimental)
#   INSTALL_DIR   where to place binaries (default: $HOME/.local/bin)
#
# After install, the binaries still depend on:
#   - `z3` shared library (brew install z3 / apt install libz3-4)
#   - `baml-cli` with the `run` subcommand
#   - `claude` CLI, logged in via `claude auth login`

set -euo pipefail

REPO="${REPO:-gambitinc/baml-experimental}"
TAG="${TAG:-}"
INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"

log()  { printf "\033[1;34m[tower-install]\033[0m %s\n" "$*" >&2; }
warn() { printf "\033[1;33m[warn]\033[0m %s\n" "$*" >&2; }
die()  { printf "\033[1;31m[error]\033[0m %s\n" "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || die "curl is required"
command -v tar  >/dev/null 2>&1 || die "tar is required"

# Detect target triple.
detect_target() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin)
      case "$arch" in
        arm64|aarch64) echo "aarch64-apple-darwin" ;;
        x86_64) die "Intel Mac isn't in the release matrix yet. Build from source:
  brew install z3 rust
  git clone https://github.com/$REPO
  cd baml-experimental/tower_of_baml && cargo build --release
  cd ../city && cargo build --release" ;;
        *) die "unsupported macOS arch: $arch" ;;
      esac
      ;;
    Linux)
      case "$arch" in
        x86_64|amd64)  echo "x86_64-unknown-linux-gnu" ;;
        *) die "unsupported Linux arch: $arch (no prebuilt binary — build from source)" ;;
      esac
      ;;
    *) die "unsupported OS: $os" ;;
  esac
}

# Resolve latest tag if none provided.
resolve_tag() {
  if [ -n "$TAG" ]; then
    echo "$TAG"
    return
  fi
  log "resolving latest tower-* release tag via GitHub API"
  local api="https://api.github.com/repos/$REPO/releases"
  local tag
  # Pull the first release whose name matches baml-tools-v*.
  tag=$(curl -sSf "$api" \
    | grep -o '"tag_name":[[:space:]]*"baml-tools-v[^"]*"' \
    | head -1 \
    | sed 's/.*"baml-tools-v\([^"]*\)".*/baml-tools-v\1/')
  [ -n "$tag" ] || die "could not find a tower-* release"
  echo "$tag"
}

# Check runtime deps and warn if missing.
check_runtime_deps() {
  local missing=0
  if ! command -v z3 >/dev/null 2>&1 \
     && ! ldconfig -p 2>/dev/null | grep -q libz3 \
     && ! ls /opt/homebrew/lib/libz3* /usr/local/lib/libz3* 2>/dev/null | grep -q .; then
    warn "z3 library not found on this system."
    warn "  macOS:  brew install z3"
    warn "  Linux:  apt install libz3-4  (or equivalent)"
    missing=1
  fi
  if ! command -v baml-cli >/dev/null 2>&1; then
    warn "baml-cli not on PATH. Install upstream BAML:"
    warn "  https://github.com/BoundaryML/baml"
    missing=1
  fi
  if ! command -v claude >/dev/null 2>&1; then
    warn "claude CLI not on PATH. tower uses 'claude -p' as its LLM backend."
    missing=1
  fi
  if [ "$missing" -eq 1 ]; then
    warn ""
    warn "tower will install, but won't run end-to-end until the above are fixed."
  fi
}

main() {
  local target tag url tmpdir bundle
  target="$(detect_target)"
  tag="$(resolve_tag)"
  bundle="baml-tools-${tag}-${target}"
  url="https://github.com/$REPO/releases/download/$tag/$bundle.tar.gz"

  log "platform:       $target"
  log "release tag:    $tag"
  log "install dir:    $INSTALL_DIR"
  log "downloading:    $url"

  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' EXIT
  if ! curl -sSfL "$url" -o "$tmpdir/bundle.tar.gz"; then
    die "download failed. Check that tag $tag has a $target artifact."
  fi
  tar -xzf "$tmpdir/bundle.tar.gz" -C "$tmpdir"

  mkdir -p "$INSTALL_DIR"
  install -m 0755 "$tmpdir/$bundle/bin/tower" "$INSTALL_DIR/tower"
  install -m 0755 "$tmpdir/$bundle/bin/city"  "$INSTALL_DIR/city"

  log "installed:      $INSTALL_DIR/tower"
  log "installed:      $INSTALL_DIR/city"

  case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) warn "$INSTALL_DIR is not on your PATH. Add this to your shell rc:"
       warn "  export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
  esac

  check_runtime_deps

  log "done. Try: tower --help"
}

main "$@"
