#!/usr/bin/env bash
set -euo pipefail

cleanup() {
  docker compose -f docker-compose.test.yml down -v >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker compose -f docker-compose.test.yml up -d --wait
export DATABASE_URL="postgres://postgres:testpassword@127.0.0.1:5433/ankimon_test"

cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test -- --nocapture
