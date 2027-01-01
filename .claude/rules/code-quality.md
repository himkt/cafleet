# Code Quality

## Required values and defaults

Check the presence of required values at the point where the program reads them. Surface missing input or corrupt stored state as an error. Assert an internal invariant when reasoning about the program establishes that it must hold. Apply a default when the interface defines it for a valid missing or optional value.

| Language | Required value |
|---|---|
| Go | Check `value, ok := m[key]` when absence matters. Check the error from reads and decoders before using their result. |
| TypeScript | Use the declared value for required typed fields. Validate input from outside the type boundary before using it. |

## Comments

Express intent through names, types and control flow. Use comments for invariants, ordering constraints and external behavior that the code cannot express. Record design rationale in its design document.

## Test placement

Keep each test group that detects a distinct material failure or checks behavior required by the [conformance and release requirements](../../docs/docs/contributing.md#testing-and-release-acceptance). Identify the defect and its observable consequence, then choose the shortest independent check at each required conformance level. When replacing tests, transfer unique assertions first and remove superseded cases and any fixtures or helpers they alone used.

### Go CLI tests

- Write unit tests with Go's `testing` package in `_test.go` files beside the code that owns the behavior. Keep shared fixtures in the owning package.
- Use controlled inputs, clocks and in-memory streams to isolate the behavior under test. Assert observable results such as output bytes, returned errors or a change in state.
- Replay every recording in `assets/conformance/screens/` as described in [Native screen conformance](../../docs/docs/contributing.md#native-screen-conformance). Keep synthetic inputs in the test files.

## Database schema

Describe tables, columns and constraints in [the schema reference](../../SPEC.md#database-schema). Maintain executable SQL in [`assets/schema.sql`](../../assets/schema.sql) and generate the Go embedding from those bytes. Verify schema initialization against the resulting SQLite catalog. Keep compatibility checks and initialization in the owning storage package. Follow [database selection](../../assets/skills/cafleet/cli.md#database-selection) and the [schema-version guard](../../SPEC.md#database-selection-and-compatibility) for file identity and compatibility.
