#!/usr/bin/env bash
# Single-entrypoint before-push validation wrapper for ReiClaw.
# Replaces the manual multi-command checklist in AGENTS.md.
#
# Usage:
#   scripts/dev/pre-push.sh --base <PR_BASE_SHA> [--affected | --leg <name> ...] [--protected] [--web] [--docs-only]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$REPO_ROOT"

BASE_SHA="${PR_BASE_SHA:-}"
LEGS=()
AFFECTED=0
PROTECTED=0
WEB=0
DOCS_ONLY=0

usage() {
  cat >&2 <<'EOF'
Usage: scripts/dev/pre-push.sh --base <PR_BASE_SHA> [--affected | --leg <name> ...] [--protected] [--web] [--docs-only]

Options:
  --base <sha>   PR base commit SHA for docs quality/links gates (or set PR_BASE_SHA)
  --affected     Select legs like CI from base to HEAD (dirty or uncertain diff runs all)
  --leg <name>   Run scripts/dev/leg.sh <name> (repeatable; list via scripts/dev/leg.sh --list)
  --protected    Also run scripts/dev/cargo-local.sh lint-ci (required for Protected-surface slices)
  --web          Run CI's web lint/format checks, regressions, and both builds for web/ or Gateway route changes
  --docs-only    Run only docs quality and links gates (skip Cargo and source-tree gates)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --base)
      [[ $# -ge 2 ]] || { echo "error: --base requires a commit SHA" >&2; usage; exit 2; }
      BASE_SHA="$2"
      shift 2
      ;;
    --affected)
      AFFECTED=1
      shift
      ;;
    --leg)
      [[ $# -ge 2 && -n "$2" && "$2" != -* ]] || { echo "error: --leg requires a leg name" >&2; usage; exit 2; }
      LEGS+=("$2")
      shift 2
      ;;
    --protected)
      PROTECTED=1
      shift
      ;;
    --web)
      WEB=1
      shift
      ;;
    --docs-only)
      DOCS_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage
      exit 2
      ;;
  esac
done

if [[ ! "$BASE_SHA" =~ ^[0-9a-fA-F]{40}$ ]] || ! git cat-file -e "$BASE_SHA^{commit}" 2>/dev/null; then
  echo "error: provide the local PR base commit SHA with --base or PR_BASE_SHA" >&2
  exit 2
fi
if (( DOCS_ONLY && (AFFECTED || PROTECTED || WEB || ${#LEGS[@]}) )); then
  echo "error: --docs-only cannot skip requested code checks" >&2
  usage
  exit 2
fi

if (( AFFECTED && ${#LEGS[@]} )); then
  echo "error: use either --affected or explicit --leg selections" >&2
  exit 2
fi

run() {
  echo "+ $*"
  "$@"
}

if [[ "$DOCS_ONLY" -eq 0 ]]; then
  run scripts/dev/cargo-local.sh fmt --all -- --check
  if (( AFFECTED )); then
    matrix="$(scripts/dev/leg.sh --matrix)"
    selected="$(python3 scripts/ci/select_test_matrix.py --event pre_push \
      --base-sha "$BASE_SHA" --all-matrix "$matrix")"
    # A leg runs every phase locally. Check the pipeline before reading its
    # output so an empty selection or a failed selector cannot skip tests.
    names="$(jq -er 'map(.leg) | unique[]' <<<"$selected")"
    mapfile -t LEGS <<<"$names"
  fi
  if (( ${#LEGS[@]} )); then
    for leg in "${LEGS[@]}"; do
      run scripts/dev/leg.sh "$leg"
    done
  fi
  run bash scripts/ci/provider_dispatch_gate.sh
  run python3 scripts/ci/source_tree_gate.py
  if [[ "$PROTECTED" -eq 1 ]]; then
    run scripts/dev/cargo-local.sh lint-ci
  fi
  if [[ "$WEB" -eq 1 ]]; then
    (
      cd web
      run npm ci
      run npm run check
      run npm run test:permissions
      run npm run test:review
      run npm run test:chat
      run npm run test:monitor
      run npm run build
      run npm run build:client
    )
  fi
fi

run env BASE_SHA="$BASE_SHA" bash scripts/ci/docs_quality_gate.sh
run env BASE_SHA="$BASE_SHA" bash scripts/ci/docs_links_gate.sh
