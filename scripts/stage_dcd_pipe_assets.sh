#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PIPE_ASSETS="$REPO_ROOT/dcd_pipe/harbor_rs_rollout/assets"
STAGING="$(mktemp -d)"
trap 'rm -rf "$STAGING"' EXIT

HARBOR_BIN="${1:-$REPO_ROOT/target/release/harbor}"
IMAGE_TAG="${2:-harbor-bench:alpine}"

if [[ ! -x "$HARBOR_BIN" ]]; then
  echo "ERROR: harbor binary not executable: $HARBOR_BIN" >&2
  exit 1
fi

cp "$HARBOR_BIN" "$STAGING/harbor"
chmod 755 "$STAGING/harbor"

if command -v docker >/dev/null 2>&1 && docker image inspect "$IMAGE_TAG" >/dev/null 2>&1; then
  docker save "$IMAGE_TAG" -o "$STAGING/harbor-bench-alpine.tar"
  chmod 644 "$STAGING/harbor-bench-alpine.tar"
fi

if [[ -x /usr/bin/busybox ]]; then
  cp /usr/bin/busybox "$STAGING/busybox"
  chmod 755 "$STAGING/busybox"
fi

python3 - "$STAGING" "$IMAGE_TAG" "$REPO_ROOT" <<'PY'
import hashlib, json, pathlib, subprocess, sys
staging = pathlib.Path(sys.argv[1])
image_tag = sys.argv[2]
repo = pathlib.Path(sys.argv[3])
def sha256(p):
    h = hashlib.sha256()
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()
git_sha = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "--short", "HEAD"], text=True).strip()
files = {}
for name in ("harbor", "harbor-bench-alpine.tar", "busybox"):
    p = staging / name
    if p.exists():
        files[name] = {"size": p.stat().st_size, "sha256": sha256(p)}
meta = {"git_sha": git_sha, "docker_image": image_tag, "files": files}
(staging / "metadata.json").write_text(json.dumps(meta, indent=2) + "\n")
PY

mkdir -p "$PIPE_ASSETS"
tar -czf "$PIPE_ASSETS/harbor-runtime.tar.gz" -C "$STAGING" .
ls -lh "$PIPE_ASSETS/harbor-runtime.tar.gz"
