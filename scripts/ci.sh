#!/usr/bin/env bash
# Local CI: the same checks as .github/workflows/ci.yml, on this machine.
# Usage: scripts/ci.sh            # everything
#        scripts/ci.sh core|ui|e2e
set -euo pipefail
cd "$(dirname "$0")/.."
want="${1:-all}"
step() { printf '\n\033[1;34m== %s\033[0m\n' "$*"; }

if [[ $want == all || $want == ui ]]; then
  step "UI unit tests"
  (cd frontend && cargo test --quiet)
fi
if [[ $want == all || $want == core ]]; then
  step "Core tests (DICOM, anonymiser, agent plans)"
  # the core embeds frontend/dist at compile time
  [[ -f frontend/dist/index.html ]] || (cd frontend && trunk build)
  (cd src-tauri && cargo test --lib --quiet)
fi
if [[ $want == all || $want == e2e ]]; then
  step "End-to-end (WebKit + Chromium)"
  (cd e2e && { [[ -d node_modules ]] || npm ci; } && npx playwright test --reporter=line)
fi
step "CI passed"
