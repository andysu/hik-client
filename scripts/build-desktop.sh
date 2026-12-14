#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${ROOT_DIR}/dist"

echo "==> Building Web UI (frontend/dist)..."
(cd "${ROOT_DIR}/frontend" && npm run build)

mkdir -p "${OUT_DIR}"

targets=(
  "linux amd64 hik-client-linux-amd64"
  "darwin amd64 hik-client-darwin-amd64"
  "darwin arm64 hik-client-darwin-arm64"
  "windows amd64 hik-client-windows-amd64.exe"
)

for entry in "${targets[@]}"; do
  read -r goos goarch outname <<< "${entry}"
  echo "==> Building ${outname} (${goos}/${goarch})..."
  CGO_ENABLED=0 GOOS="${goos}" GOARCH="${goarch}" \
    go build -tags embed_ui -trimpath -ldflags="-s -w" \
    -o "${OUT_DIR}/${outname}" ./cmd/server
done

echo "==> Generating SHA256SUMS..."
(cd "${OUT_DIR}" && sha256sum hik-client-* > SHA256SUMS)
ls -lh "${OUT_DIR}"
