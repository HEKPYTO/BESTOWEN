#!/usr/bin/env bash
set -euo pipefail

repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)

gh api --method PUT "repos/$repo/branches/main/protection" --input - <<'JSON'
{
  "required_status_checks": {
    "strict": true,
    "contexts": [
      "audit",
      "editors",
      "install (macos-latest)",
      "install (ubuntu-latest)",
      "install (windows-latest)",
      "oracle (1.20, 28)",
      "oracle (1.20, 29)",
      "semantic",
      "semantic-full",
      "soak",
      "test (macos-latest)",
      "test (ubuntu-latest)",
      "windows"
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
