# CAFleet — Reimplementation Specification

## 1. Overview & goals

CAFleet coordinates coding agents in tmux or herdr. A fleet has a Director and its Members. The broker stores their messages, and each attached runner connects the native session to its pane.

[Spec.lean](lean/Spec.lean) is the root of the Lean library. Each entry below gives a search term in its defining file. Start with the public contract for your scenario, then follow its component definitions. The theorem entries state which properties have proofs. Run `mise //:proof` to build the library and check the guide, theorem types, axioms and recordings. The [contributor guide](../docs/docs/contributing.md) explains how to compare the implementation.

### 1.1 Conformance

An execution has a scenario, an initial world, a sequence of turns and an observation. The runner path includes the history inherited at invocation. The CLI path includes arguments, streams, environment and release inputs. Session traces follow extension callbacks and agent notifications in order.

For a runner or planning observation, start at creation with the registered owner bindings. Carry the planner's progress and the original write evidence across the inherited prefix. Supply ordered replies and the raw checks for each notification literal and submit request. Both scenarios replay the same turns and require the same effects.

- Recover the runner trace from a checked planning trace — [`Conformance.planning_runner`](lean/Spec/Conformance.lean)
- Operation ownership, host requirements and observable fields — [`Conformance.operationMatches`](lean/Spec/Conformance.lean)
- Trace extension from inherited state — [`Conformance.runner_history`](lean/Spec/Conformance.lean)
- Rejection of a changed effect list — [`Conformance.runner_rejects_changed_effects`](lean/Spec/Conformance.lean)
- Acceptance of a checked runner trace from a reachable start — [`Conformance.runner_check_iff`](lean/Spec/Conformance.lean)
- Execution traces and observations — [`Conformance.Accepts`](lean/Spec/Conformance.lean)
- Inherited protocol state — [`Conformance.World.Reachable`](lean/Spec/Conformance.lean)
- Extension calls in session order — [`Conformance.extensionTrace`](lean/Spec/Conformance.lean)
- Notification processing and Director actions — [`Conformance.agentTrace`](lean/Spec/Conformance.lean)
- Runner observations through the public contract — [`Conformance.runner_iff`](lean/Spec/Conformance.lean)
- Ordered exact fields, identity substitution and host causes — [`Release.observationMatches`](lean/Spec/Release.lean)

## 2. Host requirements

Host observations describe the filesystem, processes, terminal, multiplexer and SQLite environment in which a scenario runs.

- SQLite and operation-specific host requirements — [`Release.hostSupports`](lean/Spec/Release.lean)

## 3. Release inputs

The [release version](../Cargo.toml), [shipped skills](../assets/skills/), [presets](../assets/presets/), [extensions](../assets/extensions/) and [database schema](schema.sql) accompany the executable. The [publication workflow](../.github/workflows/release.yml) identifies the build targets.

- Visible asset files in relative path order — [`Release.collectAssets`](lean/Spec/Release.lean)
- Embedded SQL and release asset bytes — [`Release.embed`](lean/Spec/Release.lean)
- Ordered installation effects and retained prefix on failure — [`Release.setupPlan`](lean/Spec/Release.lean)
- Final target tree after completed installation effects — [`Release.applySetupEffects`](lean/Spec/Release.lean)
- Final installed bytes from completed installation effects — [`Release.installedFiles`](lean/Spec/Release.lean)

## 4. Process responsibilities

- CLI, multiplexer, runner, relay and native host responsibilities — [`Release.responsibilityOwner`](lean/Spec/Release.lean)

## 5. Shared domain model

The storage types distinguish public records, raw SQLite values and in-flight reservations. A recipient identifies a queue within a database. A run and an operation key identify ordinary input within a database.

### 5.1 Timestamps

- UTC wall-clock timestamp formatting — [`Storage.WallTime.stamp`](lean/Spec/Storage.lean)
- Stored timestamp parsing for age arithmetic — [`Storage.parseAgeTimestamp`](lean/Spec/Storage.lean)

### 5.2 Core entities

A fleet groups a Director and its Members. Messages join a sender to a recipient. A placement describes a pane, and a run identifies the process that owns a PTY. The [schema](schema.sql) gives their storage representation.

### 5.3 Enums

- Member status decoding — [`Storage.memberStatus`](lean/Spec/Storage.lean)

### 5.4 Member kind discriminator

- Root Director discrimination — [`Storage.memberKind`](lean/Spec/Storage.lean)

### 5.5 Recipient and pending placement

- Pending or concrete placement decoding — [`Storage.decodePlacement`](lean/Spec/Storage.lean)

### 5.6 Typed records and wire presenters

- Public message projection — [`Storage.decode`](lean/Spec/Storage.lean)
- Raw public columns, requested message ID and UTF-8 errors — [`Storage.decodeMessageRead`](lean/Spec/Storage.lean)
- Fleet record decoding — [`Storage.decodeFleet`](lean/Spec/Storage.lean)

## 6. Operations

Follow a command from parsing through its broker, multiplexer and runtime operations. The presentation entries cover the bytes visible to the caller.

### 6.1 Persistence & Schema

- Database URL file path — [`Storage.databasePath`](lean/Spec/Storage.lean)
- Plain SQLite filename — [`Storage.plainFilename`](lean/Spec/Storage.lean)
- Database wait budget — [`Storage.busyTimeoutMs`](lean/Spec/Storage.lean)
- Guarded database selection — [`Storage.requireCurrent`](lean/Spec/Storage.lean)

### 6.2 Broker

#### Fleets

- Fleet lookup — [`Broker.requireFleet`](lean/Spec/Broker.lean)
- Live fleet validation — [`Broker.requireLiveFleet`](lean/Spec/Broker.lean)
- Director placement lookup — [`Broker.directorPlacement`](lean/Spec/Broker.lean)
- Fleet ID allocation — [`Broker.allocateFleet`](lean/Spec/Broker.lean)
- Unbound launch recheck — [`Broker.verifyUnbound`](lean/Spec/Broker.lean)
- Fleet registration — [`Broker.registerFleet`](lean/Spec/Broker.lean)
- Fleet listing — [`Broker.listFleets`](lean/Spec/Broker.lean)
- Final fleet deletion — [`Broker.deleteFleet`](lean/Spec/Broker.lean)

#### Members

- Pending registration and ordinal advancement — [`Broker.registerMember`](lean/Spec/Broker.lean)
- Concrete placement publication — [`Broker.publishPlacement`](lean/Spec/Broker.lean)
- Ordinary member deregistration — [`Broker.deregisterMember`](lean/Spec/Broker.lean)
- Joined active member lookup — [`Broker.getMember`](lean/Spec/Broker.lean)
- Selected activity age — [`Broker.memberActivity`](lean/Spec/Broker.lean)
- Active roster — [`Broker.listMembers`](lean/Spec/Broker.lean)

#### Messaging

- Fresh queue insertion preserves snapshots — [`Queue.insert_preserves_snapshot`](lean/Spec/Runner/Snapshot.lean)
- Read-only message lookup — [`Broker.showMessage`](lean/Spec/Broker.lean)
- Ordered send validation and insertion — [`Broker.send`](lean/Spec/Broker.lean)
- Immediate send transaction — [`Broker.sendTransaction`](lean/Spec/Broker.lean)
- Recipient head selection — [`Messaging.select`](lean/Spec/Queue.lean)
- SQLite timestamp and ID order — [`Messaging.sqlOrder`](lean/Spec/Queue.lean)
- SQLite BINARY byte comparison — [`Messaging.sqlOrder_binary`](lean/Spec/Queue.lean)
- SQL selection result — [`Messaging.SqlSelection`](lean/Spec/Queue.lean)
- Executable selector agreement with SQL — [`Messaging.sqlHead_agrees`](lean/Spec/Queue.lean)
- Empty queue equivalence — [`Messaging.select_none_iff`](lean/Spec/Queue.lean)
- Reservation priority across insertion — [`Messaging.select_preserves_reserved_on_insert`](lean/Spec/Queue.lean)
- SQL snapshot premises — [`Queue.Snapshot`](lean/Spec/Queue.lean)
- Ordered unique timestamp domain — [`Queue.timestampDomain`](lean/Spec/Queue.lean)
- History-stable timestamp rank — [`Queue.rank`](lean/Spec/Queue.lean)
- Rank comparison and equality — [`Queue.rank_comparison`](lean/Spec/Queue.lean)
- Rank stability across prefixes — [`Queue.rank_prefix_stable`](lean/Spec/Queue.lean)
- Row map projection — [`Queue.rankedRows`](lean/Spec/Queue.lean)
- Selector agreement with the ranked relation — [`Queue.select_ranked`](lean/Spec/Queue.lean)
- Unique ranked head — [`Queue.select_ranked_iff`](lean/Spec/Queue.lean)
- Queue head and empty queue — [`Messaging.Select`](lean/Spec/Messaging.lean)
- Reservation and accounting histories — [`Messaging.Reachable`](lean/Spec/Messaging.lean)
- Exclusive reservation — [`Messaging.reservation_unique`](lean/Spec/Messaging.lean)
- Bounds on committed progress — [`Messaging.reserved_progress`](lean/Spec/Messaging.lean)
- Reservation priority — [`Messaging.reserved_head`](lean/Spec/Messaging.lean)
- Uniqueness of head selection — [`Messaging.selection_unique`](lean/Spec/Messaging.lean)
- Reservation priority across sends — [`Messaging.insert_preserves_head`](lean/Spec/Messaging.lean)
- Exclusion of terminal rows — [`Messaging.terminal_excluded`](lean/Spec/Messaging.lean)
- Attempt bound per part — [`Messaging.at_most_one_attempt`](lean/Spec/Messaging.lean)
- Delivery evidence for a sent row — [`Messaging.sent_delivered`](lean/Spec/Messaging.lean)
- Crash and retirement after multipart delivery — [`Messaging.multipart_crash_retirement`](lean/Spec/Messaging.lean)

#### Broker errors

- Transaction result and durable branch — [`Broker.finish`](lean/Spec/Broker.lean)
- Rollback preserves rows — [`Broker.rollback_preserves_rows`](lean/Spec/Broker.lean)
- Committed state survives a lost reply — [`Broker.committed_lost_reply_preserves_update`](lean/Spec/Broker.lean)

### 6.3 CLI

- Byte-level command observations and parser variation — [`Cli.acceptsBytes`](lean/Spec/Cli.lean)
- Invocation effects and completion — [`Cli.run`](lean/Spec/Cli.lean)
- Byte argv validation — [`Cli.runBytes`](lean/Spec/Cli.lean)
- Invocation evidence admissibility — [`Cli.admissible`](lean/Spec/Cli.lean)
- Transition evidence completeness — [`Cli.Transition.completeEvidence`](lean/Spec/Cli/Execution.lean)
- Ordered execution and process completion — [`Cli.runExecution`](lean/Spec/Cli/Execution.lean)

#### Subcommand summary

- Subcommand paths — [`Cli.Command.path`](lean/Spec/Cli/Syntax.lean)
- Command syntax and option domains — [`Cli.Command.syntax`](lean/Spec/Cli/Syntax.lean)

#### Database selection

- Database override selection — [`Cli.DatabaseOptions.select`](lean/Spec/Cli/Syntax.lean)
- Per-level option insertion — [`Cli.DatabaseOptions.add`](lean/Spec/Cli/Syntax.lean)
- Leaf override — [`Cli.database_leaf_precedence`](lean/Spec/Cli/Syntax.lean)
- Group override — [`Cli.database_group_precedence`](lean/Spec/Cli/Syntax.lean)
- Root override — [`Cli.database_root_precedence`](lean/Spec/Cli/Syntax.lean)
- Same-level repeat rejection — [`Cli.database_duplicate_rejected`](lean/Spec/Cli/Syntax.lean)
- Invocation settings selection — [`Cli.settings`](lean/Spec/Cli/Core.lean)

#### Global Options

- Help, version and parse-error process outcomes — [`Cli.rejectSyntax`](lean/Spec/Cli/Core.lean)

##### CLI parse rules

- Structured argv parsing — [`Cli.parse`](lean/Spec/Cli/Parse.lean)

#### Help text

- Command help and backend choice descriptions — [`Cli.help`](lean/Spec/Cli/Presentation.lean)

#### Output shapes

- Process output and writer observations — [`Cli.emit`](lean/Spec/Cli/Execution.lean)

##### Member list output

- Roster output and activity presentation — [`Cli.Member.roster`](lean/Spec/Cli/Member.lean)
- Placement wire fields — [`Cli.Member.placement`](lean/Spec/Cli/Member.lean)

#### Director-only command guard

- Subject fleet and live root Director guard — [`Cli.requireDirector`](lean/Spec/Cli/Core.lean)

#### `permissions.allow` coverage

- Isolated broker invocation coverage — [`Backend.memberBrokerCall`](lean/Spec/Backend.lean)

#### Text bodies (positional `TEXT` / `--file`)

- Body source and UTF-8 boundaries — [`Cli.readBody`](lean/Spec/Cli/Execution.lean)
- Nonblank message and spawn text — [`Cli.resolveBody`](lean/Spec/Cli/Execution.lean)
- Unicode blank predicate — [`Cli.blank`](lean/Spec/Cli/Parse.lean)
- Native command source and line ending — [`Cli.resolveExec`](lean/Spec/Cli/Execution.lean)
- Prompt and command line validity — [`Cli.validInputLine`](lean/Spec/Cli/Execution.lean)

#### Validation order

- Common invocation gates and command preparation — [`Cli.prepareInvocation`](lean/Spec/Cli/Core.lean)

#### `cafleet setup` — Onboarding and Schema Management

- Database preparation and release asset installation — [`Cli.setupCommand`](lean/Spec/Cli/Core.lean)

##### Config-dir resolution

- Backend configuration paths and forwarded override — [`Backend.resolveConfig`](lean/Spec/Backend.lean)

#### Schema-version guard

- Invocation preflight, open and schema revalidation — [`Cli.openInvocation`](lean/Spec/Cli/Core.lean)
- Read-only snapshot selection and change detection — [`Cli.preflightDatabase`](lean/Spec/Cli/Execution.lean)
- Live connection setup and file classification — [`Cli.classifyLiveDatabase`](lean/Spec/Cli/Execution.lean)
- Serialized initialization and rollback under the write lock — [`Cli.initializeSetup`](lean/Spec/Cli/Core.lean)

#### `cafleet fleet` — Fleet Management

##### `fleet create`

- Naming diagnostic — [`Cli.Fleet.namingDiagnostic`](lean/Spec/Cli/Fleet.lean)
- Director registration and window naming transaction — [`Cli.Fleet.create`](lean/Spec/Cli/Fleet.lean)

##### `launch`

- Director relay attachment and generation publication — [`Cli.Fleet.attachRelay`](lean/Spec/Cli/Fleet.lean)
- Launch executable — [`Cli.Fleet.launchExecutable`](lean/Spec/Cli/Fleet.lean)
- Child status — [`Cli.Fleet.childStatus`](lean/Spec/Cli/Fleet.lean)
- Relay turns and bounded final output drain — [`Cli.Fleet.relay`](lean/Spec/Cli/Fleet.lean)
- Launch — [`Cli.Fleet.launch`](lean/Spec/Cli/Fleet.lean)

##### Caller pane verification

- Caller pane variables and server discovery — [`Cli.Fleet.discoverMux`](lean/Spec/Cli/Fleet.lean)
- Platform process observations — [`Cli.Fleet.observedProcess`](lean/Spec/Cli/Fleet.lean)
- Verified macOS system login exception — [`Cli.Fleet.macLogin`](lean/Spec/Cli/Fleet.lean)
- macOS kernel argument vector — [`Cli.Fleet.macArgv`](lean/Spec/Cli/Fleet.lean)
- macOS parent PID from ps output — [`Cli.Fleet.macParent`](lean/Spec/Cli/Fleet.lean)
- Linux procfs entry bytes and read errors — [`Cli.Fleet.linuxEntry`](lean/Spec/Cli/Fleet.lean)
- Ancestry — [`Cli.Fleet.ancestry`](lean/Spec/Cli/Fleet.lean)
- Linux parent PID and argv decoding — [`Cli.Fleet.linuxProcess`](lean/Spec/Cli/Fleet.lean)
- Linux nested PID namespace detection — [`Cli.Fleet.linuxNested`](lean/Spec/Cli/Fleet.lean)
- Shared ancestor — [`Cli.Fleet.sharedAncestor`](lean/Spec/Cli/Fleet.lean)
- Shared refusal — [`Cli.Fleet.sharedRefusal`](lean/Spec/Cli/Fleet.lean)
- Verify caller — [`Cli.Fleet.verifyCaller`](lean/Spec/Cli/Fleet.lean)
- Launch and fleet command execution — [`Cli.Fleet.execute`](lean/Spec/Cli/Fleet.lean)

###### Director launch discovery

- Discover — [`Cli.Fleet.discover`](lean/Spec/Cli/Fleet.lean)

##### `fleet list`

- List result — [`Cli.Fleet.listResult`](lean/Spec/Cli/Fleet.lean)

##### `fleet show`

- Show result — [`Cli.Fleet.showResult`](lean/Spec/Cli/Fleet.lean)

##### `fleet delete`

- Fleet teardown, deregistration and signal handling during cleanup — [`Cli.Fleet.delete`](lean/Spec/Cli/Fleet.lean)

#### `cafleet doctor` — Environment Diagnosis

- Read-only diagnostic command and output completion — [`Cli.Doctor.execute`](lean/Spec/Cli/Doctor.lean)
- Independent diagnostic checks and probe order — [`Cli.Doctor.gather`](lean/Spec/Cli/Doctor.lean)

##### Terminal report

- Report formatting from one ordered snapshot — [`Cli.Doctor.render`](lean/Spec/Cli/Doctor.lean)
- Terminal status color selection — [`Cli.Doctor.terminalColor`](lean/Spec/Cli/Doctor.lean)

##### Check rows

- Multiplexer, server and caller-pane checks — [`Cli.Doctor.multiplexerChecks`](lean/Spec/Cli/Doctor.lean)
- Backend configuration, executable and installation checks — [`Cli.Doctor.backendChecks`](lean/Spec/Cli/Doctor.lean)
- Native version response decoding — [`Cli.Doctor.parseProbe`](lean/Spec/Cli/Doctor.lean)

###### Member runtime checks

- Runner reply identity and process generation validation — [`Cli.Doctor.validateMemberReply`](lean/Spec/Cli/Doctor.lean)
- Member runtime, geometry and exceptional delivery rows — [`Cli.Doctor.memberChecks`](lean/Spec/Cli/Doctor.lean)
- Strict observation gap cutoff — [`Cli.Doctor.gapExpired`](lean/Spec/Cli/Doctor.lean)

###### Director session checks

- Sample timestamp and five-second freshness — [`DirectorStatus.fresh`](lean/Spec/DirectorStatus.lean)
- Live and stored delivery projection — [`DirectorStatus.selectEvidence`](lean/Spec/DirectorStatus.lean)
- Director binding liveness, delivery and sample geometry checks — [`Cli.Doctor.directorChecks`](lean/Spec/Cli/Doctor.lean)
- Director sample freshness — [`Cli.Doctor.sampleFresh`](lean/Spec/Cli/Doctor.lean)
- Director sample freshness at five seconds proof — [`Cli.Doctor.sampleFresh_inclusive`](lean/Spec/Cli/Doctor.lean)

#### `cafleet message` — Message Broker

- Send and show operation dispatch and output — [`Cli.messageCommand`](lean/Spec/Cli/Core.lean)
- Requested message lookup and public row decoding — [`Cli.readPublicMessage`](lean/Spec/Cli/Core.lean)

#### `cafleet member` — Member Lifecycle + Pane Interaction

- Member lifecycle, signal deferral and roster commands — [`Cli.Member.execute`](lean/Spec/Cli/Member.lean)
- Creation deadline from layout acquisition through the start acknowledgement — [`Cli.Member.create`](lean/Spec/Cli/Member.lean)
- Requested permission mode, selection source and launch arguments in the registered run — [`Cli.Member.LaunchIntent.encode`](lean/Spec/Cli/Member.lean)
- Target refresh, recorded run recovery and cleanup before pane close — [`Cli.Member.delete`](lean/Spec/Cli/Member.lean)
- Recorded run, correlated health, unresolved receipts and delivery status — [`Cli.Member.showMember`](lean/Spec/Cli/Member.lean)

##### `member create`

###### Spawn-prompt substitution

- Placeholder validation and literal braces — [`Cli.Member.parseSpawnPrompt`](lean/Spec/Cli/Member.lean)
- Assigned identity substitution — [`Cli.Member.Prompt.render`](lean/Spec/Cli/Member.lean)

###### Creation failure compensation

