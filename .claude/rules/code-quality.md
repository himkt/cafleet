# Code Quality

## Required values and defaults

Check the presence of required values at the point where the program reads them. Surface missing input or corrupt stored state as an error. Assert an internal invariant when reasoning about the program establishes that it must hold. Apply a default when the interface defines it for a valid missing or optional value.

| Language | Required value |
|---|---|
| Go | Check `value, ok := m[key]` when absence matters. Check the error from reads and decoders before using their result. |
| Rust | Index a map when the key is an invariant. Use `?` for a recoverable error or `.expect(...)` with the reason the value must exist. |
| TypeScript | Use the declared value for required typed fields. Validate input from outside the type boundary before using it. |

## Comments

Express intent through names, types and control flow. Use comments for invariants, ordering constraints and external behavior that the code cannot express. Record design rationale in its design document.

## Test placement

Keep each test group that detects a distinct material failure or checks behavior required by the [conformance and release requirements](../../docs/docs/contributing.md#testing-and-release-acceptance). Identify the defect and its observable consequence, then choose the shortest independent check at each required conformance level. When replacing tests, transfer unique assertions first and remove superseded cases and any fixtures or helpers they alone used.

### Go CLI tests

- Use Go's `testing` package in `_test.go` files beside the code that owns the behavior. Keep test helpers and subprocess entry points in test files. Share a helper where the package has multiple callers for the same setup.
- Run the production entry point responsible for the behavior. Assert observable outputs and effects such as the exact bytes offered to the PTY, durable broker rows, or installed bytes matching the embedded assets.
- Use named subtests for related scenarios with distinct consequences. Keep synthetic inputs as literals or generated data in test files. Use private, disposable state for real process, SQLite, PTY and socket fixtures.
- Replay every recording in `assets/conformance/screens/` as described in [Native screen conformance](../../docs/docs/contributing.md#native-screen-conformance). Exercise distinct runtime decisions separately from screen replay.
- Inject time into deterministic runner, broker and transport scenarios. Use real waits and deadlines when the test exercises a process, PTY, socket or lock under real timing.
- Put fault injection behind test-owned boundaries. When reproducing release comparisons, run independent processes with explicit executable paths and disposable state. Keep raw runtime captures in private scratch and record reproducible commands and sanitized results in the design directory.

### Rust terminal library tests

- Keep tests inside the [`cafleet-terminal` crate](../../crates/cafleet-terminal/Cargo.toml). Put each test in the inline `#[cfg(test)] mod tests` of the implementation file that owns its asserted behavior.
- Keep fixture setup in the owning test module. Place a helper shared across implementation files in an inline `#[cfg(test)]` support module beside the type it builds. Use test-only implementations beside the associated type.
- Exercise portable behavior with default features and Unix terminal operations with the `pty` feature. Keep real PTY fixture operations within the tests that exercise them.

## Database schema

Describe tables, columns and constraints in [the schema reference](../../SPEC.md#database-schema). Maintain executable SQL in [`assets/schema.sql`](../../assets/schema.sql) and generate the Go embedding from those bytes. Verify schema initialization against the resulting SQLite catalog. Keep compatibility checks and initialization in the owning storage package. Follow [database selection](../../assets/skills/cafleet/cli.md#database-selection) and the [schema-version guard](../../SPEC.md#database-selection-and-compatibility) for file identity and compatibility.
