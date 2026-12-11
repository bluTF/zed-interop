#!/usr/bin/env bash
# Waits for the CI workflow's runs on the given commit and fails unless one of them succeeded.
# Needs GH_TOKEN and GITHUB_REPOSITORY.
set -euo pipefail

sha="${1:?usage: ci-passed.sh COMMIT}"
deadline=$((SECONDS + 1800))

while :; do
  runs=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/ci.yml/runs?head_sha=$sha&per_page=100" \
    --jq '.workflow_runs[] | "\(.status) \(.conclusion)"')
  if grep -q '^completed success$' <<<"$runs"; then
    echo "CI passed on $sha."
    exit 0
  fi
  if [ -z "$runs" ] || ! grep -qv '^completed ' <<<"$runs"; then
    echo "::error::CI has not passed on $sha (push it to main without [skip ci] and let CI pass first)."
    exit 1
  fi
  if ((SECONDS > deadline)); then
    echo "::error::CI on $sha did not finish within 30 minutes."
    exit 1
  fi
  echo "Waiting for CI on $sha..."
  sleep 20
done
