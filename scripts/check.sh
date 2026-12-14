#!/usr/bin/env bash
# Обов'язкові перевірки перед комітом: форматування, clippy без попереджень, збірка і тести.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