The [member creation path](#cafleet-member--member-lifecycle--pane-interaction) includes pane, descriptor, process and transaction cleanup.

##### `member prompt`

- Wrapped prompt and exec, run identity, retained outcomes, live eligibility and signal deferral — [`Cli.Control.dispatchMember`](lean/Spec/Cli/Control.lean)
- Refusal text and effect boundary — [`Cli.Control.deliveryRefusal`](lean/Spec/Cli/Control.lean)
- Effect-independent input identity — [`Cli.Control.inputDigest`](lean/Spec/Cli/Control.lean)

##### `member exec`

The [ordinary input dispatch](#member-prompt) covers both prompts and native execution.

##### `member press`

- Explicit key validation, lock, target check and dispatch — [`Cli.Control.pressMember`](lean/Spec/Cli/Control.lean)
- Uncertainty after a writing invocation begins — [`Cli.Control.pressDiagnostic`](lean/Spec/Cli/Control.lean)

##### `member capture`

- Capture on the registered server, output rendering and digest — [`Cli.Control.captureMember`](lean/Spec/Cli/Control.lean)

#### Runtime presentation

- Ordered runtime summary — [`Cli.Control.runtimeValue`](lean/Spec/Cli/Control.lean)

#### Runtime event and input commands

- Verified event and interaction output — [`Cli.Control.eventPresentation`](lean/Spec/Cli/Control.lean)
- Durable receipt output — [`Cli.Control.inputPresentation`](lean/Spec/Cli/Control.lean)
- Idempotence and owner synchronization before settlement — [`Cli.Control.reconcileInput`](lean/Spec/Cli/Control.lean)

#### Permission commands

- Immutable response binding — [`Permission.fixedResponse`](lean/Spec/Permission.lean)
- Permission association and pinned runner dispatch — [`Cli.Control.permissionCommand`](lean/Spec/Cli/Control.lean)
- Permission visibility and interaction from the same observation — [`Cli.Control.PermissionSnapshot`](lean/Spec/Cli/Control.lean)
- Descriptor, placement and owner checks during permission exchange — [`Cli.Control.PermissionLockEvidence`](lean/Spec/Cli/Control.lean)
- Exact permission inspection output — [`Cli.Control.permissionInspectionPresentation`](lean/Spec/Cli/Control.lean)
- Exact permission response output — [`Cli.Control.permissionResponsePresentation`](lean/Spec/Cli/Control.lean)
- CLI control family execution — [`Cli.Control.execute`](lean/Spec/Cli/Control.lean)
- Token issue, reuse, and supported answer keys — [`Permission.inspect`](lean/Spec/Permission.lean)
- Response admission and zero-byte refusal — [`Permission.respond`](lean/Spec/Permission.lean)

#### Error Messages

- Parse diagnostic headline — [`Cli.Diagnostic.headline`](lean/Spec/Cli/Parse.lean)
- Storage failure diagnostics — [`Cli.storageFailure`](lean/Spec/Cli/Execution.lean)
- Ordered context line — [`Cli.Context.line`](lean/Spec/Cli/Presentation.lean)

### 6.4 Output & Formatting

#### Rendered shape

- Result bytes and capture terminator — [`Formatting.render`](lean/Spec/Formatting.lean)
- Message envelope — [`Formatting.message`](lean/Spec/Formatting.lean)
- Message send acknowledgment — [`Formatting.sentMessage`](lean/Spec/Formatting.lean)

##### Text-mode projection

- Unicode scalar truncation — [`Formatting.truncateScalars`](lean/Spec/Formatting.lean)

#### CLI diagnostic encoding

- Application diagnostic — [`Formatting.applicationError`](lean/Spec/Formatting.lean)
- Parser diagnostic — [`Formatting.parseError`](lean/Spec/Formatting.lean)
- Writer outcome — [`Formatting.finish`](lean/Spec/Formatting.lean)
- Doctor report completion — [`Formatting.doctor`](lean/Spec/Formatting.lean)
- Doctor detail escaping — [`Formatting.doctorDetail`](lean/Spec/Formatting.lean)
- Database URL hint quoting — [`Formatting.shellWord`](lean/Spec/Formatting.lean)

#### Runtime observation messages

- Event body and envelope — [`Formatting.runtimeNotification`](lean/Spec/Formatting.lean)

#### ANSI stripping and CR-defrag

- Capture cleanup — [`Formatting.stripAnsi`](lean/Spec/Formatting.lean)

#### Formatter helper semantics

- Idle units — [`Formatting.idle`](lean/Spec/Formatting.lean)

##### Quoted text

- Unicode text representation — [`Formatting.quoteText`](lean/Spec/Formatting.lean)

#### JSON encoding

- SHA-256 digest of exact input bytes — [`Digest.sha256`](lean/Spec/Digest.lean)
- Ordered JSON input and duplicate detection — [`Wire.parseOrdered`](lean/Spec/Wire.lean)
- JSON input by value — [`Wire.parse`](lean/Spec/Wire.lean)
- Raw UTF-8 validation — [`Wire.decodeUtf8`](lean/Spec/Wire.lean)
- JSON string escapes — [`Wire.quote`](lean/Spec/Wire.lean)
- Compact ordered JSON — [`Wire.encode`](lean/Spec/Wire.lean)
- Canonical JSON rendering — [`Wire.canonical`](lean/Spec/Wire.lean)
- UTF-8 canonical byte preimage — [`Wire.canonicalBytes`](lean/Spec/Wire.lean)
- Canonical JSON digest — [`Wire.canonicalDigest`](lean/Spec/Wire.lean)

### 6.5 Multiplexer (tmux + herdr)

#### Backend selection

- Recorded — [`Multiplexer.recorded`](lean/Spec/Multiplexer.lean)
- Environment-based multiplexer selection — [`Multiplexer.detect`](lean/Spec/Multiplexer.lean)

#### Error taxonomy

- Process and pane cleanup diagnostics — [`Multiplexer.Error.render`](lean/Spec/Multiplexer.lean)

#### Subprocess output and deadlines

- Child cleanup and diagnostics — [`Multiplexer.Process.cleanup`](lean/Spec/Multiplexer/Process.lean)
- Raw process observations and ordered subprocess effects — [`Multiplexer.Process.evaluate`](lean/Spec/Multiplexer/Process.lean)
- Subprocess result and deadline error — [`Multiplexer.interpret`](lean/Spec/Multiplexer.lean)
- Process decision — [`Multiplexer.processDecision`](lean/Spec/Multiplexer.lean)

#### Pane input lock

- Canonical pane and fleet lock paths — [`Multiplexer.Lock.path`](lean/Spec/Multiplexer/Lock.lean)
- Open flags — [`Multiplexer.Lock.openFlags`](lean/Spec/Multiplexer/Lock.lean)
- Check attempt — [`Multiplexer.Lock.checkAttempt`](lean/Spec/Multiplexer/Lock.lean)
- Held descriptor and pathname identity check — [`Multiplexer.Lock.checkBinding`](lean/Spec/Multiplexer/Lock.lean)
- Release failure — [`Multiplexer.Lock.releaseFailure`](lean/Spec/Multiplexer/Lock.lean)
- Member error — [`Multiplexer.Lock.memberError`](lean/Spec/Multiplexer/Lock.lean)
- Wait bound — [`Multiplexer.Lock.waitBound`](lean/Spec/Multiplexer/Lock.lean)
- On busy — [`Multiplexer.Lock.onBusy`](lean/Spec/Multiplexer/Lock.lean)
- Sorted distinct pane locks for deletion — [`Multiplexer.Lock.deletionLockOrder`](lean/Spec/Multiplexer/Lock.lean)
- Deletion deadline — [`Multiplexer.Lock.deletionDeadline`](lean/Spec/Multiplexer/Lock.lean)

#### Termination during pane input

- Defer termination through completion or compensation — [`Cli.withTerminationSpan`](lean/Spec/Cli/Execution.lean)
- Restore the prior mask and deliver pending signals at the outermost exit — [`Cli.restoreTermination`](lean/Spec/Cli/Execution.lean)

- Enter span — [`Multiplexer.Lock.enterSpan`](lean/Spec/Multiplexer/Lock.lean)
- Deliver signal — [`Multiplexer.Lock.deliverSignal`](lean/Spec/Multiplexer/Lock.lean)
- Leave span — [`Multiplexer.Lock.leaveSpan`](lean/Spec/Multiplexer/Lock.lean)

#### Explicit key dispatch

- Verify the recorded context against the raw backend reply — [`Multiplexer.verifyPressTarget`](lean/Spec/Multiplexer.lean)
- Dispatch the requested keys and validate the raw acknowledgment — [`Multiplexer.writePressKeys`](lean/Spec/Multiplexer.lean)
- Parse keys — [`Multiplexer.parseKeys`](lean/Spec/Multiplexer.lean)
- Key args — [`Multiplexer.keyArgs`](lean/Spec/Multiplexer.lean)
- Revalidated explicit key dispatch — [`Multiplexer.dispatchKeys`](lean/Spec/Multiplexer.lean)

#### Push notifications

- Envelope and message identity — [`Agent.parseEnvelope`](lean/Spec/Agent.lean)
- Body and multipart syntax — [`Agent.parsePreview`](lean/Spec/Agent.lean)

#### Multiplexer context

- Explicit server selector — [`Multiplexer.Server.argv`](lean/Spec/Multiplexer.lean)

#### Fleet window layout

- Placement from registry occupancy and live window heights — [`Multiplexer.choosePlacement`](lean/Spec/Multiplexer.lean)
- Arithmetic capacity — [`Layout.fits`](lean/Spec/Layout.lean)
- Admission predicate — [`Layout.admits`](lean/Spec/Layout.lean)
- Slot size with pane chrome — [`Layout.slotRows`](lean/Spec/Layout.lean)
- Largest required slot — [`Layout.largestSlot`](lean/Spec/Layout.lean)
- Candidate columns — [`Layout.eligibleSides`](lean/Spec/Layout.lean)
- Window naming — [`Layout.fleetWindowName`](lean/Spec/Layout.lean)
- Column admission — [`Layout.canAdmit`](lean/Spec/Layout.lean)
- Slot and window selection — [`Layout.chooseSlot`](lean/Spec/Layout.lean)
- Agreement with the admission predicate — [`Layout.canAdmit_iff`](lean/Spec/Layout.lean)
- Arithmetic equivalence — [`Layout.admission`](lean/Spec/Layout.lean)
- Admission to an empty overflow column — [`Layout.firstOverflow`](lean/Spec/Layout.lean)
- Rejection at the pane limit — [`Layout.fullColumn`](lean/Spec/Layout.lean)

#### Capture windowing

- Strip CSI — [`Multiplexer.stripCsi`](lean/Spec/Multiplexer.lean)
- Capture args — [`Multiplexer.captureArgs`](lean/Spec/Multiplexer.lean)
- Capture window — [`Multiplexer.captureWindow`](lean/Spec/Multiplexer.lean)

#### Backend operations

- Ordered compact herdr result formatting — [`Multiplexer.Reply.compact`](lean/Spec/Multiplexer/Reply.lean)
- Compact JSON number rendering — [`Multiplexer.Reply.shortestNumber`](lean/Spec/Multiplexer/Reply.lean)
- Shortest round-tripping binary64 text — [`Multiplexer.Reply.shortestFloat`](lean/Spec/Multiplexer/Reply.lean)
- Physical cwd — [`Multiplexer.physicalCwd`](lean/Spec/Multiplexer.lean)
- Quoted — [`Multiplexer.quoted`](lean/Spec/Multiplexer.lean)
- Pane context args — [`Multiplexer.paneContextArgs`](lean/Spec/Multiplexer.lean)
- Pane process args — [`Multiplexer.paneProcessArgs`](lean/Spec/Multiplexer.lean)
- tmux context — [`Multiplexer.tmuxContext`](lean/Spec/Multiplexer.lean)
- tmux pane PID — [`Multiplexer.tmuxPanePid`](lean/Spec/Multiplexer.lean)
- Window name args — [`Multiplexer.windowNameArgs`](lean/Spec/Multiplexer.lean)
- Rename window args — [`Multiplexer.renameWindowArgs`](lean/Spec/Multiplexer.lean)
- tmux window name — [`Multiplexer.tmuxWindowName`](lean/Spec/Multiplexer.lean)
- Confirm window — [`Multiplexer.confirmWindow`](lean/Spec/Multiplexer.lean)
- tmux window height — [`Multiplexer.tmuxWindowHeight`](lean/Spec/Multiplexer.lean)
- Height args — [`Multiplexer.heightArgs`](lean/Spec/Multiplexer.lean)
- First height — [`Multiplexer.firstHeight`](lean/Spec/Multiplexer.lean)
- tmux socket from env — [`Multiplexer.tmuxSocketFromEnv`](lean/Spec/Multiplexer.lean)
- tmux discovery argv — [`Multiplexer.tmuxDiscoveryArgv`](lean/Spec/Multiplexer.lean)
- tmux socket reply — [`Multiplexer.tmuxSocketReply`](lean/Spec/Multiplexer.lean)
- Shell command — [`Multiplexer.shellCommand`](lean/Spec/Multiplexer.lean)
- Key target args — [`Multiplexer.keyTargetArgs`](lean/Spec/Multiplexer.lean)
- Check tmux key target — [`Multiplexer.checkTmuxKeyTarget`](lean/Spec/Multiplexer.lean)
- Check key ack — [`Multiplexer.checkKeyAck`](lean/Spec/Multiplexer.lean)
- Close args — [`Multiplexer.closeArgs`](lean/Spec/Multiplexer.lean)
- tmux pane gone — [`Multiplexer.tmuxPaneGone`](lean/Spec/Multiplexer.lean)
- tmux create args — [`Multiplexer.tmuxCreateArgs`](lean/Spec/Multiplexer.lean)
- tmux created — [`Multiplexer.tmuxCreated`](lean/Spec/Multiplexer.lean)
- Pane name — [`Multiplexer.paneName`](lean/Spec/Multiplexer.lean)
- Name pane args — [`Multiplexer.namePaneArgs`](lean/Spec/Multiplexer.lean)
- tmux list panes — [`Multiplexer.tmuxListPanes`](lean/Spec/Multiplexer.lean)
- tmux equalize — [`Multiplexer.tmuxEqualize`](lean/Spec/Multiplexer.lean)
- Creation error — [`Multiplexer.creationError`](lean/Spec/Multiplexer.lean)
- Owned run error — [`Multiplexer.ownedRunError`](lean/Spec/Multiplexer.lean)
- Envelope — [`Multiplexer.Herdr.envelope`](lean/Spec/Multiplexer.lean)
- Error code — [`Multiplexer.Herdr.errorCode`](lean/Spec/Multiplexer.lean)
- Pane context — [`Multiplexer.Herdr.paneContext`](lean/Spec/Multiplexer.lean)
- Pane PID — [`Multiplexer.Herdr.panePid`](lean/Spec/Multiplexer.lean)
- Window name — [`Multiplexer.Herdr.windowName`](lean/Spec/Multiplexer.lean)
- Window height — [`Multiplexer.Herdr.windowHeight`](lean/Spec/Multiplexer.lean)
- Key target — [`Multiplexer.Herdr.keyTarget`](lean/Spec/Multiplexer.lean)
- Session name — [`Multiplexer.Herdr.sessionName`](lean/Spec/Multiplexer.lean)
- Create plan — [`Multiplexer.Herdr.createPlan`](lean/Spec/Multiplexer.lean)
- Created — [`Multiplexer.Herdr.created`](lean/Spec/Multiplexer.lean)
- Temporary tab — [`Multiplexer.Herdr.temporaryTab`](lean/Spec/Multiplexer.lean)
- Surviving pane — [`Multiplexer.Herdr.survivingPane`](lean/Spec/Multiplexer.lean)
- Multiplexer request and response correlation — [`Multiplexer.runOperation`](lean/Spec/Multiplexer.lean)
- Read pane context — [`Multiplexer.readPaneContext`](lean/Spec/Multiplexer.lean)
- Read pane PID — [`Multiplexer.readPanePid`](lean/Spec/Multiplexer.lean)
- Read height — [`Multiplexer.readHeight`](lean/Spec/Multiplexer.lean)
- Observe naming — [`Multiplexer.observeNaming`](lean/Spec/Multiplexer.lean)
- Rename and confirm — [`Multiplexer.renameAndConfirm`](lean/Spec/Multiplexer.lean)
- Close pane — [`Multiplexer.closePane`](lean/Spec/Multiplexer.lean)
- Restore window — [`Multiplexer.restoreWindow`](lean/Spec/Multiplexer.lean)
- Close and restore — [`Multiplexer.closeAndRestore`](lean/Spec/Multiplexer.lean)
- Ordered herdr JSON with repeated fields — [`Multiplexer.Reply.parse`](lean/Spec/Multiplexer/Reply.lean)
- Signed integer field validation — [`Multiplexer.Reply.Value.int64`](lean/Spec/Multiplexer/Reply.lean)
- Binary64 geometry field decoding — [`Multiplexer.Reply.Value.float`](lean/Spec/Multiplexer/Reply.lean)

#### Member pane creation

- Spawn pane — [`Multiplexer.spawnPane`](lean/Spec/Multiplexer.lean)

#### herdr re-parenting

- First move — [`Multiplexer.Herdr.firstMove`](lean/Spec/Multiplexer.lean)
- Next moves — [`Multiplexer.Herdr.nextMoves`](lean/Spec/Multiplexer.lean)
- Moved — [`Multiplexer.Herdr.moved`](lean/Spec/Multiplexer.lean)

#### herdr column equalization

- Column resize requests — [`Multiplexer.Herdr.equalize`](lean/Spec/Multiplexer.lean)
- Delete-time tab restoration — [`Multiplexer.Herdr.restore`](lean/Spec/Multiplexer.lean)

### 6.6 Receiving and pane input

- Inbox recipient selection — [`Agent.inboxRecipient`](lean/Spec/Agent.lean)

### 6.7 Coding-agent backends

#### Registry resolution

- Exact backend token lookup — [`Backend.resolve`](lean/Spec/Backend.lean)
- Stored backend validation — [`Backend.stored`](lean/Spec/Backend.lean)
- Director argv — [`Backend.directorArgv`](lean/Spec/Backend.lean)

#### Role requirements

##### PTY delivery requirement

- Director identity and PTY eligibility — [`Backend.directorPTYEligible`](lean/Spec/Backend.lean)
- Semantic version precedence — [`Backend.Version.precedence`](lean/Spec/Backend.lean)
- Supports director version — [`Backend.supportsDirectorVersion`](lean/Spec/Backend.lean)

##### Goal requirement

The [Director eligibility decision](#role-eligibility) uses the backend’s goal mechanism. See also [Director extensions](#director-extensions).

#### Role eligibility

- Director goal and PTY eligibility — [`Backend.directorEligible`](lean/Spec/Backend.lean)
- Member PTY and approval eligibility — [`Backend.memberEligible`](lean/Spec/Backend.lean)

#### Shared-server signatures

- Shared server — [`Backend.sharedServer`](lean/Spec/Backend.lean)

#### Contract error strings

- Available — [`Backend.available`](lean/Spec/Backend.lean)

#### Per-backend spawn argv (exact, token-by-token)

- Launch argv — [`Backend.launchArgv`](lean/Spec/Backend.lean)

#### Model selection

- Model validation — [`Backend.validateModel`](lean/Spec/Backend.lean)

#### Reasoning effort

- Effort arguments — [`Backend.effortTokens`](lean/Spec/Backend.lean)

#### Backend capabilities

The [terminal registry](#launch-policy-and-capability-registry) and [role checks](#role-eligibility) describe native support.

#### Claude permission posture

- Effective command decision from observed native rules — [`Backend.claudeCommand`](lean/Spec/Backend.lean)

#### Codex sandbox and configuration

- Codex approval policy decision — [`Backend.codexCommand`](lean/Spec/Backend.lean)

#### codex rules file

- Strictest matching token-prefix rule — [`Backend.matchingRule`](lean/Spec/Backend.lean)

#### opencode preset

- OpenCode shell preset decision — [`Backend.opencodeShell`](lean/Spec/Backend.lean)

#### Director extensions

- OpenCode launch and plugin registration — [`Extension.registration`](lean/Spec/Extension.lean)
- Authorized operations, storage and events — [`Extension.step`](lean/Spec/Extension.lean)
- Goal status JSON — [`Extension.goalJson`](lean/Spec/Extension.lean)
- Native instruction entry — [`Extension.instruction`](lean/Spec/Extension.lean)
- Context tail and generation filtering — [`Extension.filterContext`](lean/Spec/Extension.lean)

### 6.8 Configuration

- UTF-8 environment values — [`Config.readVariable`](lean/Spec/Config.lean)
- Backend config and skills directories — [`Config.resolveBackend`](lean/Spec/Config.lean)
- Selected backend override during member launch — [`Config.memberEnvironment`](lean/Spec/Config.lean)
- Explicit or versioned default database selection — [`Config.selectDatabase`](lean/Spec/Config.lean)
- Literal database URL suffix — [`Config.databasePath`](lean/Spec/Config.lean)
- Plain filenames at the SQLite boundary — [`Config.sqliteFilename`](lean/Spec/Config.lean)
- Versioned default path for identity comparison — [`Config.defaultPath`](lean/Spec/Config.lean)
- Database value in the spawn prompt — [`Config.spawnDatabase`](lean/Spec/Config.lean)
- Database arguments in Director actions — [`Config.actionDatabase`](lean/Spec/Config.lean)
- Explicit database selection proof — [`Config.explicit_database_skips_home`](lean/Spec/Config.lean)

### 6.9 Member PTY runtime

The runner connects a child PTY, its outer terminal and durable state. Screen snapshots describe the observed editor. Request identities connect host outcomes to the operation that issued each request.

#### Launch policy and capability registry

- Choices — [`Backend.choices`](lean/Spec/Backend.lean)
- Launch intent and native permission argv — [`Backend.policy`](lean/Spec/Backend.lean)

##### Native executable resolution

- Resolve executable — [`Backend.resolveExecutable`](lean/Spec/Backend.lean)

##### Native version probe

- Version probe from raw subprocess observations — [`Multiplexer.probeProcess`](lean/Spec/Multiplexer.lean)
- Parse version — [`Backend.parseVersion`](lean/Spec/Backend.lean)
- Probe argv — [`Backend.probeArgv`](lean/Spec/Backend.lean)
- Probe budget — [`Backend.probeBudget`](lean/Spec/Backend.lean)
- Native version observation and warning — [`Backend.interpretProbe`](lean/Spec/Backend.lean)
- Capture version syntax — [`Evidence.Screens.canonicalVersion`](lean/Spec/Screens/Raw.lean)

##### Backend terminal behavior

- Backend names — [`Detector.Backend.all`](lean/Spec/Detector/Registry.lean)
- Backend selection — [`Detector.Backend.parse`](lean/Spec/Detector/Registry.lean)
- Backend rules — [`Detector.rules`](lean/Spec/Detector/Registry.lean)
- Interaction regions — [`Detector.interactionMatches`](lean/Spec/Detector/Interactions.lean)

###### Whole-editor inspection

- Native editor location — [`Detector.inspectEditor`](lean/Spec/Detector/Editor.lean)
- Bare editor certification — [`Detector.bareCertified`](lean/Spec/Detector/Editor.lean)
- Native suggestion styling — [`Detector.editorSuggestion`](lean/Spec/Detector/Editor.lean)
- Styled trailing editor spaces — [`Detector.distinctTrailingSpaces`](lean/Spec/Detector/Editor.lean)
- Hidden Claude block cursor — [`Detector.Screen.claudeBlockCursor`](lean/Spec/Detector/Screen.lean)
- Inspection from an attached PTY snapshot — [`Runner.Editor.inspect`](lean/Spec/Runner/Editor.lean)
- Verified chat for forwarding manual submission — [`Runner.Editor.Inspection.verifiedChat`](lean/Spec/Runner/Editor.lean)

###### Composer-text extraction

- Raw composer text region — [`Detector.rawTextEditor`](lean/Spec/Detector/Editor.lean)
- Composer text segments — [`Detector.extract`](lean/Spec/Detector/Text.lean)
- Staged literal comparison — [`Detector.compareLiteral`](lean/Spec/Detector/Text.lean)
- Ordinary staged literal rendering — [`Runner.Editor.renderLiteral`](lean/Spec/Runner/Editor.lean)
- Staged and retained editor comparison — [`Runner.Editor.Inspection.compare`](lean/Spec/Runner/Editor.lean)
- Staged comparison with a pinned visibility requirement — [`Runner.Editor.Inspection.compareWithVisibility`](lean/Spec/Runner/Editor.lean)

###### Composer geometry and fit

- Measured backend geometry — [`Detector.geometry`](lean/Spec/Detector/Registry.lean)
- Text columns — [`Detector.Geometry.textColumns`](lean/Spec/Detector/Registry.lean)
- Visible rows — [`Detector.Geometry.visibleRows`](lean/Spec/Detector/Registry.lean)
- Required text rows — [`Detector.requiredRows`](lean/Spec/Detector/Text.lean)
- Explicit input fit — [`Detector.explicitFit`](lean/Spec/Detector/Submission.lean)
- Notification fit — [`Detector.notificationFit`](lean/Spec/Detector/Submission.lean)
- Recipient-specific notification fit — [`Detector.notificationFitFor`](lean/Spec/Detector/Submission.lean)
- Ordinary explicit input admission — [`Runner.Editor.Inspection.ordinaryEligible`](lean/Spec/Runner/Editor.lean)
- Ordinary geometry, framing and payload limits — [`Runner.Editor.Inspection.fitsOrdinary`](lean/Spec/Runner/Editor.lean)

##### Detection algorithm

- Typed detector classification from a raw terminal snapshot — [`Detector.inspectFrame`](lean/Spec/Detector.lean)
- Shared episode replay from a raw terminal snapshot — [`Detector.observeFrame`](lean/Spec/Detector.lean)
- Candidate and verified-clear observation deadlines — [`Detector.recheckDue`](lean/Spec/Detector.lean)
- Visible active episode and measured rule identity — [`Detector.measuredInteraction`](lean/Spec/Detector.lean)

- Raw rule regions — [`Detector.rawMatchRegions`](lean/Spec/Detector/Editor.lean)
- Raw empty regions — [`Detector.rawEmptyMatches`](lean/Spec/Detector/Editor.lean)
- Rule selection and conflicts — [`Detector.selectRaw`](lean/Spec/Detector.lean)
- Semantic interaction identity — [`Detector.fingerprint`](lean/Spec/Detector.lean)
- Live screen adapter — [`Detector.Screen.fromSnapshot`](lean/Spec/Detector/Screen.lean)
- Logical line boundaries — [`Detector.Screen.logicalLines`](lean/Spec/Detector/Screen.lean)

##### Fixture replay and expected observation

- Byte replay of a fixture — [`Detector.Screen.decode`](lean/Spec/Detector/Screen.lean)
- Replay observation projection — [`Detector.observe`](lean/Spec/Detector.lean)
- Reconstructed screen observation — [`Detector.observeScreen`](lean/Spec/Detector.lean)
- Required citation subjects — [`Detector.citationSubjects`](lean/Spec/Detector/Registry.lean)
- Admissible citation subjects — [`Detector.admissibleCitation`](lean/Spec/Detector/Registry.lean)
- Independent observation comparison — [`Evidence.Screens.compareObservation`](lean/Spec/Screens/Replay.lean)

##### Diff sidebar clipping

- Aligned diff panel clipping — [`Detector.Screen.clippedLines`](lean/Spec/Detector/Screen.lean)

##### Executable native plans

- Backend rule and semantic action resolution — [`Permission.Detection.registeredPlan`](lean/Spec/Permission/Detection.lean)
- Exact registered plan validation — [`Permission.Detection.validatePlan`](lean/Spec/Permission/Detection.lean)
- Request-bound answer plans — [`Detector.answerPlans`](lean/Spec/Detector/Registry.lean)
- Applicable native answers — [`Detector.answerMatches`](lean/Spec/Detector.lean)
- Answer choice identifiers — [`Detector.validChoiceId`](lean/Spec/Detector/Registry.lean)
- Answer stage bounds — [`Detector.validAnswerPlan`](lean/Spec/Detector/Registry.lean)
- Focus and continuation gates — [`Detector.stageGateMatches`](lean/Spec/Detector.lean)
- Measured submission plans — [`Detector.submissionPlan`](lean/Spec/Detector/Registry.lean)
- Literal and submit stages — [`Detector.selectStages`](lean/Spec/Detector/Submission.lean)

##### Measured submission plans and settle intervals

- Composed interruption inputs and expected observations — [`Runner.InterruptedPaste.scenarioCase`](lean/Spec/Runner/Interrupted.lean)
- Shared reachable-input prefix — [`Runner.InterruptedPaste.common_prefix`](lean/Spec/Runner/Interrupted.lean)
- Witness start reachability — [`Runner.InterruptedPaste.start_reachable`](lean/Spec/Runner/Interrupted.lean)
- Acceptance of a checked trace — [`Runner.InterruptedPaste.checked_accepts`](lean/Spec/Runner/Interrupted.lean)
- Certified executable witnesses — [`Runner.InterruptedPaste.certifiedCase`](lean/Spec/Runner/Interrupted.lean)
- Interrupted-paste replay checks — [`Runner.InterruptedPaste.checkExamples`](lean/Spec/Runner/Interrupted.lean)
- Existence of the observed successor — [`Runner.InterruptedPaste.checked_successor`](lean/Spec/Runner/Interrupted.lean)
- Effects of every successor — [`Runner.InterruptedPaste.checked_all_successors`](lean/Spec/Runner/Interrupted.lean)
- Submit suppression on every interrupted trace — [`Runner.InterruptedPaste.checked_no_submit`](lean/Spec/Runner/Interrupted.lean)
- Verified prompt and exec submit-key bound — [`Runner.VerifiedSubmit.checked_no_second_enter`](lean/Spec/Runner/Submission.lean)
- Runner attempt deadline — [`Runner.attemptDeadline`](lean/Spec/Runner/Timing.lean)
- Literal cutoff — [`Runner.literalCutoff`](lean/Spec/Runner/Timing.lean)
- Submit margin — [`Runner.submitHasMargin`](lean/Spec/Runner/Timing.lean)
- Verified submit request — [`Runner.submitRequest`](lean/Spec/Runner/Ordinary.lean)
- Verification cutoff — [`Runner.verificationCutoff`](lean/Spec/Runner/Timing.lean)
- Fresh compositor evidence after submission — [`Runner.verifySubmit`](lean/Spec/Runner/Timing.lean)
- Backend-specific literal settle — [`Detector.literalSettleMs`](lean/Spec/Detector/Registry.lean)
- Minimum attempt budget — [`Detector.minimumAttemptMs`](lean/Spec/Detector/Registry.lean)
- Submit authority and phase budget — [`Detector.maySubmit`](lean/Spec/Detector/Submission.lean)
- Submit authority at the reserve — [`Detector.submit_at_reserve`](lean/Spec/Detector/Submission.lean)
- Exhausted submit budget — [`Detector.submit_below_reserve`](lean/Spec/Detector/Submission.lean)
- Literal stop cutoff — [`Detector.literalCutoff`](lean/Spec/Detector/Submission.lean)
- Open paste cleanup — [`Detector.needsPasteClose`](lean/Spec/Detector/Submission.lean)
- Submit margin at the boundary — [`Runner.submit_margin_boundary`](lean/Spec/Runner/Timing.lean)
- Verification cutoff outcome — [`Runner.verify_at_cutoff`](lean/Spec/Runner/Timing.lean)
- Submit write authorization at the deadline — [`Runner.submit_at_deadline`](lean/Spec/Runner/Ordinary.lean)

###### Submission proof

- Measured editor replacement and retained literal check — [`Runner.Editor.Inspection.measuredReplacement`](lean/Spec/Runner/Editor.lean)
- Verification by a new interaction after submission — [`Runner.InputService.verifyMeasuredInteraction`](lean/Spec/Runner/InputService.lean)

- Composed raw submit and receipt witness — [`Runner.VerifiedSubmit.scenarioCase`](lean/Spec/Runner/Submission.lean)
- Prompt and exec boundary case matrix — [`Runner.VerifiedSubmit.caseMatrix`](lean/Spec/Runner/Submission.lean)
- Executable boundary checker — [`Runner.VerifiedSubmit.checkCases`](lean/Spec/Runner/Submission.lean)
- Reachable runner creation — [`Runner.VerifiedSubmit.start_reachable`](lean/Spec/Runner/Submission.lean)
- Accepted witnesses at the runner entry point — [`Runner.VerifiedSubmit.checked_accepts`](lean/Spec/Runner/Submission.lean)
- Existence of a checked successor — [`Runner.VerifiedSubmit.checked_has_successor`](lean/Spec/Runner/Submission.lean)
- Reachability of a checked successor — [`Runner.VerifiedSubmit.checked_reachable`](lean/Spec/Runner/Submission.lean)
- Exact observation of every permitted successor — [`Runner.VerifiedSubmit.checked_all_successors`](lean/Spec/Runner/Submission.lean)
- Independent witness Enter count — [`Runner.VerifiedSubmit.expected_single_enter`](lean/Spec/Runner/Submission.lean)
- Exact 2,250 ms locked submit reserve — [`Runner.VerifiedSubmit.complete_margin`](lean/Spec/Runner/Submission.lean)
- 49 ms and 50 ms clearance and retention outcomes — [`Runner.VerifiedSubmit.bare_corroboration`](lean/Spec/Runner/Submission.lean)
- Evaluation at cutoff after earlier acquisition — [`Runner.VerifiedSubmit.acquired_before_cutoff`](lean/Spec/Runner/Submission.lean)
- Fresh observation and clearance — [`Detector.verifySubmission`](lean/Spec/Detector/Submission.lean)

#### Runner boundary and creation transaction

- Entry checks for creation, attachment and recovery — [`Runtime.initial`](lean/Spec/Runtime.lean)
- Composed runtime lifecycle transition — [`Runtime.step`](lean/Spec/Runtime.lean)
- Canonical database identity bytes — [`Lifecycle.databaseIdentityPreimage`](lean/Spec/Lifecycle.lean)
- Database namespace from its file identity — [`Lifecycle.databaseNamespace`](lean/Spec/Lifecycle.lean)
- Private namespace, run, descriptor, lock and endpoint paths — [`Lifecycle.runtimePaths`](lean/Spec/Lifecycle.lean)
- Concurrent manifest identity check — [`Lifecycle.validateManifest`](lean/Spec/Lifecycle.lean)
- Platform socket pathname limit — [`Lifecycle.validateSocketPath`](lean/Spec/Lifecycle.lean)
- Exact internal runner arguments — [`Lifecycle.runnerArgv`](lean/Spec/Lifecycle.lean)
- Launch and recovery descriptor identity — [`Lifecycle.validateDescriptorEpoch`](lean/Spec/Lifecycle.lean)
- Revalidation before descriptor unlink — [`Lifecycle.validateDescriptorUnlink`](lean/Spec/Lifecycle.lean)
- Endpoint retries before a possible prepare write — [`Lifecycle.prepareAction`](lean/Spec/Lifecycle.lean)
- Absolute creation deadline — [`Lifecycle.creationDeadline`](lean/Spec/Lifecycle.lean)
- Ordered creator and runner handshake — [`Lifecycle.advanceCreation`](lean/Spec/Lifecycle.lean)
- Compensation for owned creation effects — [`Lifecycle.creationCompensation`](lean/Spec/Lifecycle.lean)
- Proof that Start follows concrete placement — [`Lifecycle.startRequiresPublishedPlacement`](lean/Spec/Lifecycle.lean)
- Creator-to-runner ownership transfer — [`Lifecycle.transferCreator`](lean/Spec/Lifecycle.lean)
- Hidden runner CLI descriptor and handshake — [`Cli.Control.runMember`](lean/Spec/Cli/Control.lean)

#### Terminal transport and lifecycle

- Chronological message and write logs — [`Runner.Frame.LogExtends`](lean/Spec/Runner/Frame.lean)
- Transport log extension — [`Runner.Frame.prepareTransport_logs`](lean/Spec/Runner/Frame.lean)
- Inbox preparation log extension — [`Runner.Frame.prepareInbox_logs`](lean/Spec/Runner/Frame.lean)
- Shutdown log extension — [`Runner.Frame.shutdown_logs`](lean/Spec/Runner/Frame.lean)
- Durable runtime observations — [`Runtime.visible`](lean/Spec/Runtime.lean)
- Ordered effects and terminal completion — [`Runtime.runObservation`](lean/Spec/Runtime.lean)
- Reachable runtime history — [`Runtime.Reachable`](lean/Spec/Runtime.lean)
- Composed runtime conformance — [`Runtime.Accepts`](lean/Spec/Runtime.lean)
- Proof that effect omissions change conformance — [`Runtime.rejectsChangedEffects`](lean/Spec/Runtime.lean)
- Proof that a completed runtime trace has no next turn — [`Runtime.noTurnsAfterCompletion`](lean/Spec/Runtime.lean)
- Runner invocation and role — [`Runner.Scenario`](lean/Spec/Runner/Types.lean)
- Runner state — [`Runner.State`](lean/Spec/Runner.lean)
- Initial terminal and service state — [`Runner.create`](lean/Spec/Runner.lean)
- Verified owner replacement — [`Runner.canReopen`](lean/Spec/Runner.lean)
- FIFO forwarding of outer terminal reads — [`Lifecycle.transportTick`](lean/Spec/Lifecycle.lean)
- Absolute child, display and event shutdown bounds — [`Lifecycle.shutdownDeadlines`](lean/Spec/Lifecycle.lean)
- Native exit and cleanup status — [`Lifecycle.runnerExitStatus`](lean/Spec/Lifecycle.lean)
- Fresh matching ownership and input health — [`Lifecycle.inputHealth`](lean/Spec/Lifecycle.lean)
- Process exit evidence including zombies — [`Lifecycle.verifiedTerminated`](lean/Spec/Lifecycle.lean)
- Verified descendant signal permission — [`Lifecycle.maySignal`](lean/Spec/Lifecycle.lean)

##### Screen model facts

- Model dimensions and initialization — [`Terminal.initial`](lean/Spec/Terminal.lean)
- PTY byte reads and ordered observations — [`Terminal.feed`](lean/Spec/Terminal.lean)
- Snapshot contents, modes, cursor and sequence — [`Terminal.snapshot`](lean/Spec/Terminal.lean)
- Valid cell coordinates — [`Terminal.validCell`](lean/Spec/Terminal.lean)
- Cell text and attributes — [`Terminal.cell`](lean/Spec/Terminal.lean)
- Coordinate bounds equivalence — [`Terminal.validCell_iff`](lean/Spec/Terminal.lean)
- Pending-wrap position lies outside the cell grid — [`Terminal.cell_at_pending_wrap`](lean/Spec/Terminal.lean)

##### Terminal emulation

- Final screen after a complete read — [`Terminal.feedFinal`](lean/Spec/Terminal.lean)
- Agreement with the observing feed — [`Terminal.feedFinal_eq`](lean/Spec/Terminal.lean)
- Unicode scalar widths — [`Terminal.scalarWidth`](lean/Spec/Terminal.lean)
- Pending wrap before printing — [`Terminal.pendingWrap`](lean/Spec/Terminal.lean)
- Positive-width printing at the pending-wrap position — [`Terminal.pendingWrap_at_last_column`](lean/Spec/Terminal.lean)
- Printing within the remaining columns — [`Terminal.no_wrap_when_glyph_fits`](lean/Spec/Terminal.lean)
- Model resize and sequence advance — [`Terminal.resize`](lean/Spec/Terminal.lean)

##### Line text

- Row rendering — [`Terminal.rowText`](lean/Spec/Terminal.lean)
- Row wrap query — [`Terminal.rowWrapped`](lean/Spec/Terminal.lean)
- Logical lines across wrapped rows — [`Terminal.logicalLines`](lean/Spec/Terminal.lean)

##### Terminal reply classification

- Raw reads, classification and paste delimiters — [`OuterInput.step`](lean/Spec/OuterInput.lean)
- Pending reply prefix — [`OuterInput.hasPendingPrefix`](lean/Spec/OuterInput.lean)
- Prefix expiration interval — [`OuterInput.prefixTimeoutMs`](lean/Spec/OuterInput.lean)
- Pending drain reason — [`OuterInput.pendingBlocker`](lean/Spec/OuterInput.lean)
- Outer-input proof validation — [`OuterInput.validateQuiescence`](lean/Spec/OuterInput.lean)
- Byte forwarding and submit evidence — [`OuterInput.forward`](lean/Spec/OuterInput.lean)
- Manual input and redraw barrier — [`OuterInput.manualPending`](lean/Spec/OuterInput.lean)
- Profile submit key — [`OuterInput.configureSubmit`](lean/Spec/OuterInput.lean)
- Consumer generation bindings — [`OuterInput.generationsMatch`](lean/Spec/OuterInput.lean)
- Generation bindings at write boundaries — [`OuterInput.writeGenerationsMatch`](lean/Spec/OuterInput.lean)

#### Classification and episode identity

- Episode stability and replacement — [`Detector.observeEpisode`](lean/Spec/Detector.lean)
- Episode closure on process or monitor loss — [`Detector.closeEpisode`](lean/Spec/Detector.lean)

##### Continuation screens

- Equivalent opening and live request rules — [`Permission.openingMatches`](lean/Spec/Permission.lean)
- Focus and continuation stage authorization — [`Permission.service`](lean/Spec/Permission.lean)
- Matching and mismatched focus observations — [`Permission.pairedFocusGate`](lean/Spec/Permission.lean)

#### Persistence, notification and read interfaces

- Linux start identity from process stat and boot ID — [`Lifecycle.linuxProcessIdentity`](lean/Spec/Lifecycle.lean)
- macOS start identity from kernel start time — [`Lifecycle.macProcessIdentity`](lean/Spec/Lifecycle.lean)
- Canonical evidence digest preimage — [`Events.evidencePreimage`](lean/Spec/Events.lean)
- Evidence identity and digest verification — [`Events.validateEvidence`](lean/Spec/Events.lean)
- Raw evidence field decoding — [`Events.decodeEvidence`](lean/Spec/Events.lean)
- RFC 3339 timestamp validation — [`Events.validTimestamp`](lean/Spec/Events.lean)
- Run identity and typed transition validation — [`Events.validateTransition`](lean/Spec/Events.lean)
- Exact inspection actions and database arguments — [`Events.directorAction`](lean/Spec/Events.lean)
- Archive cause from historical broker membership — [`Events.historicalArchive`](lean/Spec/Events.lean)
- Exact ordered event JSON — [`Events.eventPayload`](lean/Spec/Events.lean)
- Event replay from current associated rows — [`Events.validateRead`](lean/Spec/Events.lean)
- Atomic event, interaction and inbox persistence — [`Events.persist`](lean/Spec/Events.lean)
- Same-sequence failure replacement — [`Events.rejection`](lean/Spec/Events.lean)
- Lifecycle metadata and digest — [`Events.lifecycleEvidence`](lean/Spec/Events.lean)

##### Input delivery result event

- Ordinary receipts eligible for result publication — [`Events.resultDue`](lean/Spec/Events.lean)
- First result projection for recovery — [`Events.unpublishedResults`](lean/Spec/Events.lean)

##### Input delivery stalled event

- Head and blocker wait tracking — [`Events.stepStallWait`](lean/Spec/Events.lean)
- Three-minute stall boundary — [`Events.stalledAt`](lean/Spec/Events.lean)

#### Storage pressure and durability boundary

- Existing durable outcome precedence — [`Lifecycle.terminalOutcome`](lean/Spec/Lifecycle.lean)
- Bounded recovery pass — [`Lifecycle.recoveryDeadline`](lean/Spec/Lifecycle.lean)
- Settled, held and exclusive recovery paths — [`Lifecycle.recoveryAction`](lean/Spec/Lifecycle.lean)
- Epoch handoff under matching ownership — [`Lifecycle.takeover`](lean/Spec/Lifecycle.lean)
- Proof that missing path alone grants no takeover — [`Lifecycle.missingLockPreservesUnverifiedOwner`](lean/Spec/Lifecycle.lean)
- Storage retry cause classification — [`Events.WriteFailure.transient`](lean/Spec/Events.lean)
- Bounded retry backoff — [`Events.backoffMs`](lean/Spec/Events.lean)
- Writer step and shutdown intersection — [`Events.writeDeadline`](lean/Spec/Events.lean)
- Writer gap and fence input hold — [`Events.writeHoldsInput`](lean/Spec/Events.lean)
- Bounded observation admission — [`Events.enqueue`](lean/Spec/Events.lean)
- Storage commit, retry, rejection and fence — [`Events.writeEffect`](lean/Spec/Events.lean)
- Retry scheduling and explicit observation gap — [`Events.writeRetry`](lean/Spec/Events.lean)
- Failure diagnostic and unsaved count after fencing — [`Events.fenceWriter`](lean/Spec/Events.lean)
- Ordered persistence and replacement under storage responses — [`Events.serviceWriter`](lean/Spec/Events.lean)
- Sanitized UTF-8 diagnostic bytes — [`Events.diagnosticText`](lean/Spec/Events.lean)
- Bounded diagnostic merge and eviction — [`Events.bufferDiagnostic`](lean/Spec/Events.lean)
- Flush outcomes and retry timing — [`Events.flushDiagnostics`](lean/Spec/Events.lean)
- Diagnostic write deadline — [`Events.diagnosticFlushDeadline`](lean/Spec/Events.lean)
- Diagnostic stderr projection — [`Events.diagnosticStderr`](lean/Spec/Events.lean)
- Durable diagnostic upsert and retention — [`Events.persistDiagnostics`](lean/Spec/Events.lean)
- Zero-byte settlement of lost queued input — [`Events.settleLostDeferred`](lean/Spec/Events.lean)
- Recovery closure, loss and result ordering — [`Events.planRecovery`](lean/Spec/Events.lean)
- Atomic recovery of a missing runtime path — [`Events.databaseOnlyRecovery`](lean/Spec/Events.lean)
- Proof that a permanent replacement failure fences — [`Events.permanentReplacementFences`](lean/Spec/Events.lean)
- Proof that a writer step respects shutdown — [`Events.writeDoesNotExtendShutdown`](lean/Spec/Events.lean)

#### Input arbitration and the original native answer

- Input at reopen — [`Runner.Frame.reopen_input`](lean/Spec/Runner/Frame.lean)
- Input at shutdown — [`Runner.Frame.shutdown_input`](lean/Spec/Runner/Frame.lean)
- Input before inbox service — [`Runner.Frame.prepareTransport_input`](lean/Spec/Runner/Frame.lean)
- Input across inbox preparation — [`Runner.Frame.prepareInbox_input`](lean/Spec/Runner/Frame.lean)
- Ordinary service log extension — [`Runner.Frame.serviceOrdinary_logs`](lean/Spec/Runner/Frame.lean)
- Message state across ordinary service — [`Runner.Frame.serviceOrdinary_message_fields`](lean/Spec/Runner/Frame.lean)
- Ordinary service factor — [`Runner.Frame.serviceOrdinary_factor`](lean/Spec/Runner/Frame.lean)
- Ordinary PTY request projection — [`Runner.Frame.ordinaryRequests`](lean/Spec/Runner/Frame.lean)
- Ordinary PTY record projection — [`Runner.Frame.ordinaryWrites`](lean/Spec/Runner/Frame.lean)
- Service request and record agreement — [`Runner.Frame.service_write_projection`](lean/Spec/Runner/Frame.lean)
- Ordinary write suffix — [`Runner.Frame.serviceOrdinary_ordinary_suffix`](lean/Spec/Runner/Frame.lean)

##### Input control frames and deadlines

- Four-byte prefix and body-size validation — [`ControlFrame.splitFrame`](lean/Spec/ControlFrame.lean)
- Outbound UTF-8 control framing — [`ControlFrame.encodeFrame`](lean/Spec/ControlFrame.lean)
- Input and lifecycle request decoding — [`ControlFrame.decodeRequest`](lean/Spec/ControlFrame.lean)
- Request-correlated input and lifecycle replies — [`ControlFrame.decodeReply`](lean/Spec/ControlFrame.lean)
- Shutdown completion independent of diagnostic count — [`ControlFrame.CleanupState`](lean/Spec/ControlFrame.lean)
- Native exit, cleanup state and diagnostics — [`ControlFrame.ShutdownOutcome`](lean/Spec/ControlFrame.lean)
- Ordered shutdown fields and native exit validation — [`ControlFrame.decodeShutdownOutcome`](lean/Spec/ControlFrame.lean)
- Sender monotonic expiration — [`ControlFrame.captureExpiration`](lean/Spec/ControlFrame.lean)
- Receiver admission deadline — [`ControlFrame.receiveDeadline`](lean/Spec/ControlFrame.lean)
- Owner identity, monotonic sample order and the receiver’s service interval — [`ControlFrame.admitConversation`](lean/Spec/ControlFrame.lean)
- Executable control exchange validation — [`ControlFrame.verifyConversation`](lean/Spec/ControlFrame.lean)
- Client read and write progress, deadlines and disconnects — [`Runtime.ControlSocket.clientExchange`](lean/Spec/Runtime/ControlSocket.lean)
- Request admission and bounded reply buffering — [`Runtime.ControlSocket.serverStep`](lean/Spec/Runtime/ControlSocket.lean)
- Wire conversation and socket observations — [`ControlExchange.Exchange`](lean/Spec/ControlExchange.lean)
- Health sample tied to the runner and child — [`ControlExchange.Health`](lean/Spec/ControlExchange.lean)
- Shutdown owner, child and durable cleanup evidence — [`ControlExchange.Shutdown`](lean/Spec/ControlExchange.lean)
- Confirm the shutdown reply against the selected run and cleanup result — [`ControlExchange.checkShutdown`](lean/Spec/ControlExchange.lean)
- Evidence for the requested operation — [`ControlExchange.Service`](lean/Spec/ControlExchange.lean)
- Receiver deadline and decoded reply — [`ControlExchange.Result`](lean/Spec/ControlExchange.lean)
- Correlate partial socket transfers, service timing, recorded backend, operation identity and reply — [`ControlExchange.run`](lean/Spec/ControlExchange.lean)

##### Bounded input draining

- Replay with intermediate terminal observations — [`Drain.runObserved`](lean/Spec/Drain.lean)

- Turn entry checks — [`Runner.entryAdmissible`](lean/Spec/Runner.lean)
- One submission per available intake opportunity — [`Runner.intakeObserved`](lean/Spec/Runner.lean)
- Ordered outcomes for outstanding and newly issued requests — [`Runner.correlatedResponses`](lean/Spec/Runner.lean)
- Raw bounded drain evidence — [`Runner.DrainInput`](lean/Spec/Runner/Types.lean)
- Quiescent drain witness — [`Runner.DrainInput.quiescent`](lean/Spec/Runner/Types.lean)
- Per-stream transfer quota — [`Drain.quota`](lean/Spec/Drain.lean)
- Round limit — [`Drain.roundLimit`](lean/Spec/Drain.lean)
- Drain trace replay — [`Drain.run`](lean/Spec/Drain.lean)
- Transport invalidation — [`Drain.invalidate`](lean/Spec/Drain.lean)
- Single-use proof acquisition — [`Drain.take`](lean/Spec/Drain.lean)
- Live transport proof validation — [`Drain.validate`](lean/Spec/Drain.lean)
- Composer eligibility after physical quiescence — [`Drain.authorizeComposer`](lean/Spec/Drain.lean)
- Activity notification payload — [`Drain.activity`](lean/Spec/Drain.lean)
- Activity and transport error ordering — [`Drain.combineAuthority`](lean/Spec/Drain.lean)
- Service turn and host observations — [`Runner.Turn`](lean/Spec/Runner/Types.lean)
- Host request vocabulary — [`Runner.Request`](lean/Spec/Runner/Types.lean)
- Request occurrence identity — [`Runner.RequestId`](lean/Spec/Runner/Types.lean)
- Host replies and lost replies — [`Runner.Response`](lean/Spec/Runner/Types.lean)
- Host request allocation — [`Runner.request`](lean/Spec/Runner.lean)
- Turn validation — [`Runner.admissible`](lean/Spec/Runner.lean)
- Admissible turns — [`Runner.Admissible`](lean/Spec/Runner.lean)

##### Durable input receipts and settlement

- Live receipt query, reconciliation or retirement — [`Runner.ReceiptControl`](lean/Spec/Runner/Types.lean)
- Observed receipt, settlement, retirement or rejection — [`Runner.ReceiptControlResult`](lean/Spec/Runner/Types.lean)
- Per-receipt shutdown transition and trace — [`Runner.Housekeeping.ShutdownEdit`](lean/Spec/Runner/Housekeeping.lean)
- Read the durable source or destination before cancelling a pending handoff — [`Runner.Housekeeping.shutdownPending`](lean/Spec/Runner/Housekeeping.lean)
- Shutdown with a confirmed zero-byte outcome — [`Runner.Housekeeping.shutdownZeroByte`](lean/Spec/Runner/Housekeeping.lean)
- Retain a committed cancellation until the runner confirms the result — [`Runner.Housekeeping.shutdownZeroByteCommitted`](lean/Spec/Runner/Housekeeping.lean)
- Shutdown after a possibly effective input write — [`Runner.Housekeeping.shutdownPossible`](lean/Spec/Runner/Housekeeping.lean)

- Immutable request fields and persistent delivery metadata — [`Runner.ReceiptRequest`](lean/Spec/Runner/Types.lean)
- Reconciliation after owner, writer and attempt checks — [`Runner.InputService.settlementCheck`](lean/Spec/Runner/InputService.lean)
- Complete attempt budget before writing the first byte — [`Runner.Delivery.Program.minimumAttemptMs`](lean/Spec/Runner/Delivery.lean)

- Durable method, deferral, cancellation and stop fields — [`Runner.ReceiptMetadata`](lean/Spec/Runner/Types.lean)
- Operation key, bound identity, durable row and delivery metadata — [`Runner.Receipt`](lean/Spec/Runner/Types.lean)
- Project a runner receipt to the delivery report — [`Runner.Receipt.eventReceipt`](lean/Spec/Runner/Types.lean)

- No stored row for an unbound key — [`Runner.InputService.entry_absent`](lean/Spec/Runner/Entry.lean)
- Fresh receipt admission implies an absent key — [`Runner.InputService.preflight_new_absent`](lean/Spec/Runner/Entry.lean)
- Preservation of other keys on replacement — [`Runner.InputService.find_replace_other`](lean/Spec/Runner/Entry.lean)
- Lookup after replacing a bound entry — [`Runner.InputService.find_replace_present`](lean/Spec/Runner/Entry.lean)
- Preservation of other keys on insertion — [`Runner.InputService.find_append_other`](lean/Spec/Runner/Entry.lean)
- Lookup after first binding — [`Runner.InputService.find_append_absent`](lean/Spec/Runner/Entry.lean)
- Database, run and operation key — [`Runner.OperationKey`](lean/Spec/Runner/Types.lean)
- Canonical operation digest — [`Runner.payloadDigest`](lean/Spec/Runner/Ordinary.lean)
- Receipt admission and conflict — [`Runner.preflight`](lean/Spec/Runner/Ordinary.lean)
- Durable receipt binding — [`Runner.insertion`](lean/Spec/Runner/Ordinary.lean)
- Release of in-memory authority on teardown — [`Runner.InputService.retire`](lean/Spec/Runner/InputService.lean)
- Unchanged deferred source retried before expiry — [`Input.lostSourceBeforeExpiry`](lean/Spec/Input.lean)
- Unchanged deferred source settled at expiry — [`Input.lostSourceAtExpiry`](lean/Spec/Input.lean)
- Committed insertion with lost reply binds the key — [`Runner.lost_committed_insertion_binds`](lean/Spec/Runner/Ordinary.lean)
- Rolled-back insertion leaves the key unbound — [`Runner.rolled_back_insertion_unbound`](lean/Spec/Runner/Ordinary.lean)
- Receipt and write histories — [`Input.Trace`](lean/Spec/Input.lean)
- Zero-byte settlement after confirming a pending begin — [`Input.Step.cancelPendingBegin`](lean/Spec/Input.lean)
- Return an immediate reservation to ready after a verified zero-byte stop — [`Input.Step.releaseImmediate`](lean/Spec/Input.lean)
- Attempt bound per operation — [`Input.atMostOneAttempt`](lean/Spec/Input.lean)
- Settlement and future write authority — [`Input.settledContinuation`](lean/Spec/Input.lean)
- Lost confirmation of an immediate reservation — [`Input.lostImmediateAck`](lean/Spec/Input.lean)
- Deferred recovery before expiry — [`Input.lostBeginBeforeExpiry`](lean/Spec/Input.lean)
- Deferred recovery at expiry — [`Input.lostBeginAtExpiry`](lean/Spec/Input.lean)
- Retry after proven zero progress — [`Input.zeroByteRetry`](lean/Spec/Input.lean)
- Settlement after an interrupted write — [`Input.interruptedWrite`](lean/Spec/Input.lean)

##### Delivery method and interaction priority

The [submission plans](#measured-submission-plans-and-settle-intervals) and [message accounting](#message-accounting) entries follow delivery from admission to settlement.

- A reachable active notification has no paste closer — [`Runner.Reachable.notification_noClosing`](lean/Spec/Runner/Message/PendingClosing.lean)
- Transport preparation preserves notification isolation from human writes — [`Runner.prepareTransport_notificationIsolated`](lean/Spec/Runner/Message/LiveTransport.lean)
- Inbox preparation preserves message lineage — [`Runner.prepareInbox_lineage`](lean/Spec/Runner/Message/LineageInbox.lean)
- Inbox preparation preserves reservation coherence — [`Runner.prepareInbox_coherent`](lean/Spec/Runner/Message/LineageInbox.lean)
- Message and operational fields across inbox preparation — [`Runner.InboxFields`](lean/Spec/Runner/Message/LineageInbox.lean)
- Field preservation for the actual inbox preparation — [`Runner.prepareInbox_fields`](lean/Spec/Runner/Message/LineageInbox.lean)
- Inbox preparation without a closer preserves status — [`Runner.prepareInbox_status_of_no_closing`](lean/Spec/Runner/Message/LineageInbox.lean)
- A running prepared inbox has a running predecessor — [`Runner.InboxFields.running`](lean/Spec/Runner/Message/LineageInbox.lean)
- Inbox preparation preserves the message phase or ends it — [`Runner.InboxFields.phase`](lean/Spec/Runner/Message/LineageInbox.lean)
- A reachable pending accounting operation has no paste closer — [`Runner.Reachable.pending_noClosing`](lean/Spec/Runner/Message/PendingClosing.lean)
- Qualified drain evidence for ordinary input — [`Runner.ordinaryRequestTurn`](lean/Spec/Runner.lean)
- Message target recipient predicate — [`Runner.Message.Targets.TargetLocal`](lean/Spec/Runner/Message/TargetsCore.lean)
- Recipient invariant across live authorities and recorded writes — [`Runner.Message.Targets.At`](lean/Spec/Runner/Message/TargetsCore.lean)
- Recipient preservation when recording a PTY result — [`Runner.Message.Targets.recordWriteLocal`](lean/Spec/Runner/Message/TargetsCore.lean)
- Recipient preservation during inbox preparation — [`Runner.Message.Targets.prepareInboxLocal`](lean/Spec/Runner/Message/TargetsInbox.lean)
- Recipient preservation when a notification completes — [`Runner.Message.Targets.completeLocal`](lean/Spec/Runner/Message/TargetsNotification.lean)
- Recipient preservation when a notification stops — [`Runner.Message.Targets.stopLocal`](lean/Spec/Runner/Message/TargetsNotification.lean)
- Recipient preservation when a notification write resolves — [`Runner.Message.Targets.resolveNotificationLocal`](lean/Spec/Runner/Message/TargetsNotification.lean)
- Recipient preservation when outstanding writes are abandoned — [`Runner.Message.Targets.abandonOutstandingLocal`](lean/Spec/Runner/Message/TargetsTransport.lean)
- Recipient preservation during transport preparation — [`Runner.Message.Targets.prepareTransportLocal`](lean/Spec/Runner/Message/TargetsTransport.lean)
- Recipient invariant over reachable runner states — [`Runner.Reachable.message_targets`](lean/Spec/Runner/Message/Targets.lean)
- Message writes use the active runner's recipient key — [`Runner.Reachable.message_writes_recipient`](lean/Spec/Runner/Message/Targets.lean)
- Message writes use the active runner's database — [`Runner.Reachable.message_writes_local`](lean/Spec/Runner/Message/Targets.lean)
- Observed native version and available operation profiles — [`Runner.NativeCapability`](lean/Spec/Runner/Types.lean)
- Registry-derived capability for the requested operation — [`Runner.deliveryCapability`](lean/Spec/Runner.lean)
- Unavailable profile selects fallback capability — [`Runner.unavailable_profile_capability`](lean/Spec/Runner.lean)
- Capability selection and ordered PTY stage replay — [`Conformance.deliveryTrace`](lean/Spec/Conformance.lean)
- Nonordinary PTY target predicate — [`Runner.Frame.NonordinaryTarget`](lean/Spec/Runner/Authority.lean)
- Nonordinary request predicate — [`Runner.Frame.NonordinaryRequest`](lean/Spec/Runner/Authority.lean)
- Shared writer authority invariant — [`Runner.Frame.Nonordinary`](lean/Spec/Runner/Authority.lean)
- Proof that nonordinary request allocation preserves shared authority — [`Runner.Frame.requestNonordinary`](lean/Spec/Runner/Authority.lean)
- Proof that the ordinary coordinator preserves shared authority — [`Runner.Frame.serviceOrdinaryNonordinary`](lean/Spec/Runner/Authority.lean)
- Proof that inbox preparation preserves shared authority — [`Runner.Frame.prepareInboxNonordinary`](lean/Spec/Runner/Authority.lean)
- Proof that transport preparation preserves shared authority — [`Runner.Frame.prepareTransportNonordinary`](lean/Spec/Runner/Authority.lean)
- Proof that runner service preserves shared authority — [`Runner.Frame.serviceNonordinary`](lean/Spec/Runner/Authority.lean)
- Proof that shared authority holds in reachable runner states — [`Runner.Frame.reachableNonordinary`](lean/Spec/Runner/Authority.lean)
- Shipped member submission capability — [`Runner.Delivery.productionCapability`](lean/Spec/Runner/Delivery.lean)
- Queue, profile and fallback selection — [`Runner.Delivery.select`](lean/Spec/Runner/Delivery.lean)
- Immutable fallback Escape, literal and submit stages — [`Runner.Delivery.fallbackProgram`](lean/Spec/Runner/Delivery.lean)
- Attempt pinning and pane retention — [`Runner.Delivery.Active.start`](lean/Spec/Runner/Delivery.lean)
- Pane retention across unsettled stages — [`Runner.Delivery.Active.holdsPane`](lean/Spec/Runner/Delivery.lean)
- Fresh per-stage write authority — [`Runner.Delivery.nextRequest`](lean/Spec/Runner/Delivery.lean)
- Known and possible stage progress — [`Runner.Delivery.advance`](lean/Spec/Runner/Delivery.lean)
- Attempt and target preservation proof — [`Runner.Delivery.preserves_attempt`](lean/Spec/Runner/Delivery.lean)
- Correlated stage step and finite replay — [`Runner.Delivery.step`](lean/Spec/Runner/Delivery.lean)
- Delivery trace replay — [`Runner.Delivery.replay`](lean/Spec/Runner/Delivery.lean)
- Fallback trace through both settle intervals — [`Runner.Delivery.Witness.fallbackTrace`](lean/Spec/Runner/Delivery.lean)
- Interaction after Escape trace — [`Runner.Delivery.Witness.interactionTrace`](lean/Spec/Runner/Delivery.lean)
- Exact fallback stage timing and pane retention proof — [`Runner.Delivery.Witness.fallback_settles`](lean/Spec/Runner/Delivery.lean)
- Revalidation after Escape proof — [`Runner.Delivery.Witness.fallback_rechecks`](lean/Spec/Runner/Delivery.lean)
- Interaction before Escape proof — [`Runner.Delivery.Witness.fallback_blocks_first_escape`](lean/Spec/Runner/Delivery.lean)
- Delivery selection and stage controls — [`Runner.Delivery.Witness.check`](lean/Spec/Runner/Delivery.lean)

##### Runner-owned deferred delivery

- Menu detection and receipt requeue before Escape — [`Runner.DeferredWitness.fallbackBeforeEscape`](lean/Spec/Runner/Deferred.lean)
- Ordinary write accounting transitions — [`Runner.InputService.AccountingEdit`](lean/Spec/Runner/InputService.lean)
- Exact accounting edit from a successful service — [`Runner.InputService.service_accounting_edit`](lean/Spec/Runner/InputService.lean)
- Menu detection after Escape and durable uncertain result — [`Runner.DeferredWitness.fallbackInterrupted`](lean/Spec/Runner/Deferred.lean)
- Escape, literal, submit and committed accepted receipt for one exec attempt — [`Runner.DeferredWitness.fallbackExec`](lean/Spec/Runner/Deferred.lean)
- Possible edits to the ordinary-input receipt table — [`Runner.InputService.TableEdit`](lean/Spec/Runner/InputService.lean)
- Exact receipt-table edit of a successful service — [`Runner.InputService.service_table_edit`](lean/Spec/Runner/InputService.lean)
- Correspondence between PTY requests and recorded outcomes — [`Runner.InputService.service_write_requests`](lean/Spec/Runner/InputService.lean)
- Matching live receipt and permit for a PTY request — [`Runner.InputService.service_write_authorized`](lean/Spec/Runner/InputService.lean)
- Write authorization from the actual ordinary-input state — [`Runner.InputService.State.authorizes`](lean/Spec/Runner/InputService.lean)
- Suppression of writes before binding — [`Runner.InputService.service_unbound_no_write`](lean/Spec/Runner/InputService.lean)
- Suppression of writes for settled input — [`Runner.InputService.service_settled_no_write`](lean/Spec/Runner/InputService.lean)
- Receipt lookup after retirement — [`Runner.InputService.retire_entry`](lean/Spec/Runner/InputService.lean)
- Abstract trace fragment at retirement — [`Runner.InputService.retire_fragment`](lean/Spec/Runner/InputService.lean)
- Conflicting receipt reread — [`Runner.DeferredWitness.conflictingReread`](lean/Spec/Runner/Deferred.lean)
- Per-turn deferred receipts, permits and effects — [`Runner.DeferredWitness.observe`](lean/Spec/Runner/Deferred.lean)
- Replay over reachable Runner turns — [`Runner.DeferredWitness.replay`](lean/Spec/Runner/Deferred.lean)
- Independent successor observations — [`Runner.DeferredWitness.check`](lean/Spec/Runner/Deferred.lean)
- Existence and agreement of all successors — [`Runner.DeferredWitness.successor_outcomes`](lean/Spec/Runner/Deferred.lean)
- Constructive initial runner state — [`Runner.DeferredWitness.initial_reachable`](lean/Spec/Runner/Deferred.lean)
- Shared two-entry FIFO prefix — [`Runner.DeferredWitness.commonQueue`](lean/Spec/Runner/Deferred.lean)
- Lost-reply recovery before expiry and a fresh target check before the first byte — [`Runner.DeferredWitness.recoveredBegin`](lean/Spec/Runner/Deferred.lean)
- Zero-byte settlement of both durable branches — [`Runner.DeferredWitness.expiredBegin`](lean/Spec/Runner/Deferred.lean)
- Ineligible-editor branch — [`Runner.DeferredWitness.ineligibleHead`](lean/Spec/Runner/Deferred.lean)
- Expiry branch of the held FIFO head — [`Runner.DeferredWitness.atDeadline`](lean/Spec/Runner/Deferred.lean)
- Operation key reuse and committed identity retention — [`Runner.DeferredWitness.identityReuse`](lean/Spec/Runner/Deferred.lean)
- Executable deferred witness checks — [`Runner.DeferredWitness.checkAll`](lean/Spec/Runner/Deferred.lean)
- Reachable outcomes for paired deferred histories — [`Runner.DeferredWitness.reachable_outcomes`](lean/Spec/Runner/Deferred.lean)
- Exclusion of message accounting from ordinary-input service — [`Runner.InputService.service_no_account`](lean/Spec/Runner/InputService.lean)
- Deferred update against the exact source — [`Runner.Deferred.apply`](lean/Spec/Runner/Ordinary.lean)
- Deferred recovery and publication — [`Runner.Deferred.recover`](lean/Spec/Runner/Ordinary.lean)
- Ordinary-input runner transition — [`Runner.InputService.service`](lean/Spec/Runner/InputService.lean)
- Receipt projection of an input operation — [`Runner.InputService.Entry.receipt`](lean/Spec/Runner/InputService.lean)
- Durable receipts in the ordinary-input state — [`Runner.InputService.State.receipts`](lean/Spec/Runner/InputService.lean)

##### Immediate attempt failure bookkeeping

- Remaining deadline or bounded bookkeeping reserve — [`Runner.Housekeeping.bookkeepingDeadline`](lean/Spec/Runner/InputService.lean)
- Bookkeeping reserve at the original cutoff proof — [`Runner.Housekeeping.bookkeeping_at_deadline`](lean/Spec/Runner/Housekeeping.lean)
- Preservation of primary failure, stage and durable disposition — [`Runner.Housekeeping.immediateFailure`](lean/Spec/Runner/InputService.lean)

##### Queue housekeeping

- Preservation of the existing request group during cancellation — [`Runner.Housekeeping.cancellation_group`](lean/Spec/Runner/Housekeeping.lean)
- Housekeeping input boundary — [`Runner.Frame.serviceHousekeeping_input`](lean/Spec/Runner/Frame.lean)
- Housekeeping input-state frame — [`Runner.Housekeeping.InputFrame`](lean/Spec/Runner/Housekeeping.lean)
- Keyed replacement of the canceled entry — [`Runner.Housekeeping.replaceEntry`](lean/Spec/Runner/Housekeeping.lean)
- Successful service frame proof — [`Runner.Housekeeping.service_input_frame`](lean/Spec/Runner/Housekeeping.lean)
- Input preservation without a storage response proof — [`Runner.Housekeeping.serviceWithoutResponse_input`](lean/Spec/Runner/Housekeeping.lean)
- Due blocker and queue checks — [`Runner.Housekeeping.service`](lean/Spec/Runner/Housekeeping.lean)
- Due reads with unavailable observations — [`Runner.Housekeeping.serviceWithoutResponse`](lean/Spec/Runner/Housekeeping.lean)
- Housekeeping cadence proof — [`Runner.Housekeeping.service_before_due`](lean/Spec/Runner/Housekeeping.lean)
- Single-snapshot receipt and target validation — [`Runner.Housekeeping.validateSweep`](lean/Spec/Runner/Housekeeping.lean)
- Stored owner, run and placement validation — [`Runner.Housekeeping.validateTarget`](lean/Spec/Runner/Ordinary.lean)
- Fresh committed target check before a deferred first byte — [`Runner.Housekeeping.recheckTarget`](lean/Spec/Runner/Ordinary.lean)
- Zero-byte cancellation at the affected entry — [`Runner.Housekeeping.cancelEntry`](lean/Spec/Runner/Housekeeping.lean)
- Identity-preserving cancellation trace fragment — [`Runner.Housekeeping.cancellation_fragment`](lean/Spec/Runner/Housekeeping.lean)
- Pending finalization retry — [`Runner.Housekeeping.deferredPreflight`](lean/Spec/Runner/Housekeeping.lean)
- Transient retry and fatal fencing — [`Runner.Housekeeping.recordFinalizationFailure`](lean/Spec/Runner/Housekeeping.lean)
- Conflicting ordinary receipt exclusion — [`Runner.Housekeeping.dispatchBlocked`](lean/Spec/Runner/Housekeeping.lean)
- Locked zero-byte cancellation without publication — [`Runner.Housekeeping.reconcileReady`](lean/Spec/Runner/Housekeeping.lean)
- Scheduled receipt housekeeping — [`Runner.serviceHousekeeping`](lean/Spec/Runner.lean)

##### Director delivery samples

- Delivery reason priority — [`DirectorStatus.determine`](lean/Spec/DirectorStatus.lean)
- Bounded publication and uncertainty retention — [`DirectorStatus.publish`](lean/Spec/DirectorStatus.lean)

###### Live Director delivery status

- Verified Director binding — [`Runner.State.verifiedDirectorBinding`](lean/Spec/Runner.lean)
- Runner eligibility as a Member or bound Director — [`Runner.State.directorBound`](lean/Spec/Runner.lean)
- Identity matching required for Director eligibility — [`Runner.directorBound_director_iff`](lean/Spec/Runner.lean)

- Binding refresh and listener setup before reconciliation — [`DirectorStatus.beginTurn`](lean/Spec/DirectorStatus.lean)
- Sample publication and listener service after reconciliation — [`DirectorStatus.finishTurn`](lean/Spec/DirectorStatus.lean)
- Relay host observations — [`Runner.DirectorHost`](lean/Spec/Runner/Types.lean)
- Early binding and listener service — [`Runner.beginDirectorStatus`](lean/Spec/Runner.lean)
- Late sample and client service — [`Runner.finishDirectorStatus`](lean/Spec/Runner.lean)
- Exact Director delivery state and reason pairs — [`DirectorStatus.validateDelivery`](lean/Spec/DirectorStatus.lean)
- Bounded Director status frame encoding — [`DirectorStatus.frame`](lean/Spec/DirectorStatus.lean)
- Director status request bytes — [`DirectorStatus.request`](lean/Spec/DirectorStatus.lean)
- Director status response bytes — [`DirectorStatus.reply`](lean/Spec/DirectorStatus.lean)
- Incremental frame and raw numeric validation — [`DirectorStatus.decodeFrame`](lean/Spec/DirectorStatus.lean)
- Identity and delivery response validation — [`DirectorStatus.decodeReply`](lean/Spec/DirectorStatus.lean)
- Database-scoped Director socket path — [`DirectorStatus.namespacePath`](lean/Spec/DirectorStatus.lean)
- Private namespace and database manifest — [`DirectorStatus.validateNamespace`](lean/Spec/DirectorStatus.lean)
- Ownership and identity validation at bind — [`DirectorStatus.validateSocket`](lean/Spec/DirectorStatus.lean)
- Ownership-preserving socket unlink — [`DirectorStatus.mayUnlink`](lean/Spec/DirectorStatus.lean)
- Live probe and client deadline — [`DirectorStatus.probe`](lean/Spec/DirectorStatus.lean)
- Nonblocking listener turns and per-client deadlines — [`DirectorStatus.service`](lean/Spec/DirectorStatus.lean)
- Status lifecycle, binding and publication turn — [`DirectorStatus.step`](lean/Spec/DirectorStatus.lean)
- Director status trace verification — [`DirectorStatus.verifyTrace`](lean/Spec/DirectorStatus.lean)

##### Recipient PTY delivery

- Reservation coherence through transport — [`Runner.transport_coherent`](lean/Spec/Runner/Coherence.lean)
- Reservation fields shared by passive transitions — [`Runner.SameReservationFields`](lean/Spec/Runner/Coherence.lean)
- Reservation field preservation before inbox decisions — [`Runner.prepared_fields`](lean/Spec/Runner/Coherence.lean)
- Preview admission, reservation and handoff to the selected part advance the message projection — [`Runner.startNotification_advance`](lean/Spec/Runner/Message/Reserve.lean)
- Message lineage through a concurrent insert — [`Runner.insertMessage_lineage`](lean/Spec/Runner/Message/LineageInsert.lean)
- Message lineage through the turn's insertion fold — [`Runner.foldl_insertMessage_lineage`](lean/Spec/Runner/Message/LineageInsert.lean)
- Pending reservation recipient — [`Runner.MessageLineage.pending_recipient`](lean/Spec/Runner/Message/LineageInsert.lean)
- Active reservation recipient — [`Runner.MessageLineage.active_recipient`](lean/Spec/Runner/Message/LineageInsert.lean)
- Creation-time coverage before processing transport replies — [`Runner.prepareTransport_beforeReplies_creationCovered`](lean/Spec/Runner/Message/LineageInsert.lean)
- Pending, active and frozen reservation identity — [`Runner.ReservationCoherent`](lean/Spec/Runner/Coherence.lean)
- Fresh reservation has no pending accounting — [`Runner.ReservationCoherent.pending_none_of_unfrozen`](lean/Spec/Runner/Coherence.lean)
- Initial reservation coherence — [`Runner.create_coherent`](lean/Spec/Runner/Coherence.lean)
- Accounting reservation preservation — [`Runner.accounting_coherent`](lean/Spec/Runner/Coherence.lean)
- Confirmed accounting's exact frozen reservation — [`Runner.accounting_committed_frozen`](lean/Spec/Runner/Coherence.lean)
- Complete literal handoff — [`Runner.completion_coherent`](lean/Spec/Runner/Coherence.lean)
- Interrupted literal preservation — [`Runner.stop_coherent`](lean/Spec/Runner/Coherence.lean)
- Literal reply preservation — [`Runner.resolve_literal_coherent`](lean/Spec/Runner/Coherence.lean)
- Literal advancement preservation — [`Runner.advance_literal_coherent`](lean/Spec/Runner/Coherence.lean)
- Frozen part staging preservation — [`Runner.start_part_coherent`](lean/Spec/Runner/Coherence.lean)
- Initial notification staging preservation — [`Runner.start_notification_coherent`](lean/Spec/Runner/Coherence.lean)
- Runner turn preservation — [`Runner.service_reservation_coherent`](lean/Spec/Runner/Coherence.lean)
- Reachable reservation coherence — [`Runner.Reachable.reservation_coherent`](lean/Spec/Runner/Coherence.lean)
- Validated reservation identity and progress — [`Queue.validated_reservation`](lean/Spec/Runner/Snapshot.lean)
- Reservation preserves queue snapshots — [`Queue.reserve_preserves_snapshot`](lean/Spec/Runner/Snapshot.lean)
- Zero-byte release preserves queue snapshots — [`Queue.release_preserves_snapshot`](lean/Spec/Runner/Snapshot.lean)
- Committed part accounting preserves queue snapshots — [`Queue.complete_preserves_snapshot`](lean/Spec/Runner/Snapshot.lean)
- Uncertain settlement preserves queue snapshots — [`Queue.uncertain_preserves_snapshot`](lean/Spec/Runner/Snapshot.lean)
- Teardown retirement preserves queue snapshots — [`Queue.retire_preserves_snapshot`](lean/Spec/Runner/Snapshot.lean)
- A row replacement preserves other recipients' raw projections — [`Queue.replace_local`](lean/Spec/Runner/Snapshot.lean)
- Reservation preserves other recipients' projections — [`Queue.reserve_preserves_other`](lean/Spec/Runner/Snapshot.lean)
- Release preserves other recipients' projections — [`Queue.release_preserves_other`](lean/Spec/Runner/Snapshot.lean)
- Completion preserves other recipients' projections — [`Queue.complete_preserves_other`](lean/Spec/Runner/Snapshot.lean)
- Uncertain settlement preserves other recipients' projections — [`Queue.uncertain_preserves_other`](lean/Spec/Runner/Snapshot.lean)
- Retirement preserves other recipients' projections — [`Queue.retire_preserves_other`](lean/Spec/Runner/Snapshot.lean)
- Insertion preserves other recipients' projections — [`Queue.insert_preserves_other`](lean/Spec/Runner/Snapshot.lean)
- Queue identity — [`Runner.RecipientKey`](lean/Spec/Runner/Types.lean)
- Message part identity — [`Runner.MessagePart`](lean/Spec/Runner/Types.lean)
- Inbox and occupied-slot deadlines — [`Runner.schedule`](lean/Spec/Runner/Timing.lean)
- Message envelope — [`Runner.notificationEnvelope`](lean/Spec/Runner/Notification.lean)
- Display text folding — [`Runner.foldNotification`](lean/Spec/Runner/Notification.lean)
- Multipart fitting — [`Runner.planNotification`](lean/Spec/Runner/Notification.lean)
- Frozen literal selection — [`Runner.NotificationPlan.literal`](lean/Spec/Runner/Notification.lean)
- Framed ordinary input literal — [`Runner.ordinaryLiteral`](lean/Spec/Runner/Ordinary.lean)
- Immutable literal and framing — [`Runner.Literal.pin`](lean/Spec/Runner/Write.lean)
- PTY request identity, stage and bytes — [`Runner.WriteRequest`](lean/Spec/Runner/Types.lean)
- Syscall observations — [`Runner.WriteResult`](lean/Spec/Runner/Types.lean)
- Literal request from the saved offset — [`Runner.ActiveWrite.request`](lean/Spec/Runner/Write.lean)
- Offset advancement — [`Runner.ActiveWrite.advance`](lean/Spec/Runner/Write.lean)
- Interrupted paste authority — [`Runner.closeInterrupted`](lean/Spec/Runner/Write.lean)
- Authorized paste-close bytes — [`Runner.Closing.request`](lean/Spec/Runner/Write.lean)
- Paste cleanup outcomes — [`Runner.Closing.advance`](lean/Spec/Runner/Write.lean)
- Notification placement and fit at the native caret — [`Runner.Editor.Inspection.notificationInsertion`](lean/Spec/Runner/Editor.lean)
- Projected empty-editor part fit — [`Runner.Editor.Inspection.projectedInsertion`](lean/Spec/Runner/Editor.lean)
- Accepted prefix and draft comparison during literal continuation — [`Runner.Editor.Inspection.continuationPrefix`](lean/Spec/Runner/Editor.lean)

###### Notification submission and release

- Block editor authorization until child output follows a resize — [`Runner.inspectEditor_resize_stale`](lean/Spec/Runner/Resize.lean)

- Preserve the same input transition for duplicate size reports — [`Runner.ingest_resize_duplicate`](lean/Spec/Runner/Resize.lean)
- Advance the screen sequence on an applied resize — [`Runner.terminalResize_advances`](lean/Spec/Runner/Resize.lean)
- Keep child output distinct from a PTY size change — [`Runner.ingest_resize_boundary`](lean/Spec/Runner/Resize.lean)
- Wait after a size change with stale output — [`Runner.resizeOutputCurrent_waits`](lean/Spec/Runner/Resize.lean)
- Resume after observing fresh child output — [`Runner.resizeOutputCurrent_after_child`](lean/Spec/Runner/Resize.lean)

- Constrain every successor of an accepted prefix or release trace — [`Runner.Multipart.accepted_successor`](lean/Spec/Runner/Multipart.lean)
- Empty output before verified manual submission — [`Runner.Multipart.beforeSubmit`](lean/Spec/Runner/Multipart.lean)
- Check before-submit trace and construct its acceptance proof — [`Runner.Multipart.verifyBeforeSubmit`](lean/Spec/Runner/Multipart.lean)
- Shared execution up to the accounting resolution — [`Runner.Multipart.prefixCase`](lean/Spec/Runner/Multipart.lean)
- Construct the reachable shared state from actual transitions — [`Runner.Multipart.commonStart`](lean/Spec/Runner/Multipart.lean)
- Held and admitted replacement-draft histories — [`Runner.Multipart.scenarioCase`](lean/Spec/Runner/Multipart.lean)
- Check either whole history and construct its acceptance proof — [`Runner.Multipart.verify`](lean/Spec/Runner/Multipart.lean)
- Check either release turn against the reachable common state — [`Runner.Multipart.verifyRelease`](lean/Spec/Runner/Multipart.lean)
- Refine a checked multipart observation to runner acceptance — [`Runner.Multipart.accepted`](lean/Spec/Runner/Multipart.lean)
- Constrain all successors to the checked effects and visible state — [`Runner.Multipart.successor`](lean/Spec/Runner/Multipart.lean)
- Leading header classification — [`Runner.Editor.Inspection.header`](lean/Spec/Runner/Editor.lean)
- Verified empty editor after submission — [`Runner.Editor.Inspection.cleared`](lean/Spec/Runner/Editor.lean)

###### Message accounting

- Terminal drain and exclusion of pending human writes — [`Runner.transportDrainReady`](lean/Spec/Runner.lean)
- Candidate and open interaction state until verified closure — [`Runner.State.retainedInteraction`](lean/Spec/Runner.lean)
- Require a clear interaction and a fresh drain for notification writes — [`Runner.requestDrainReady`](lean/Spec/Runner.lean)
- Exclusion of an outstanding manual write at a verified drain — [`Runner.drained_no_human`](lean/Spec/Runner.lean)
- Inbox preparation preserves notification liveness — [`Runner.prepareInbox_notificationLive`](lean/Spec/Runner/Message/LivePrepare.lean)
- Inbox preparation preserves notification writer isolation — [`Runner.prepareInbox_notificationIsolated`](lean/Spec/Runner/Message/LivePrepare.lean)
- Shutdown advances the projection for the active recipient — [`Runner.shutdown_active_advance`](lean/Spec/Runner/Message/ActiveRestart.lean)
- Reopen advances the projection for the active recipient — [`Runner.reopen_active_advance`](lean/Spec/Runner/Message/ActiveRestart.lean)
- Director status and shutdown advance the active-recipient projection — [`Runner.beginDirectorStatus_shutdown_active_advance`](lean/Spec/Runner/Message/ActiveRestart.lean)
- Reopen preserves the live status of any retained notification — [`Runner.reopen_active_live`](lean/Spec/Runner/Message/ActiveRestart.lean)
- Reopen preserves notification and reservation coherence — [`Runner.reopen_active_coherent`](lean/Spec/Runner/Message/ActiveRestart.lean)
- Completed invocation excludes old accounting requests — [`Runner.accountingRequest_completed`](lean/Spec/Runner.lean)
- Notification authority through stop and paste cleanup — [`Runner.stopNotification_lineage`](lean/Spec/Runner/Message/LineageStop.lean)
- Outstanding request authority through teardown and owner replacement — [`Runner.abandonOutstanding_lineage`](lean/Spec/Runner/Message/LineageStop.lean)
- Per-entry write provenance from request lineage — [`Runner.AbandonEntryProvenance.of_lineage`](lean/Spec/Runner/Message/LineageStop.lean)
- Outstanding write projection before teardown or reopen — [`Runner.abandonOutstanding_active_provenance`](lean/Spec/Runner/Message/LineageStop.lean)
- Outstanding write projection from a live unfenced runner — [`Runner.abandonOutstanding_provenance`](lean/Spec/Runner/Message/LineageStop.lean)
- Shutdown preserves message lineage — [`Runner.shutdown_lineage`](lean/Spec/Runner/Message/LineageRestart.lean)
- An admissible reopen preserves message lineage — [`Runner.reopen_lineage`](lean/Spec/Runner/Message/LineageRestart.lean)
- Accounting and crash order on a stopping turn — [`Runner.finishPrepared`](lean/Spec/Runner.lean)
- Applying accounting preserves the frozen reservation and write lineage — [`Runner.applyAccounting_messageLineage`](lean/Spec/Runner/Message/LineageAccount.lean)
- Completing a notification passes the observed part and attempt to Enter authority — [`Runner.completeNotification_messageLineage`](lean/Spec/Runner/Message/LineageAccount.lean)
- Pending accounting retries preserve message lineage through the request and its reply — [`Runner.servicePending_messageLineage`](lean/Spec/Runner/Message/LineageAccount.lean)
- Notification settlement and interrupted write projection — [`Runner.stopNotification_advance`](lean/Spec/Runner/Message/Stop.lean)
- Write history through notification settlement — [`Runner.stopNotification_fields`](lean/Spec/Runner/Message/Stop.lean)
- Notification owner fence projection — [`Runner.stop_fence_advance`](lean/Spec/Runner/Message/Stop.lean)
- Outstanding write projection during teardown and owner replacement — [`Runner.abandonOutstanding_advance`](lean/Spec/Runner/Message/Abandon.lean)
- Shutdown preserves another recipient's message view and events — [`Runner.shutdown_other`](lean/Spec/Runner/Message/Restart.lean)
- Reopen preserves another recipient's message view and events — [`Runner.reopen_other`](lean/Spec/Runner/Message/Restart.lean)
- Abandoning outstanding requests preserves the passive-recipient invariant — [`Runner.Passive.abandonOutstanding_passive`](lean/Spec/Runner/Message/PassiveRestart.lean)
- Shutdown preserves the passive-recipient invariant — [`Runner.Passive.shutdown_passive`](lean/Spec/Runner/Message/PassiveRestart.lean)
- An admissible reopen preserves the passive-recipient invariant — [`Runner.Passive.reopen_passive`](lean/Spec/Runner/Message/PassiveRestart.lean)
- Shutdown advances the composed message projection — [`Runner.shutdown_advance`](lean/Spec/Runner/Message/Restart.lean)
- Reopen advances the composed message projection — [`Runner.reopen_advance`](lean/Spec/Runner/Message/Restart.lean)
- Completion installs pending accounting and advances the message projection — [`Runner.completeNotification_advance`](lean/Spec/Runner/Message/Accounting.lean)
- The accounting journal advances the message projection for each storage reply — [`Runner.journalApplyAccounting_advance`](lean/Spec/Runner/Message/Accounting.lean)
- Multipart crash trace and outcome check — [`Runner.Crash.checkMultipart`](lean/Spec/Runner/Crash.lean)
- Takeover trace and outcome check — [`Runner.Crash.checkTakeover`](lean/Spec/Runner/Crash.lean)
- Zero-wait accounting request classification — [`Runner.isZeroWaitAccounting`](lean/Spec/Runner.lean)
- Single request in mandatory accounting service — [`Runner.serviceMandatory_single_request`](lean/Spec/Runner.lean)
- Exactly one zero-wait transaction in a due turn — [`Runner.pending_accounting_exact`](lean/Spec/Runner.lean)
- Deadlines at turn entry — [`Runner.entryDue`](lean/Spec/Runner.lean)
- Required accounting in composed effects — [`Runner.pending_accounting_evaluate`](lean/Spec/Runner.lean)
- Multipart crash after submission and editor clearance — [`Runner.Crash.multipart_crash_retirement`](lean/Spec/Runner/Crash.lean)
- Takeover after possible first write with zero recorded parts — [`Runner.Crash.takeover_zero_recorded_parts`](lean/Spec/Runner/Crash.lean)
- Pending accounting identity — [`Runner.Accounting`](lean/Spec/Runner/Types.lean)
- Required zero-wait accounting request — [`Runner.accountingRequest`](lean/Spec/Runner.lean)
- Accounting outcome and durable rows — [`Runner.applyAccounting`](lean/Spec/Runner.lean)
- Pending-accounting service — [`Runner.servicePending`](lean/Spec/Runner.lean)
- Required request on a due regular turn — [`Runner.pending_accounting_due`](lean/Spec/Runner.lean)
- Durable and live message journal — [`Runner.MessageMicrostep`](lean/Spec/Runner.lean)
- Journal phase projection — [`Runner.State.messagePhase`](lean/Spec/Runner.lean)
- Projection of a reservation into a delivery plan — [`Queue.Reservation.plan`](lean/Spec/Queue.lean)
- Recipient insertion projection — [`Queue.ranked_insert`](lean/Spec/Runner/QueueLemmas.lean)
- Unrelated recipient insertion — [`Queue.ranked_insert_other`](lean/Spec/Runner/QueueLemmas.lean)
- Absence of a fresh ID in the row projection — [`Queue.ranked_missing`](lean/Spec/Runner/QueueLemmas.lean)
- Concrete reservation update projection — [`Queue.reserve_projects`](lean/Spec/Runner/QueueLemmas.lean)
- Concrete reservation validation projection — [`Queue.validate_projects`](lean/Spec/Runner/QueueLemmas.lean)
- Concrete retirement projection — [`Queue.retire_projects`](lean/Spec/Runner/QueueLemmas.lean)
- Live reservation validation — [`Queue.validate`](lean/Spec/Queue.lean)
- Head reservation — [`Queue.reserve`](lean/Spec/Queue.lean)
- Zero-progress release — [`Queue.release`](lean/Spec/Queue.lean)
- Progress accounting and sent settlement — [`Queue.complete`](lean/Spec/Queue.lean)
- Uncertain settlement — [`Queue.uncertain`](lean/Spec/Queue.lean)
- Teardown retirement — [`Queue.retire`](lean/Spec/Queue.lean)
- Rejection at the live progress boundary — [`Queue.equal_progress_rejected`](lean/Spec/Queue.lean)

##### Composer diagnostics

- Bounded composer observation record — [`Events.composerDiagnostic`](lean/Spec/Events.lean)

##### Delivery reporting

- Receipt-derived delivery status, method and reason — [`Events.projectDelivery`](lean/Spec/Events.lean)
- Stage after cached evidence is retired — [`Events.cachedStage`](lean/Spec/Events.lean)

###### Stop cause

- Split-frame and cleanup failure precedence — [`Events.stoppedWriteCause`](lean/Spec/Events.lean)

#### Request-bound permission responses

- Frame, episode and activity binding — [`Permission.Detection.derive`](lean/Spec/Permission/Detection.lean)
- Validation of an expected observation against the raw frame — [`Permission.Detection.validateObservation`](lean/Spec/Permission/Detection.lean)
- Frame-backed permission transition — [`Permission.Detection.step`](lean/Spec/Permission/Detection.lean)
- Authority reconstruction from lifecycle inputs — [`Permission.Detection.replay`](lean/Spec/Permission/Detection.lean)
- Observation and activity invalidation — [`Permission.observe`](lean/Spec/Permission.lean)
- Fresh drain authority — [`Permission.drainMatches`](lean/Spec/Permission.lean)
- Episode transition and effects — [`Permission.step`](lean/Spec/Permission.lean)
- Executable observation histories — [`Permission.Trace`](lean/Spec/Permission.lean)
- Soundness of finite replay — [`Permission.replay_trace`](lean/Spec/Permission.lean)
- Unique observations for a supplied history — [`Permission.trace_replay`](lean/Spec/Permission.lean)
- Zero-byte retry and intervening manual input — [`Permission.pairedZeroRetry`](lean/Spec/Permission.lean)
- Stale-token refusal — [`Permission.staleTokenRefused`](lean/Spec/Permission.lean)
- Correlation of syscall outcomes with outstanding requests — [`Permission.unrelatedResultIgnored`](lean/Spec/Permission.lean)

##### One answer per episode

- Count of potentially effective attempts — [`Permission.attemptCount`](lean/Spec/Permission.lean)
- Per-episode attempt bound — [`Permission.atMostOneAttempt`](lean/Spec/Permission.lean)
- Preserved episode disposition after progress — [`Permission.afterProgress`](lean/Spec/Permission.lean)
- Refusal of a new answer after progress — [`Permission.secondAnswerRefused`](lean/Spec/Permission.lean)
- Unrecorded write outcome and exclusion of a repeat — [`Permission.unknownWriteCounts`](lean/Spec/Permission.lean)

#### Director consumption and continuation

- Request-bound command and risk evidence — [`Agent.observedOperation`](lean/Spec/Agent.lean)
- Message reception, durable association and request-bound consumption — [`Agent.receive`](lean/Spec/Agent.lean)
- Event verification required for inherited response authority — [`Agent.State.inheritedAuthority`](lean/Spec/Agent.lean)
- Current inspection and response binding — [`Agent.inspectionBinding`](lean/Spec/Agent.lean)

#### Coverage and latency

- Effective detection coverage — [`Lifecycle.coverage`](lean/Spec/Lifecycle.lean)
- Stable observation to commit target — [`Lifecycle.promptToCommitTargetMs`](lean/Spec/Lifecycle.lean)
- Director inbox delivery attempt target — [`Lifecycle.commitToAttemptTargetMs`](lean/Spec/Lifecycle.lean)

## 7. Cross-cutting concerns

Configuration, failure, timing and packaging decisions also appear at the operations that use them.

### 7.1 Configuration & environment

- Verified launch server or recorded placement server — [`Config.operationServer`](lean/Spec/Config.lean)

### 7.2 Error handling & exit-code policy

The [CLI contract](#63-cli) links parse failures, application diagnostics, streams and exit codes.

### 7.3 Output / JSON / truncation

See [output and formatting](#64-output--formatting) for wire fields, terminal text and capture bytes.

### 7.4 Logging & stdout discipline

- Ordered output and diagnostic attempts — [`Formatting.output`](lean/Spec/Formatting.lean)

### 7.5 Time discipline

- Monotonic deadline budget in nanoseconds — [`Config.remaining`](lean/Spec/Config.lean)
- Operation budget capped by remaining time — [`Config.boundedWait`](lean/Spec/Config.lean)
- Expiry at the deadline proof — [`Config.remaining_at_deadline`](lean/Spec/Config.lean)
- Wait cap proof — [`Config.boundedWait_le_limit`](lean/Spec/Config.lean)
- Release of owned locks and descriptors — [`Config.cleanupComplete`](lean/Spec/Config.lean)

### 7.6 Packaging & distribution

- Exact release version output — [`Release.versionLine`](lean/Spec/Release.lean)
- Release archive name — [`Release.archiveName`](lean/Spec/Release.lean)
- Tag and packaged executable bytes — [`Release.packageMatches`](lean/Spec/Release.lean)
- Build artifact and release-input isolation — [`Release.buildMatches`](lean/Spec/Release.lean)
- Offline setup evidence and database schema — [`Release.setupMatches`](lean/Spec/Release.lean)
- Release conformance entry point — [`Release.Accepts`](lean/Spec/Release.lean)

### 7.7 Agent-operation contract — one-shot command isolation

- Native host decision for a single command — [`Backend.commandDecision`](lean/Spec/Backend.lean)
- Broker recognition, prefix coverage, and native authorization — [`Agent.authorizeCommand`](lean/Spec/Agent.lean)
- Isolated invocation of a generated agent command — [`Agent.Effect.commandInvocation`](lean/Spec/Agent.lean)

- Broker command eligibility — [`Agent.brokerVerb`](lean/Spec/Agent.lean)

## 8. Database schema

The [SQLite schema](schema.sql) contains the executable DDL. File compatibility, row decoding, operation-specific validation and reachable protocol states have separate entry points.

- SQLite file classification — [`Storage.classify`](lean/Spec/Storage.lean)
- Initialization decision under the write lock — [`Storage.initializeSchema`](lean/Spec/Storage.lean)
- Physical preview counter and timestamp checks — [`Storage.previewConstraint`](lean/Spec/Storage.lean)

## 9. Testing strategy

The [Lean checks](lean/check/) and the Rust tests exercise the same inputs. The [testing guide](../docs/docs/contributing.md) covers the execution environments and observed effects.

### 9.1 Conformance levels

Command evidence includes output bytes, exit status and durable rows. Function evidence includes parsed frames and decisions. Runtime evidence links actual writes to receipts and events. Operating-system evidence covers PTYs, locks, processes and shutdown. Release evidence covers packaging, asset installation and schema initialization.

- Message lineage and freshness on reachable histories — [`Runner.Reachable.lineage`](lean/Spec/Runner/Message/History.lean)
- Reachable prefix under the full history's timestamp ranks — [`Runner.Reachable.projected_prefix`](lean/Spec/Runner/Message/History.lean)
- Retained messaging transitions from a concrete runner history — [`Runner.message_projection`](lean/Spec/Runner/Message/History.lean)
- Extension of the projected trace across a Runner continuation — [`Runner.input_projection_continuation`](lean/Spec/Runner/InputProjection.lean)
- Unique operation keys in every reachable Runner state — [`Runner.reachable_input_keys`](lean/Spec/Runner/InputProjection.lean)
- Projected attempt count for an operation key — [`Runner.projectedInputAttempts`](lean/Spec/Runner/InputProjection.lean)
- Equality of actual and projected attempt counts — [`Runner.input_attempt_count`](lean/Spec/Runner/InputProjection.lean)
- At most one actual attempt for an operation key — [`Runner.at_most_one_input_attempt`](lean/Spec/Runner/InputProjection.lean)
- Absence of actual PTY requests before binding — [`Runner.input_unbound_no_requests`](lean/Spec/Runner/InputProjection.lean)
- Preserved settlement and absence of actual PTY requests across a Runner continuation — [`Runner.settled_input_continuation`](lean/Spec/Runner/InputProjection.lean)
- Recipient database and ID preserved across each runner step — [`Runner.step_recipientKey`](lean/Spec/Runner/Message/Identity.lean)
- Further writes in the same attempt retain its count — [`Runner.input_suffix_does_not_add_attempt`](lean/Spec/Runner/InputProjection.lean)
- Uniqueness of ordinary-input operation keys — [`Runner.InputKeysUnique`](lean/Spec/Runner/InputProjection.lean)
- Preservation of key uniqueness and traces by a certified receipt edit — [`Runner.InputKeyExtends.table_edit`](lean/Spec/Runner/InputProjection.lean)
- Extension of a bound input's projected trace — [`Runner.InputKeyExtends`](lean/Spec/Runner/InputProjection.lean)
- Empty projected continuation — [`Runner.InputKeyExtends.refl`](lean/Spec/Runner/InputProjection.lean)
- Composition of projected continuations — [`Runner.InputKeyExtends.trans`](lean/Spec/Runner/InputProjection.lean)
- Projected continuation through owner retirement — [`Runner.InputKeyExtends.retire`](lean/Spec/Runner/InputProjection.lean)
- Projected continuation through a keyed update — [`Runner.InputKeyExtends.replace`](lean/Spec/Runner/InputProjection.lean)
- Preservation of prior keys on a fresh binding — [`Runner.InputKeyExtends.insert`](lean/Spec/Runner/InputProjection.lean)
- Projection of a bound operation's trace — [`Runner.input_projection`](lean/Spec/Runner/InputProjection.lean)
- PTY requests for one operation key — [`Runner.inputWriteRequests`](lean/Spec/Runner/InputProjection.lean)
- PTY request projection across prefixes — [`Runner.input_write_requests_append`](lean/Spec/Runner/InputProjection.lean)
- Newly effective request groups after a prefix — [`Runner.freshInputAttempts`](lean/Spec/Runner/InputProjection.lean)
- Effective request counts across prefixes — [`Runner.input_attempt_count_append`](lean/Spec/Runner/InputProjection.lean)
- Projected attempt counts across prefixes — [`Runner.input_attempts_append`](lean/Spec/Runner/InputProjection.lean)
- Possible I/O contributes one actual attempt — [`Runner.input_unknown_write_counts`](lean/Spec/Runner/InputProjection.lean)
- Proven absence of I/O contributes zero attempts — [`Runner.input_untouched_write_counts_zero`](lean/Spec/Runner/InputProjection.lean)
- Attempt bound in the projected trace — [`Runner.projected_input_attempt_bound`](lean/Spec/Runner/InputProjection.lean)
- Settlement preserved in a projected continuation — [`Runner.projected_input_settled_continuation`](lean/Spec/Runner/InputProjection.lean)
- Vector and recording evidence — [`Evidence.Accepts`](lean/Spec/Evidence.lean)
- Replay with failure locations — [`Evidence.check`](lean/Spec/Evidence.lean)
- Agreement between replay and acceptance — [`Evidence.check_iff_accepts`](lean/Spec/Evidence.lean)

#### Message reconciliation and delivery diagnostics

Start with the required comparisons and use each case's observables to select evidence. Match CLI observations to the invocation and runtime observations to the checked turn sequence. The busy-commit checks pair a separate reader's transaction history with the accounting request and its later retries.

- Required message reconciliation and delivery diagnostics comparisons — [`Evidence.requiredDeliveryComparisons`](lean/Spec/Evidence/Delivery.lean)
- Role, output format and exchange obligations — [`Evidence.DeliveryComparison`](lean/Spec/Evidence/Delivery.lean)
- Observable facts in each comparison — [`Evidence.ComparedObservation`](lean/Spec/Evidence/Delivery.lean)
- Required observations for a selected case — [`Evidence.DeliveryComparison.observables`](lean/Spec/Evidence/Delivery.lean)
- Message scheduling, continuation, failure and retirement cases — [`Evidence.ReconciliationScenario`](lean/Spec/Evidence/Delivery.lean)
- Health, recovery, status probes and release boundaries — [`Evidence.DiagnosticScenario`](lean/Spec/Evidence/Delivery.lean)
- CLI rendering under comparison — [`Evidence.OutputFormat`](lean/Spec/Evidence/Delivery.lean)
- Delivery conditions that coexist with a healthy observation — [`Evidence.ExceptionalDelivery`](lean/Spec/Evidence/Delivery.lean)
- Expected status and output streams — [`Evidence.CliBytes`](lean/Spec/Evidence/Delivery.lean)
- Compare CLI results byte for byte — [`Evidence.checkCliBytes`](lean/Spec/Evidence/Delivery.lean)
- CLI invocation, expected bytes and ordered host requests — [`Evidence.CliComparison`](lean/Spec/Evidence/Delivery.lean)
- Compare exit status, streams and host arguments — [`Evidence.checkCliExchange`](lean/Spec/Evidence/Delivery.lean)
- Raw turns, expected rows, effects and accepted child bytes — [`Evidence.RuntimeComparison`](lean/Spec/Evidence/Delivery.lean)
- Replay the checked runtime and compare accepted child bytes — [`Evidence.checkRuntime`](lean/Spec/Evidence/Delivery.lean)
- Separate reader and writer on a file-backed rollback journal — [`Evidence.CommitBusy`](lean/Spec/Evidence/Delivery.lean)
- Distinguish a busy commit after a successful update and require rollback — [`Evidence.checkCommitBusy`](lean/Spec/Evidence/Delivery.lean)
- Untouched draft and manual submission of an intermediate part — [`Evidence.RetryBranch`](lean/Spec/Evidence/Delivery.lean)
- Reader lifetime and corresponding retry turns — [`Evidence.BusyReconciliation`](lean/Spec/Evidence/Delivery.lean)
- Check zero-wait retries, manual forwarding and exact-once progress — [`Evidence.checkBusyReconciliation`](lean/Spec/Evidence/Delivery.lean)
- Require both branches for each role — [`Evidence.checkBusyReconciliationSuite`](lean/Spec/Evidence/Delivery.lean)

#### Safety proofs

The [obligation checker](lean/check/Verify.lean) pairs theorem names with independent statements. The input and message histories use different event orders. The projection results below connect them to runner histories.

##### Safety of complete histories

- Joint preservation of the reservation and its write history — [`Runner.Reachable.active_supported`](lean/Spec/Runner/Message/ActiveStep.lean)
- Projection of one step for the served recipient — [`Runner.Reachable.active_advance`](lean/Spec/Runner/Message/ActiveStep.lean)
- Preservation of write identity and request order across a runner step — [`Runner.Reachable.step_lineage`](lean/Spec/Runner/Message/History.lean)
- Fixed timestamp ranks and owner identities for a complete history — [`Runner.MessageProjection.forHistory`](lean/Spec/Runner/Message/History.lean)
- The message transition for any database and recipient — [`Runner.Reachable.message_advance`](lean/Spec/Runner/Message/History.lean)
- Projected recipient trace under a common timestamp domain — [`Runner.Reachable.projected`](lean/Spec/Runner/Message/History.lean)
- Agreement between raw write groups and projected attempts for each part — [`Runner.message_attempt_count`](lean/Spec/Runner/Message/History.lean)
- At most one potentially effective attempt per message part — [`Runner.message_attempt_bound`](lean/Spec/Runner/Message/History.lean)

##### Queue order and timestamp coverage

- SQLite creation value at the queued-head query — [`Storage.QueueCreation`](lean/Spec/Broker/QueueHead.lean)
- Raw columns used by the queued-head query — [`Storage.QueueHeadRow`](lean/Spec/Broker/QueueHead.lean)
- Raw head-query row from a decoded message row — [`Storage.QueueHeadRow.ofMessageRow`](lean/Spec/Broker/QueueHead.lean)
- SQLite storage-class, byte and signed ID order — [`Messaging.sqlRawOrder`](lean/Spec/Broker/QueueHead.lean)
- Raw ID selection with reservation priority — [`Messaging.selectRaw`](lean/Spec/Broker/QueueHead.lean)
- Raw ordering agrees on UTF-8 creation text — [`Messaging.sqlRawOrder_typed`](lean/Spec/Broker/QueueHead.lean)
- Raw selection agrees on decoded message rows — [`Messaging.selectRaw_typed`](lean/Spec/Broker/QueueHead.lean)
- Public broker head-ID boundary — [`Broker.queuedHeadId`](lean/Spec/Broker/QueueHead.lean)
- Public broker head-ID agreement on decoded rows — [`Broker.queuedHeadId_typed`](lean/Spec/Broker/QueueHead.lean)
- Projection of a committed message part — [`Queue.complete_projects`](lean/Spec/Runner/QueueLemmas.lean)
- Projection of a zero-byte release or uncertain write — [`Queue.stop_projects`](lean/Spec/Runner/QueueLemmas.lean)
- Absence of reservations in a clean queue — [`Queue.clean_projects`](lean/Spec/Runner/QueueLemmas.lean)
- Reservation validation across concurrent inserts — [`Queue.validate_append`](lean/Spec/Runner/QueueLemmas.lean)
- Recipient filtering before rank projection — [`Queue.ranked_filter`](lean/Spec/Runner/QueueLemmas.lean)
- Projection stability for unchanged recipient rows — [`Queue.ranked_same_recipient_rows`](lean/Spec/Runner/QueueLemmas.lean)
- Recipient queue coverage through a single late reply — [`Runner.lateReply_creationCoveredRecipient`](lean/Spec/Runner/TimestampCoverage.lean)
- Recipient queue coverage through a prefix of replies — [`Runner.replyFold_prefix_creationCoveredRecipient`](lean/Spec/Runner/TimestampCoverage.lean)
- Recipient queue coverage across transport — [`Runner.prepareTransport_creationCoveredRecipient`](lean/Spec/Runner/TimestampCoverage.lean)
- Matching-recipient insertion domain — [`Runner.recipientTimestamps`](lean/Spec/Runner/TimestampCoverage.lean)
- SQL queue timestamp coverage through a row update — [`Runner.MessageRows.creationCoveredRecipient`](lean/Spec/Runner/TimestampCoverage.lean)
- Filtered stored row coverage through a row update — [`Runner.MessageRows.creationCoveredRawRecipient`](lean/Spec/Runner/TimestampCoverage.lean)
- Recipient queue coverage before transport replies — [`Runner.prepareTransport_beforeReplies_creationCoveredRecipient`](lean/Spec/Runner/TimestampCoverage.lean)
- Reachable stored row coverage filtered by recipient — [`Runner.Reachable.raw_recipient_covered`](lean/Spec/Runner/TimestampCoverage.lean)
- Reachable recipient SQL queue coverage — [`Runner.Reachable.recipient_covered`](lean/Spec/Runner/TimestampCoverage.lean)
- Recipient SQL queue coverage under the final history domain — [`Runner.Reachable.recipient_covered_append`](lean/Spec/Runner/TimestampCoverage.lean)
- Insertion timestamp domain — [`Runner.insertionTimestampDomain`](lean/Spec/Runner/TimestampCoverage.lean)
- Journal row update coverage — [`Runner.MessageRows.creationCovered`](lean/Spec/Runner/TimestampCoverage.lean)
- Runner turn coverage — [`Runner.service_creationCovered`](lean/Spec/Runner/TimestampCoverage.lean)
- Reachable queue coverage — [`Runner.Reachable.queued_createdAt_mem`](lean/Spec/Runner/TimestampCoverage.lean)
- Reachable prefix under the full history domain — [`Runner.Reachable.queued_createdAt_mem_append`](lean/Spec/Runner/TimestampCoverage.lean)
- Recipient SQL queue under the full history domain — [`Runner.Reachable.sqlQueue_createdAt_mem_append`](lean/Spec/Runner/TimestampCoverage.lean)

##### Recipient identity and unrelated writes

- Database of each recorded operation — [`Runner.Reachable.message_owners_local`](lean/Spec/Runner/Message/Foreign.lean)
- Stuttering for a different database — [`Runner.Reachable.foreign_advance`](lean/Spec/Runner/Message/Foreign.lean)
- Database and recipient identity — [`Runner.State.recipientKey`](lean/Spec/Runner/Message/Identity.lean)
- Projection of a different recipient in the same database — [`Runner.Reachable.inactive_advance`](lean/Spec/Runner/Message/Inactive.lean)
- Key of each journal entry in a reachable history — [`Runner.Reachable.message_keys_local`](lean/Spec/Runner/Message/Journal.lean)
- Recipient identity across retirement and reopening — [`Runner.LocalJournal.reopen_local`](lean/Spec/Runner/Message/Opening.lean)
- Shared key of a scenario and its entries — [`Runner.LocalEntries`](lean/Spec/Runner/Message/Owners.lean)
- Locality of all recorded message operations — [`Runner.LocalJournal`](lean/Spec/Runner/Message/Owners.lean)
- Locality of the next journal entry — [`Runner.LocalJournal.append`](lean/Spec/Runner/Message/Owners.lean)
- Release and interruption preserve the recipient — [`Runner.LocalJournal.stopNotification_local`](lean/Spec/Runner/Message/Owners.lean)
- Literal continuation preserves the recipient — [`Runner.LocalJournal.advanceNotification_local`](lean/Spec/Runner/Message/Owners.lean)
- Submit-key delivery preserves the recipient — [`Runner.LocalJournal.serviceEnter_local`](lean/Spec/Runner/Message/Owners.lean)
- Inserts addressed to a different recipient — [`Runner.passiveInsert`](lean/Spec/Runner/Message/Passive.lean)
- Concurrent inserts in arrival order — [`Runner.passiveRows`](lean/Spec/Runner/Message/Passive.lean)
- Isolation of other recipients from active reservations — [`Runner.PassiveFields`](lean/Spec/Runner/Message/Passive.lean)
- Consistency of an inactive recipient's queue — [`Runner.Passive`](lean/Spec/Runner/Message/Passive.lean)
- Fresh positive identifiers in the insertion history — [`Runner.ValidInsertions`](lean/Spec/Runner/Message/Passive.lean)
- Accounting preserves other queues — [`Runner.Passive.applyAccounting_passive`](lean/Spec/Runner/Message/Passive.lean)
- Completion preserves other queues — [`Runner.Passive.completeNotification_passive`](lean/Spec/Runner/Message/Passive.lean)
- Appending to another recipient's queue — [`Runner.Passive.insertMessage_passive`](lean/Spec/Runner/Message/Passive.lean)
- Preserve a passive recipient across notification interruption and release — [`Runner.Passive.stopNotification_passive`](lean/Spec/Runner/Message/PassiveNotification.lean)
- Preserve a passive recipient while resolving a PTY write response — [`Runner.Passive.resolveNotificationWrite_passive`](lean/Spec/Runner/Message/PassiveNotification.lean)
- Preserve a passive recipient while advancing an active notification — [`Runner.Passive.advanceNotification_passive`](lean/Spec/Runner/Message/PassiveNotification.lean)
- Preserve a passive recipient through reservation and notification startup — [`Runner.Passive.startNotification_passive`](lean/Spec/Runner/Message/PassiveNotification.lean)
- Queue and reservation invariant for a different recipient — [`Runner.Reachable.passive`](lean/Spec/Runner/Message/PassiveService.lean)

##### Writer exclusion during delivery

- Running owner and open editor path for every active notification — [`Runner.Reachable.notificationLive`](lean/Spec/Runner/Message/Live.lean)
- Separation of manual writes from active notifications — [`Runner.Reachable.notificationIsolated`](lean/Spec/Runner/Message/Live.lean)
- Notification liveness through status publication — [`Runner.finishDirectorStatus_notificationLive`](lean/Spec/Runner/Message/LiveFinish.lean)
- Notification liveness through finish or transport completion — [`Runner.finishPrepared_notificationLive`](lean/Spec/Runner/Message/LiveFinish.lean)
- Notification isolation through finish or transport completion — [`Runner.finishPrepared_notificationIsolated`](lean/Spec/Runner/Message/LiveFinish.lean)
- Writer and transport conditions during notification delivery — [`Runner.NotificationIsolated`](lean/Spec/Runner/Message/LiveIsolation.lean)
- Live runner authority when advancing a notification — [`Runner.advanceNotification_notificationLive`](lean/Spec/Runner/Message/LiveNotification.lean)
- Live runner authority when starting a notification — [`Runner.startNotification_notificationLive`](lean/Spec/Runner/Message/LiveNotification.lean)
- Writer exclusion after a notification write result — [`Runner.resolveNotificationWrite_notificationIsolated`](lean/Spec/Runner/Message/LiveNotificationIsolation.lean)
- Writer exclusion while advancing a notification — [`Runner.advanceNotification_notificationIsolated`](lean/Spec/Runner/Message/LiveNotificationIsolation.lean)
- Writer exclusion on the first notification request — [`Runner.startNotification_notificationIsolated`](lean/Spec/Runner/Message/LiveNotificationIsolation.lean)
- Clear the active notification on stop — [`Runner.stop_notification_none`](lean/Spec/Runner/Message/NotificationClearing.lean)
- Clear the active notification on completion — [`Runner.complete_notification_none`](lean/Spec/Runner/Message/NotificationClearing.lean)
- Entry fields required by a selected accounting request — [`Runner.accountingRequest_entryFields`](lean/Spec/Runner/Message/PendingEntry.lean)
- Prepared reservation and owner for mandatory accounting — [`Runner.accountingRequest_prepareInbox`](lean/Spec/Runner/Message/PendingEntry.lean)
- Clear prepared fence for mandatory accounting — [`Runner.accountingRequest_prepareInbox_unfenced`](lean/Spec/Runner/Message/PendingEntry.lean)
- Running prepared state when entry has no paste closure — [`Runner.accountingRequest_prepareInbox_running`](lean/Spec/Runner/Message/PendingEntry.lean)
- Pending accounting across late replies during the mandatory accounting turn — [`Runner.lateReply_pending_false`](lean/Spec/Runner/Message/PendingLate.lean)
- Fencing, paste closing and status across those late replies — [`Runner.lateReply_entryFields_false`](lean/Spec/Runner/Message/PendingLate.lean)

##### Request identifiers and write attempts

- Fresh request identifiers after transport and inbox preparation — [`Runner.reachable_prepared_frontier`](lean/Spec/Runner/Message/Frontier.lean)
- Fresh request authority identifiers in reachable Runner states — [`Runner.reachable_authorityFrontier`](lean/Spec/Runner/Message/Frontier.lean)
- Message projection of issued literals and their host responses — [`Runner.advanceNotification_issued_advance`](lean/Spec/Runner/Message/IssueProjection.lean)
- Causal request order for message writes — [`Runner.MessageWriteOrder`](lean/Spec/Runner/Message/LineageFresh.lean)
- Freshness of a preview attempt at the next occurrence — [`Runner.MessageWriteOrder.freshPreview`](lean/Spec/Runner/Message/LineageFresh.lean)
- Staging a fresh preview with no prior effective write — [`Runner.MessageFresh.stagePreview`](lean/Spec/Runner/Message/LineageFresh.lean)
- Preservation of message write order through reopen — [`Runner.MessageFresh.reopen`](lean/Spec/Runner/Message/LineageFresh.lean)
- Preservation of message write order through transport preparation — [`Runner.MessageFresh.prepareTransport`](lean/Spec/Runner/Message/LineageFresh.lean)
- Preservation of message write order through inbox preparation — [`Runner.MessageFresh.prepareInbox`](lean/Spec/Runner/Message/LineageFresh.lean)
- Preservation of message write order by a runner step — [`Runner.step_messageFresh`](lean/Spec/Runner/Message/LineageFresh.lean)
- Message write order and attempt bounds in reachable states — [`Runner.Reachable.messageFresh`](lean/Spec/Runner/Message/LineageFresh.lean)
- Lineage of the issued literal and its outstanding request — [`Runner.issuedLiteral_messageLineage`](lean/Spec/Runner/Message/LineageIssue.lean)
- Exact literal dispatch and write history — [`Runner.advanceNotification_lineageIssue`](lean/Spec/Runner/Message/LineageIssue.lean)
- Initial notification attempt lineage — [`Runner.startPart_messageLineage`](lean/Spec/Runner/Message/LineageIssue.lean)
- Retained literal request authority through later queue insertions — [`Runner.State.literalAuthority`](lean/Spec/Runner/Message/Requests.lean)
- Potentially effective syscall results — [`Runner.WriteRecord.possiblyEffective`](lean/Spec/Runner/Write.lean)
- Request-level write-attempt counts — [`Runner.countAttempts`](lean/Spec/Runner/Write.lean)

##### Frame and event order

- Ordinary write exclusion during transport preparation — [`Runner.Frame.prepareTransport_ordinary`](lean/Spec/Runner/FrameEffects.lean)
- Ordinary write exclusion during inbox preparation — [`Runner.Frame.prepareInbox_ordinary`](lean/Spec/Runner/FrameEffects.lean)
- Ordinary write exclusion during shutdown — [`Runner.Frame.shutdown_ordinary`](lean/Spec/Runner/FrameEffects.lean)
- Ordinary input invocation and write projection — [`Runner.Frame.InputFactor`](lean/Spec/Runner/FrameEnd.lean)
- Input and log framing of the inbox decision — [`Runner.Frame.EndFactor`](lean/Spec/Runner/FrameEnd.lean)
- Ordinary projection on mandatory accounting turns — [`Runner.Frame.serviceMandatory_factor`](lean/Spec/Runner/FrameEnd.lean)
- Ordinary projection on ordinary inbox turns — [`Runner.Frame.serviceInbox_factor`](lean/Spec/Runner/FrameEnd.lean)
- Input state selected by the pre-service phases — [`Runner.Frame.evaluationInput`](lean/Spec/Runner/FrameEnd.lean)
- Final input state after status publication — [`Runner.Frame.EvaluationFactor`](lean/Spec/Runner/FrameEnd.lean)
- Composition of transport, inbox servicing and status publication — [`Runner.Frame.service_factor`](lean/Spec/Runner/FrameEnd.lean)
- Ordinary write and request projection for a public Runner transition — [`Runner.Frame.evaluate_factor`](lean/Spec/Runner/FrameEnd.lean)
- Specify the state required by an installed notification — [`Runner.NotificationLive`](lean/Spec/Runner/Message/ActiveTransport.lean)
- Preserve installed-notification liveness through transport — [`Runner.prepareTransport_notificationLive`](lean/Spec/Runner/Message/ActiveTransport.lean)
- Project active transport through reopening, inserts and chronological replies — [`Runner.activeTransport`](lean/Spec/Runner/Message/ActiveTransport.lean)
- Consumption of one chronological PTY reply — [`Runner.replyFoldStep`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- State after new messages and before late replies — [`Runner.beforeTransportReplies`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- Ordered replies and their message effects — [`Runner.prepareTransport_replyFold`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- Derive message lineage from a correlated late reply — [`Runner.lateReply_lineage`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- Preserve message lineage across every chronological prefix of late replies — [`Runner.replyFold_prefix_lineage`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- Compose projection steps at their exact reply-prefix states — [`Runner.replyFold_projection`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- Carry lineage from the prepared pre-reply state through transport — [`Runner.prepareTransport_replyLineage`](lean/Spec/Runner/Message/LineageReplyFold.lean)
- Recipient state across a forwarded manual write — [`Runner.forwardHuman_advance`](lean/Spec/Runner/Message/Reachable.lean)
- Preparation of the next inbox decision — [`Runner.prepareInbox_advance`](lean/Spec/Runner/Message/Reachable.lean)
- Insertion and reply processing before an inbox decision — [`Runner.prepareTransport_advance`](lean/Spec/Runner/Message/Reachable.lean)
- Publication and failure after the delivery decision — [`Runner.finishPrepared_advance`](lean/Spec/Runner/Message/Reachable.lean)
- Ordinary input extends the unrelated write history — [`Runner.serviceOrdinary_advance`](lean/Spec/Runner/Message/Reachable.lean)
- Mandatory accounting followed by ordinary input — [`Runner.serviceMandatory_advance`](lean/Spec/Runner/Message/Reachable.lean)
- Message trace composition across a concrete turn — [`Runner.step_advance_compose`](lean/Spec/Runner/Message/Reachable.lean)
- Induction with the actual prior reachable history — [`Runner.Reachable.message_projection_of_step`](lean/Spec/Runner/Message/Reachable.lean)

##### Reservation and write identity

- The submit key request for an occupied part — [`Runner.enterProjectionRequest`](lean/Spec/Runner/Message/Keys.lean)
- Previously counted write group — [`Runner.firstMessageEffect_none_of_seen`](lean/Spec/Runner/Message/Keys.lean)
- Paste cleanup reply projection — [`Runner.resolveClosing_advance`](lean/Spec/Runner/Message/Keys.lean)
- Paste cleanup service projection — [`Runner.serviceClosing_advance`](lean/Spec/Runner/Message/Keys.lean)
- Composer submit reply projection — [`Runner.resolveEnter_advance`](lean/Spec/Runner/Message/Keys.lean)
- Composer submit service projection — [`Runner.serviceEnter_advance`](lean/Spec/Runner/Message/Keys.lean)
- Address of the next part in the frozen reservation — [`Runner.State.previewPart`](lean/Spec/Runner/Message/Lineage.lean)
- Earlier effective writes in the same attempt — [`Runner.State.previewSeen`](lean/Spec/Runner/Message/Lineage.lean)
- Literal bytes and remaining offset attached to a request — [`Runner.LiteralPin`](lean/Spec/Runner/Message/Lineage.lean)
- Field equalities that preserve notification authority — [`Runner.LineageFrame`](lean/Spec/Runner/Message/Lineage.lean)
- Transport of notification authority through an unrelated update — [`Runner.MessageLineage.reframe`](lean/Spec/Runner/Message/Lineage.lean)
- Removal of answered requests from the outstanding set — [`Runner.MessageLineage.filterAwaiting`](lean/Spec/Runner/Message/Lineage.lean)
- Initial reservation and write history — [`Runner.create_messageLineage`](lean/Spec/Runner/Message/Lineage.lean)
- Message request, reservation and attempt lineage — [`Runner.MessageLineage`](lean/Spec/Runner/Message/Lineage.lean)
- Reservation identity through housekeeping — [`Runner.serviceHousekeeping_messageLineage`](lean/Spec/Runner/Message/LineageAdmin.lean)
- Message write evidence through ordinary input service — [`Runner.serviceOrdinary_messageLineage`](lean/Spec/Runner/Message/LineageAdmin.lean)
- Administrative ingestion preserves message lineage — [`Runner.ingest_messageLineage`](lean/Spec/Runner/Message/LineageAdmin.lean)
- Existing and newly offered rows in the insertion fold — [`Runner.foldl_insertMessage_append_subset`](lean/Spec/Runner/Message/LineageInsert.lean)
- Coverage of creation timestamps through the insertion fold — [`Runner.foldl_insertMessage_creationCovered`](lean/Spec/Runner/Message/LineageInsert.lean)
- Attempt identity for a delayed key response — [`Runner.KeyReplyLineage`](lean/Spec/Runner/Message/LineageKeys.lean)
- Key response attributed to the original attempt — [`Runner.KeyReplyLineage.project`](lean/Spec/Runner/Message/LineageKeys.lean)
- Closing replies for previously observed write attempts — [`Runner.resolveClosing_lineage_advance`](lean/Spec/Runner/Message/LineageKeys.lean)
- Submit replies for previously observed write attempts — [`Runner.resolveEnter_lineage_advance`](lean/Spec/Runner/Message/LineageKeys.lean)
- Stable write history after appending an already-counted record — [`Runner.messageAttemptSeen_append_existing`](lean/Spec/Runner/Message/LineageKeys.lean)
- Outstanding cleanup or submit reply evidence — [`Runner.MessageLineage.keyReply`](lean/Spec/Runner/Message/LineageKeys.lean)
- Lineage through a cleanup reply — [`Runner.resolveClosing_lineage`](lean/Spec/Runner/Message/LineageKeys.lean)
- Lineage through a submit reply — [`Runner.resolveEnter_lineage`](lean/Spec/Runner/Message/LineageKeys.lean)
- Lineage through cleanup service — [`Runner.serviceClosing_lineage`](lean/Spec/Runner/Message/LineageKeys.lean)
- Lineage through submit service — [`Runner.serviceEnter_lineage`](lean/Spec/Runner/Message/LineageKeys.lean)
- Cleanup service projection from the lineage invariant — [`Runner.serviceClosing_lineage_advance`](lean/Spec/Runner/Message/LineageKeys.lean)
- Submit service projection from the lineage invariant — [`Runner.serviceEnter_lineage_advance`](lean/Spec/Runner/Message/LineageKeys.lean)
- Preservation of request identity when staging a preview — [`Runner.startNotification_messageLineage`](lean/Spec/Runner/Message/LineageReserve.lean)
- Agreement of staging and reservation with projected events — [`Runner.startNotification_supported`](lean/Spec/Runner/Message/LineageReserve.lean)
- Write identity after a recorded notification response — [`Runner.notificationRecord_lineage`](lean/Spec/Runner/Message/LineageResolve.lean)
- Literal reply preserves message lineage — [`Runner.resolveNotificationWrite_lineage`](lean/Spec/Runner/Message/LineageResolve.lean)

##### Notification service

- Capture the prepared state for each automatic Enter — [`Runner.WriteBoundary.enterIssue`](lean/Spec/Runner/WriteBoundary/EnterIssue.lean)
- Transaction phase, SQLite result, autocommit and rollback evidence — [`Runner.AccountingObservation.classify`](lean/Spec/Runner/Types.lean)
- Accounting action for a confirmed, lost or absent response — [`Runner.Response.accountingDecision`](lean/Spec/Runner/Types.lean)

- Exact prepared state, due record, request ID and bytes at issuance — [`Runner.WriteBoundary.Issue`](lean/Spec/Runner/WriteBoundary.lean)
- PTY request effect for an issued write — [`Runner.WriteBoundary.Issue.effect`](lean/Spec/Runner/WriteBoundary.lean)
- Notification literal and automatic Enter effect filter — [`Runner.WriteBoundary.notificationEffect`](lean/Spec/Runner/WriteBoundary.lean)
- Request-correlated raw boundary observation — [`Runner.WriteBoundary.Receipt`](lean/Spec/Runner/WriteBoundary.lean)
- Original owner and placement or Director session — [`Runner.WriteBoundary.Registration`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Channel, message target and original attempt number — [`Runner.WriteBoundary.AttemptKey`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Registered bindings and saved literal anchors — [`Runner.WriteBoundary.Ledger`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Ledger initialized from a registered state and binding — [`Runner.WriteBoundary.Ledger.openFor`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Checked final state, emitted effects and carried ledger — [`Runner.WriteBoundary.CheckedTurn`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Actual pre-request checkpoint for a notification literal — [`Runner.WriteBoundary.literalIssue`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Ordered write checkpoints from the Runner transport, inbox and service phases — [`Runner.WriteBoundary.issued`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Exact request correlation and consumption of the syscall drain — [`Runner.WriteBoundary.validateIssue`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Boundary grants for every issued notification write — [`Runner.WriteBoundary.ValidatedIssues`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Runner turn checked against the measured write receipts — [`Runner.WriteBoundary.checkTurn`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- A checked turn proves the Runner step, exact notification effects and every grant — [`Runner.WriteBoundary.checkTurn_validated`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- A checked turn yields the concrete Runner step — [`Runner.WriteBoundary.checkTurn_step`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Checked turn replay with the carried registration and attempt ledger — [`Runner.WriteBoundary.replay`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Checked replay yields the corresponding concrete Runner trace — [`Runner.WriteBoundary.replay_trace`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Project automatic Enter requests and their pre-request context — [`Runner.WriteBoundary.enterIssue_effects`](lean/Spec/Runner/WriteBoundary/EnterIssue.lean)
- Recover the exact input state and due decision for an Enter issue — [`Runner.WriteBoundary.enterIssue_context`](lean/Spec/Runner/WriteBoundary/EnterIssue.lean)
- Planning replay with an inherited tentative plan — [`Runner.Planning.replayFrom`](lean/Spec/Runner/Planning.lean)
- Executable planning history with final state and effects — [`Runner.Planning.run`](lean/Spec/Runner/Planning.lean)
- Runner execution behind the planning history — [`Runner.Planning.run_runner`](lean/Spec/Runner/Planning.lean)
- Observation trace with inherited planning state — [`Runner.Planning.TraceFrom`](lean/Spec/Runner/Planning.lean)
- Runner execution behind an inherited planning observation — [`Runner.Planning.TraceFrom.runner_trace`](lean/Spec/Runner/Planning.lean)
- Planning states reached from the initial runner — [`Runner.Planning.Reachable`](lean/Spec/Runner/Planning.lean)
- Runner reachability of a planning state — [`Runner.Planning.Reachable.runner`](lean/Spec/Runner/Planning.lean)
- Strict planning observation check — [`Runner.Planning.checkStrict`](lean/Spec/Runner/Planning.lean)
- Planning trace from a successful strict observation check — [`Runner.Planning.checkStrict_traceFrom`](lean/Spec/Runner/Planning.lean)

- Bounded notification planning and actual runner effects — [`Runner.Planning.evaluate`](lean/Spec/Runner/Planning.lean)
- Replay of planning yields, holds and admission — [`Runner.Planning.replay`](lean/Spec/Runner/Planning.lean)
- Raw planning observations — [`Runner.Planning.Trace`](lean/Spec/Runner/Planning.lean)
- Runner history behind planning observations — [`Runner.Planning.Trace.runner_trace`](lean/Spec/Runner/Planning.lean)
- Runner observation check for a planning trace — [`Runner.Planning.Trace.runner_check`](lean/Spec/Runner/Planning.lean)

- Apply size reports only when the PTY dimensions change — [`Runner.observedResize`](lean/Spec/Runner.lean)
- Require new child output after resize — [`Runner.resizeOutputCurrent`](lean/Spec/Runner.lean)
- Release an ordinary barrier after confirmed editor clearance — [`Runner.ordinaryBarrierCleared`](lean/Spec/Runner.lean)
- Pinned member placement or Director session binding — [`Runner.WriteBoundary.Binding`](lean/Spec/Runner/WriteBoundary.lean)
- Editor, keyboard, pointer, submission and resize generations — [`Runner.WriteBoundary.Activity`](lean/Spec/Runner/WriteBoundary.lean)
- Saved registration, transport activity, framing and attempt deadline — [`Runner.WriteBoundary.Anchor`](lean/Spec/Runner/WriteBoundary.lean)
- SQLite transaction begin mode — [`Runner.WriteBoundary.TransactionMode`](lean/Spec/Runner/WriteBoundary.lean)
- Ownership, registration, reservation rows and blockers inside the transaction — [`Runner.WriteBoundary.Transaction`](lean/Spec/Runner/WriteBoundary.lean)
- Timed final keyboard and child reads bound to the drain — [`Runner.WriteBoundary.Readiness`](lean/Spec/Runner/WriteBoundary.lean)
- Raw observations for one attempted syscall — [`Runner.WriteBoundary.Evidence`](lean/Spec/Runner/WriteBoundary.lean)
- Failed notification write conditions — [`Runner.WriteBoundary.Failure`](lean/Spec/Runner/WriteBoundary.lean)
- Exact reserved head, pinned bytes and current editor for a literal — [`Runner.WriteBoundary.validateLiteral`](lean/Spec/Runner/WriteBoundary.lean)
- Transaction and readiness checks for a notification literal or automatic Enter — [`Runner.WriteBoundary.validate`](lean/Spec/Runner/WriteBoundary.lean)
- Consume the drain at the authorized syscall boundary — [`Runner.WriteBoundary.consume`](lean/Spec/Runner/WriteBoundary.lean)
- A successful boundary consumes its drain proof — [`Runner.WriteBoundary.consume_clears_drain`](lean/Spec/Runner/WriteBoundary.lean)
- A second use of the same drain fails — [`Runner.WriteBoundary.consume_once`](lean/Spec/Runner/WriteBoundary.lean)

- Defer a fresh reservation while planning yields — [`Runner.freshNotificationPlan`](lean/Spec/Runner.lean)

- Validated literal reply matches completion and stop transitions — [`Runner.resolveNotificationWrite_validated_advance`](lean/Spec/Runner/Message/Active.lean)
- Recorded request authority supplies the literal transition — [`Runner.resolveNotificationWrite_authorized_advance`](lean/Spec/Runner/Message/Active.lean)
- Late literal reply uses the original pinned request — [`Runner.lateLiteral_advance`](lean/Spec/Runner/Message/Active.lean)
- Inbox service preserves message lineage and advances the message projection — [`Runner.serviceInbox_supported`](lean/Spec/Runner/Message/ActiveInbox.lean)
- Notification branch decomposition — [`Runner.advanceNotification_cases`](lean/Spec/Runner/Message/Dispatch.lean)
- State after Enter and ordinary input service — [`Runner.inboxAfterOrdinary`](lean/Spec/Runner/Message/LineageService.lean)
- Lineage premises for notification admission and continuation — [`Runner.InboxNotificationLineage`](lean/Spec/Runner/Message/LineageService.lean)
- Lineage through mandatory accounting — [`Runner.serviceMandatory_messageLineage`](lean/Spec/Runner/Message/LineageService.lean)
- Lineage through inbox service — [`Runner.serviceInbox_messageLineage`](lean/Spec/Runner/Message/LineageService.lean)
- Lineage through Director status preparation — [`Runner.beginDirectorStatus_messageLineage`](lean/Spec/Runner/Message/LineageService.lean)
- Lineage through status publication or transport failure — [`Runner.finishPrepared_messageLineage`](lean/Spec/Runner/Message/LineageService.lean)
- Lineage through the service turn — [`Runner.service_messageLineage`](lean/Spec/Runner/Message/LineageService.lean)
- Literal-result journal step with actual request-time authority — [`Runner.literalJournal_advance`](lean/Spec/Runner/Message/Literal.lean)
- Notification write record with queue and phase preservation — [`Runner.notificationRecord_advance`](lean/Spec/Runner/Message/Literal.lean)
- Pinned request and admissible result advance the literal — [`Runner.activeWrite_advance_valid`](lean/Spec/Runner/Message/Literal.lean)
- Concrete literal reply composes recording and termination branches — [`Runner.resolveNotificationWrite_advance`](lean/Spec/Runner/Message/Literal.lean)
- Active notification operation projects and preserves lineage — [`Runner.advanceNotification_supported`](lean/Spec/Runner/Message/Supported.lean)
- Freshly staged notification part projects and preserves lineage — [`Runner.startPart_supported`](lean/Spec/Runner/Message/Supported.lean)

##### Message views and attempt counts

- Earlier effective writes for a part and request group — [`Runner.messageAttemptSeen`](lean/Spec/Runner/MessagingProjection.lean)
- Recipient view inside the current database — [`Runner.MessageProjection.view_local`](lean/Spec/Runner/MessagingProjection.lean)
- Request-time owner and lock observation — [`Runner.RequestAuthority.messageObservation`](lean/Spec/Runner/MessagingProjection.lean)
- Queue and phase at a journal boundary — [`Runner.MessageProjection.microstepView`](lean/Spec/Runner/MessagingProjection.lean)
- Event from one operation and its prior write history — [`Runner.MessageProjection.eventsAt`](lean/Spec/Runner/MessagingProjection.lean)
- Abstract events in reverse chronological order — [`Runner.MessageProjection.events`](lean/Spec/Runner/MessagingProjection.lean)
- Request-time reservation validation across queue appends — [`Runner.RequestAuthority.matches_after_inserts`](lean/Spec/Runner/MessagingProjection.lean)
- Fixed timestamp domain for a complete message journal — [`Runner.messageTimestampDomain`](lean/Spec/Runner/MessagingProjection.lean)
- Coverage of each journal entry's creation timestamps — [`Runner.messageTimestamp_covered`](lean/Spec/Runner/MessagingProjection.lean)
- Request target matching — [`Runner.messageTarget`](lean/Spec/Runner/MessagingProjection.lean)
- First possible write in an attempt — [`Runner.firstMessageEffect`](lean/Spec/Runner/MessagingProjection.lean)
- Effect of appending one raw write record — [`Runner.message_count_append`](lean/Spec/Runner/MessagingProjection.lean)
- Rank-projected queue and phase — [`Runner.MessageView.ofRows`](lean/Spec/Runner/MessagingProjection.lean)
- Queue and phase projection from Runner state — [`Runner.MessageProjection.view`](lean/Spec/Runner/MessagingProjection.lean)
- Journal projection into the retained model — [`Runner.messaging_projection`](lean/Spec/Runner/MessagingProjection.lean)
- Agreement between journal and syscall attempt counts — [`Runner.messaging_attempt_count`](lean/Spec/Runner/MessagingProjection.lean)
- Request-level attempt bound from the journal — [`Runner.at_most_one_message_attempt`](lean/Spec/Runner/MessagingProjection.lean)

##### Changes to a reservation

- First potentially effective write of a part — [`Runner.MessageProjection.first_write_move`](lean/Spec/Runner/MessagingProjection.lean)
- Projected transition for committed or ambiguous accounting — [`Runner.MessageProjection.account_move`](lean/Spec/Runner/MessagingProjection.lean)
- Retirement of a reservation after ownership ends — [`Runner.MessageProjection.retire_move`](lean/Spec/Runner/MessagingProjection.lean)
- Continuation within a pinned attempt — [`Runner.MessageMove.writeSuffix`](lean/Spec/Runner/MessagingProjection.lean)
- Projection of durable part progress — [`Runner.MessageMove.account`](lean/Spec/Runner/MessagingProjection.lean)
- Release after zero progress — [`Runner.MessageMove.release`](lean/Spec/Runner/MessagingProjection.lean)
- Uncertainty after possible progress — [`Runner.MessageMove.interrupt`](lean/Spec/Runner/MessagingProjection.lean)
- Restart after verified retirement — [`Runner.MessageMove.restart`](lean/Spec/Runner/MessagingProjection.lean)
- Accounting retry under storage contention — [`Runner.MessageMove.contention`](lean/Spec/Runner/MessagingProjection.lean)
- Projection of a concrete reservation — [`Runner.MessageProjection.reserve_move`](lean/Spec/Runner/MessagingProjection.lean)
- Abstract message microstep — [`Runner.MessageMove`](lean/Spec/Runner/MessagingProjection.lean)
- Committed insert microstep — [`Runner.MessageMove.insert`](lean/Spec/Runner/MessagingProjection.lean)
- Unrelated insert microstep — [`Runner.MessageMove.insertOther`](lean/Spec/Runner/MessagingProjection.lean)
- Reservation microstep — [`Runner.MessageMove.reserve`](lean/Spec/Runner/MessagingProjection.lean)
- First write microstep — [`Runner.MessageMove.writeFirst`](lean/Spec/Runner/MessagingProjection.lean)
- Literal completion microstep — [`Runner.MessageMove.complete`](lean/Spec/Runner/MessagingProjection.lean)
- Verified retirement microstep — [`Runner.MessageMove.retire`](lean/Spec/Runner/MessagingProjection.lean)

##### Projection across journal entries

- Unchanged recipient state and write records — [`Runner.MessageProjection.Advance.frame`](lean/Spec/Runner/MessagingProjection.lean)
- Empty view across a step in another database — [`Runner.MessageProjection.Advance.foreign`](lean/Spec/Runner/MessagingProjection.lean)
- Concrete reservation extends the projected journal — [`Runner.reserveJournal_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Effect correspondence over consecutive operations — [`Runner.MessageSegment`](lean/Spec/Runner/MessagingProjection.lean)
- Extending the complete journal — [`Runner.MessageJournal.appendSegment`](lean/Spec/Runner/MessagingProjection.lean)
- Composition of consecutive segments — [`Runner.MessageSegment.concat`](lean/Spec/Runner/MessagingProjection.lean)
- Agreement between projected state and history — [`Runner.MessageProjection.Valid`](lean/Spec/Runner/MessagingProjection.lean)
- Agreement across one concrete transition — [`Runner.MessageProjection.Advance`](lean/Spec/Runner/MessagingProjection.lean)
- An unchanged state — [`Runner.MessageProjection.Advance.refl`](lean/Spec/Runner/MessagingProjection.lean)
- Composition of concrete transitions — [`Runner.MessageProjection.Advance.trans`](lean/Spec/Runner/MessagingProjection.lean)
- Writes outside the message protocol — [`Runner.MessageProjection.Advance.unrelated`](lean/Spec/Runner/MessagingProjection.lean)
- Projection of the newly created runner — [`Runner.MessageProjection.initial`](lean/Spec/Runner/MessagingProjection.lean)
- Preservation of history agreement — [`Runner.MessageProjection.Advance.valid`](lean/Spec/Runner/MessagingProjection.lean)
- Extending the projection by one operation — [`Runner.journal_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Write records outside the recipient queue — [`Runner.MessageSegment.unrelatedRecords`](lean/Spec/Runner/MessagingProjection.lean)
- Event extraction across journal appends — [`Runner.MessageProjection.events_append`](lean/Spec/Runner/MessagingProjection.lean)
- Projection of a single concurrent insert — [`Runner.insertMessage_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Projection of a batch of concurrent inserts — [`Runner.insertMessages_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Projection of a crash — [`Runner.crashJournal_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Induction from a concrete Runner step projection — [`Runner.MessageProjection.reachable_of_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Concrete non-first write observation — [`Runner.recordWrite_stutter`](lean/Spec/Runner/MessagingProjection.lean)
- Concrete Runner creation projection — [`Runner.create_projects`](lean/Spec/Runner/MessagingProjection.lean)
- Concrete insert branch projection — [`Runner.insertMessage_projects`](lean/Spec/Runner/MessagingProjection.lean)
- Message projection journal — [`Runner.MessageJournal`](lean/Spec/Runner/MessagingProjection.lean)

##### Runner obligations

- Reservation consistency through inbox work — [`Runner.inbox_coherent`](lean/Spec/Runner/Coherence.lean)
- Reservation consistency through required accounting — [`Runner.mandatory_coherent`](lean/Spec/Runner/Coherence.lean)
- Preview exclusion while settling ordinary input — [`Runner.ordinaryBlocksPreview`](lean/Spec/Runner.lean)
- Request boundary and retained state on process loss — [`Runner.finishProcessLoss`](lean/Spec/Runner.lean)
- Settlement of outstanding ordinary receipts in queue order — [`Runner.shutdownOrdinary`](lean/Spec/Runner.lean)
- Monotonic request numbering across shutdown receipt transactions — [`Runner.shutdownOrdinary_occurrence`](lean/Spec/Runner.lean)
- Orderly completion, reservation retirement and exit effects — [`Runner.shutdown`](lean/Spec/Runner.lean)
- Projection of a possibly effective manual key after process loss — [`Runner.abandonKey_advance`](lean/Spec/Runner/Message/Keys.lean)
- Attribution of the closing or submit key to the original attempt — [`Runner.abandonKey_lineage`](lean/Spec/Runner/Message/LineageKeys.lean)

- Ordinary request effects at process loss — [`Runner.Frame.finishProcessLoss_ordinary`](lean/Spec/Runner/FrameEffects.lean)
- Message projection through a lost process — [`Runner.finishProcessLoss_advance`](lean/Spec/Runner/Message/Restart.lean)
- Projection for the active recipient after loss — [`Runner.finishProcessLoss_active_advance`](lean/Spec/Runner/Message/ActiveRestart.lean)
- Preservation of other recipients at process loss — [`Runner.Passive.finishProcessLoss_passive`](lean/Spec/Runner/Message/PassiveRestart.lean)
- Reservation history through process loss — [`Runner.finishProcessLoss_lineage`](lean/Spec/Runner/Message/LineageRestart.lean)
- Possible write from the last authorized notification request — [`Runner.abandonNotificationWrite_authorized_advance`](lean/Spec/Runner/Message/IssueProjection.lean)

- Runner turn and ordered notification write receipts — [`Runner.Checked.Turn`](lean/Spec/Runner/Checked.lean)
- Planner progress and write authority — [`Runner.Checked.State`](lean/Spec/Runner/Checked.lean)
- Registered owners at creation — [`Runner.Checked.start`](lean/Spec/Runner/Checked.lean)
- Joint planning and write validation — [`Runner.Checked.run`](lean/Spec/Runner/Checked.lean)
- Agreement on the final runner state and all effects — [`Runner.Checked.run_checked`](lean/Spec/Runner/Checked.lean)
- Inherited prefixes validated from creation — [`Runner.Checked.Reachable`](lean/Spec/Runner/Checked.lean)
- Projection to the runner history — [`Runner.Checked.Reachable.runner`](lean/Spec/Runner/Checked.lean)
- Executable observation and planning decisions — [`Runner.Checked.replay`](lean/Spec/Runner/Checked.lean)
- Comparison with the supplied observation — [`Runner.Checked.check`](lean/Spec/Runner/Checked.lean)
- Runner acceptance from a validated prefix — [`Runner.Checked.Accepts`](lean/Spec/Runner/Checked.lean)
- Extension through all accepted turns — [`Runner.Checked.Accepts.history`](lean/Spec/Runner/Checked.lean)

- Inherited histories — [`Runner.Reachable`](lean/Spec/Runner.lean)
- Extension of inherited histories — [`Runner.Reachable.extend_trace`](lean/Spec/Runner.lean)
- Invocation start and reattachment — [`Runner.Start`](lean/Spec/Runner.lean)
- Composed observation and status — [`Runner.Observation`](lean/Spec/Runner.lean)
- Per-turn decision — [`Runner.evaluate`](lean/Spec/Runner.lean)
- Runner step relation — [`Runner.step`](lean/Spec/Runner.lean)
- Successor existence — [`Runner.step_exists`](lean/Spec/Runner.lean)
- Runner history evaluation — [`Runner.run`](lean/Spec/Runner.lean)
- Runner history relation — [`Runner.Trace`](lean/Spec/Runner.lean)
- Effect, status and visible state comparison for the underlying transitions — [`Runner.check`](lean/Spec/Runner.lean)
- Transition witnesses used by the protocol proofs — [`Runner.Accepts`](lean/Spec/Runner.lean)
- Literal pending-accounting observations — [`Runner.Witness.pendingAccounting`](lean/Spec/Runner.lean)
- Reachability of the accounting witness start — [`Runner.Witness.pendingAccounting_start`](lean/Spec/Runner.lean)
- Omitted accounting request mutation — [`Runner.Witness.withoutAccounting`](lean/Spec/Runner.lean)
- Ordered runner effects — [`Runner.Effect`](lean/Spec/Runner/Types.lean)

### 9.2 Terminal conformance vectors

The [ordered terminal vectors](terminal-vectors.json) contain read boundaries, resize operations and expected observations. The [replay driver](lean/check/Replay.lean) supplies their bytes to the checker.

- Ordered terminal vector validation and replay — [`Evidence.checkVectors`](lean/Spec/Vectors.lean)

### 9.3 Detection conformance

The [native recordings](../assets/conformance/screens/) pair captured terminal data with observations and measurements. The replay and citation entries below describe how the two sides are compared.

- Backend registry and citations — [`Evidence.Screens.decodeCorpus`](lean/Spec/Screens.lean)
- Native recording corpus conformance — [`Evidence.checkScreens`](lean/Spec/Screens.lean)

#### Fixture shape

- Native recording validation — [`Evidence.Screens.decodeRecording`](lean/Spec/Screens/Raw.lean)
- Pending wrap as a recorded coordinate — [`Evidence.Screens.pendingWrapCoordinate`](lean/Spec/Screens/Raw.lean)
- Pending wrap beyond physical cells — [`Evidence.Screens.pendingWrapNotCell`](lean/Spec/Screens/Raw.lean)

#### Replay oracle

- Answer requests, focus and continuation gates — [`Evidence.Screens.checkAnswerCitation`](lean/Spec/Screens.lean)

#### Composer measurements

- Measurement record validation — [`Evidence.Screens.decodeClaims`](lean/Spec/Screens/Claims.lean)
- Native editor provenance — [`Evidence.Screens.checkMeasurements`](lean/Spec/Screens/Measurements.lean)
- Operation and Director boundary coverage — [`Evidence.Screens.checkPlanCitations`](lean/Spec/Screens/Measurements.lean)
- Geometry axis and scenario coverage — [`Evidence.Screens.checkGeometryMatrix`](lean/Spec/Screens/Coverage.lean)

#### Notification boundary evidence

- Notification measurement record validation — [`Evidence.Screens.decodeNotificationClaim`](lean/Spec/Screens/Claims.lean)
- Notification size, retained text and part reconstruction — [`Evidence.Screens.checkNotificationCitations`](lean/Spec/Screens/Coverage.lean)
