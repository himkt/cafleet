# Register a Director from a running PTY

**Status**: Complete

[Issue #743](https://github.com/himkt/cafleet/issues/743) reports that `claude --resume` could start a conversation but could not register it.

`cafleet launch` runs the supplied command in a PTY. The command owns its arguments. Startup needs only the terminal and executable.

`fleet create --coding-agent AGENT` finds the enclosing relay, opens a temporary private Unix socket and signals the relay. The relay checks the running child, version, chat editor, selected database and pane, then publishes the session. The existing registration transaction binds the fleet. Delivery starts only after commit. The same PTY stays open on refusal and can register again after deletion.
