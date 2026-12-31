---
{
  "description": "CAFleet-spawned member whose shell runs the listed CAFleet member operations.",
  "mode": "primary",
  "permission": {
    "shell": {
      "*": "deny",
      "cafleet message send *": "allow",
      "cafleet message show *": "allow",
      "cafleet agent ready *": "allow",
      "cafleet agent assignment-ack *": "allow",
      "cafleet agent inbox *": "allow",
      "cafleet agent inbox": "allow",
      "cafleet agent reply *": "allow",
      "cafleet agent claim-show *": "allow",
      "cafleet agent workflow-view *": "allow",
      "cafleet agent evidence-publish *": "allow",
      "cafleet agent evidence-read *": "allow",
      "cafleet agent event-inspect *": "allow",
      "cafleet agent capture *": "allow",
      "cafleet agent repo-query *": "allow"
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

For a managed assignment, use the operation and database supplied by the verified startup and follow the installed CLI reference. Run the member operations granted by this preset and route any required denied command through the Member command procedure.

OpenCode denies shell commands outside the broker rules without a prompt. Route necessary denials to the Director and report any permission popup.
