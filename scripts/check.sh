#!/usr/bin/env bash
# Обов'язкові перевірки перед комітом: форматування, clippy без попереджень, збірка і тести.
set -euo pipefail
cd "$(dirname "$0")/.."
# Приклади залежать від FFmpeg: беремо локальну збірку, якщо вона є (scripts/build-ffmpeg.sh).
if [ -f third_party/ffmpeg/env.sh ]; then
  # shellcheck disable=SC1091
  source third_party/ffmpeg/env.sh
fi
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
