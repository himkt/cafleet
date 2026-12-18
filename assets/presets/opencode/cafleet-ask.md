---
{
  "description": "CAFleet-spawned member whose shell runs only its broker message commands and opens a native permission form for the Director to answer for every other command.",
  "mode": "primary",
  "permission": {
    "shell": {
      "*": "ask",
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

For shell commands outside the broker rules, leave the native form for the Director and continue from OpenCode's result.
