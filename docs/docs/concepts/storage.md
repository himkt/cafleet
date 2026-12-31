# Storage

Use one SQLite file for a fleet's registry and durable messages. The CLI accesses it synchronously with bundled SQLite.

## Backend

The default path is `~/.local/share/cafleet/cafleet_<VERSION>.db`, where `<VERSION>` is the package version (the version field of `cafleet --version`, e.g. `0.31.1`). Pass `--database-url sqlite:///<path>` on a command to select another file. `<path>` is the plain file path after `sqlite:///`, so an absolute path takes four slashes (`sqlite:////srv/fleet.db`); SQLite URI forms are read as file names, and an empty path or `:memory:` is refused. A relative path resolves against the invoking working directory, and the selected file is then canonicalized for shared pane-lock identity. `member create` writes the canonical URL into the generated `DATABASE URL` line and shell-quotes it in the generated `READY COMMAND`. Members pass that URL on subsequent commands. A URL containing CR or LF is refused before creation ([database selection](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#database-selection)).

Set `HOME` to a nonempty absolute UTF-8 path before running `setup`, even when selecting a database explicitly. Commands that only need a database can use an explicit path independently of `HOME`.

Connections enforce foreign keys and normally use `PRAGMA busy_timeout=5000`; PTY delivery uses zero busy wait at the write boundary. Fleet creation writes its registry and current Director placement in one transaction, and [Members](members.md#registration-and-readiness) covers failed member creation.

[Director registration](director.md#launch-and-register) records the relay’s process identity, database identity and pane in that database. The fleet creation transaction binds the session. Keep this file at its original path. A copy or replacement cannot take over the live binding.

## Relational model

Typed columns store every routing field and required enum. The [database schema](https://github.com/himkt/cafleet/blob/main/SPEC.md#database-schema) owns the table definitions. A missing required Director, placement field or valid enum fails at the read boundary.

## Schema management

A compatible file has CAFleet's application identity and records that the running CLI's cafleet version initialized it. The compatibility check preserves an incompatible database and its existing WAL and SHM files byte for byte. It runs before setup installs assets.

| Selected state | Setup behavior |
|---|---|
| Missing file, or an empty SQLite file with identity zero and no user tables | Apply the embedded schema transactionally |
| Valid file of this version | Proceed idempotently |
| Other populated/identified file, another version's file, or a file that is not an SQLite database | Report incompatible format before writes |

SQLite reserves names beginning with the literal `sqlite_` prefix, ignoring ASCII case. A table named `sqlitebackup` belongs to the user and prevents initialization. Concurrent setup calls check the schema under the write lock. Only the call that creates it reports initialization. If the subsequent read fails, inspect the selected file with `cafleet doctor` before retrying.

Run `cafleet setup` after installation. Normal commands and the read-only `doctor` check use the same [database compatibility rules](https://github.com/himkt/cafleet/blob/main/SPEC.md#database-selection-and-compatibility). See the [CLI error reference](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#error-messages) for exact messages.

### Upgrading cafleet

Use a fresh database for each CAFleet version or incompatible development build. Keep existing files for inspection with their matching releases.

1. Finish and delete active fleets with their matching release before replacing its binary and assets.
2. After upgrading, run `cafleet setup` once. It creates the version's `~/.local/share/cafleet/cafleet_<VERSION>.db` and installs the embedded assets; until then `cafleet doctor` reports the database as absent.
3. Create your fleets anew.

For an explicit `--database-url`, select a fresh path when running setup. When moving from v0.45.0 to v0.46.0, use v0.45.0 to quiesce the old fleets and keep their database and artifacts for history. Use the v0.46.0 executable and its freshly installed assets to launch new sessions.

## Installed assets

Setup writes each backend's embedded skills and any preset or plugin, and `cafleet doctor` compares every installed file with the embedded copy at each backend's resolved path. Operator customizations belong outside setup-owned assets.

## Retention and pane locks

Deregistration and fleet deletion retain message history while active query paths filter the registry state. Input ownership uses stable lockfiles beside the canonical database file ([pane input lock](https://github.com/himkt/cafleet/blob/main/SPEC.md#deliver-terminal-input)); keep them in place while processes may use the database.

Managed evidence uses fleet-private storage tied to the original database instance. Use `evidence-read` to verify the original bytes and current access grant. Use `evidence-export` for authorized originals that must remain available after fleet deletion. Fleet teardown retires private workflow state and spawn plans, fences access to private evidence, and resumes interrupted evidence cleanup on recovery. Broker history remains available through `message show`. See the [fleet-private evidence reference](https://github.com/himkt/cafleet/blob/main/assets/skills/cafleet/cli.md#fleet-private-evidence).

## Member runtime artifacts

Member runners keep a private runtime namespace beside the canonical database, separate for each database file and instance; replacing the database file at the same pathname fences old runners. The [runner boundary contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#runner-ownership-and-recovery) owns paths, permissions, validation and runtime-record recovery.

Terminal transport continues independently of database contention. Events become durable at SQLite commit, and a runner crash loses only transitions that had not committed. Event evidence stores no screen-derived text or hidden-text hash. Each interaction stores the digest within its evidence object. Authoritative reads validate canonical evidence and expose the validated digest in the interaction summary. The [storage pressure contract](https://github.com/himkt/cafleet/blob/main/SPEC.md#runner-ownership-and-recovery) defines bounded pressure and exclusive recovery.
