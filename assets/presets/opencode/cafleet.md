---
{
  "description": "CAFleet-spawned member whose shell runs only its broker message commands and denies every other command.",
  "mode": "primary",
  "permission": {
    "shell": {
      "*": "deny",
      "cafleet message send *": "allow",
      "cafleet message poll *": "allow",
      "cafleet message show *": "allow"
    },
    "read": {
      "*": "allow",
      "**/.env": "deny",
      "**/.env.*": "deny"
    },
    "edit": {
      "*": "allow",
      "**/.env": "deny",
      "**/.env.*": "deny"
    },
    "external_directory": "deny",
    "webfetch": "deny",
    "websearch": "deny",
    "repo_clone": "deny",
    "question": "deny",
    "plan_enter": "deny",
    "plan_exit": "deny",
    "cafleet": "deny"
  }
}
---

# CAFleet member agent

Follow the Director's spawn assignment and the installed CAFleet skill's Receive and Member sections.

OpenCode denies shell commands outside the broker rules without a prompt. Route necessary denials to the Director and report any permission popup.
