#!/usr/bin/env sh
# Universal POSIX installer for harbor-rs (Linux / macOS, x86_64 / arm64)
set -eu

REPO="${HARBOR_RS_REPO:-fengshoubo/harbor-rs}"
VERSION="${HARBOR_RS_VERSION:-latest}"
INSTALL_DIR="${HARBOR_RS_INSTALL_DIR:-$HOME/.local/bin}"
BACKUP_PYTHON=0
UNINSTALL=0

for arg in "$@"; do
  case "$arg" in
    --backup-python) BACKUP_PYTHON=1 ;;
    --uninstall) UNINSTALL=1 ;;
    *) echo "Unknown flag: $arg" >&2; exit 2 ;;
  esac
done

TARGET_BIN="$INSTALL_DIR/harbor"
BACKUP_BIN="$INSTALL_DIR/harbor.python.bak"

if [ "$UNINSTALL" -eq 1 ]; then
  if [ -f "$BACKUP_BIN" ]; then
    mv -f "$BACKUP_BIN" "$TARGET_BIN"
    echo "Restored Python harbor from $BACKUP_BIN"
  else
    rm -f "$TARGET_BIN"
    echo "Removed $TARGET_BIN"
  fi
  exit 0
fi

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS/$ARCH" in
  Linux/x86_64)   TRIPLET="x86_64-unknown-linux-gnu" ;;
  Linux/aarch64)  TRIPLET="aarch64-unknown-linux-gnu" ;;
  Darwin/arm64)   TRIPLET="aarch64-apple-darwin" ;;
  Darwin/x86_64)  TRIPLET="x86_64-apple-darwin" ;;
  *) echo "Unsupported platform: $OS/$ARCH" >&2; exit 1 ;;
esac

mkdir -p "$INSTALL_DIR"
if [ "$BACKUP_PYTHON" -eq 1 ] && [ -f "$TARGET_BIN" ] && [ ! -f "$BACKUP_BIN" ]; then
  cp "$TARGET_BIN" "$BACKUP_BIN"
  echo "Backed up existing harbor binary to $BACKUP_BIN"
fi

if [ "$VERSION" = "latest" ]; then
  URL="https://github.com/${REPO}/releases/latest/download/harbor-${TRIPLET}.tar.gz"
else
  URL="https://github.com/${REPO}/releases/download/${VERSION}/harbor-${TRIPLET}.tar.gz"
fi

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

echo "Downloading $URL ..."
curl -fsSL "$URL" -o "$TMPDIR/harbor.tar.gz"
tar -xzf "$TMPDIR/harbor.tar.gz" -C "$TMPDIR"
install -m 0755 "$TMPDIR/harbor" "$TARGET_BIN"
echo "Installed harbor-rs to $TARGET_BIN"
"$TARGET_BIN" --version
