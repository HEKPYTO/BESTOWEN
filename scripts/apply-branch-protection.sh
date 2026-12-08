#!/usr/bin/env bash
set -euo pipefail

repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)

gh api --method PUT "repos/$repo/branches/main/protection" --input - <<'JSON'
{
  "required_status_checks": {
    "strict": true,
    "contexts": [
      "editors",
      "fuzz (macos-latest, none, none, 120, true, 60)",
      "fuzz (ubuntu-latest, address, address, 600, false, 90)",
      "fuzz (ubuntu-latest, undefined, none, -C overflow-checks=on -C debug-assertions=on, 600, false, 90)",
      "install (macos-latest)",
      "install (ubuntu-latest)",
      "install (windows-latest)",
      "package",
      "python-free",
      "semantic",
      "semantic-full",
      "soak",
      "soak-3h",
      "test (macos-latest)",
      "test (ubuntu-latest)",
      "windows",
      "windows-lsp"
    ]
  },
  "enforce_admins": true,
  "required_pull_request_reviews": null,
  "restrictions": null,
  "required_linear_history": false,
  "allow_force_pushes": false,
  "allow_deletions": false,
  "block_creations": false,
  "required_conversation_resolution": true,
  "lock_branch": false,
  "allow_fork_syncing": false
}
JSON
