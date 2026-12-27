# CAFleet — Reimplementation Specification

## 1. Overview & goals

CAFleet coordinates coding agents in tmux or herdr. A fleet has a Director and its Members. The broker stores their messages, and each attached runner connects the native session to its pane.

[Spec.lean](lean/Spec.lean) is the root of the Lean library. Start with the public contract for your operation and follow its observations and guarantees. Each declaration link gives its fully qualified name and defining file. Run `mise //:proof index` for the full checked declaration listing. Run `mise //:proof` to verify the module graph, guide entries, theorem types and axiom dependencies. The [contributor guide](docs/docs/contributing.md#proofs-and-runtime-tests) explains how to compare the implementation.

### 1.1 Conformance

An execution has a scenario, an initial world, a sequence of turns and an observation. The runner path includes the history inherited at invocation. The CLI path includes arguments, streams, environment and release inputs. Session traces follow extension callbacks and agent notifications in order.

For a runner or planning observation, start at creation with the registered owner bindings. Carry the notification state and the original write results across the inherited prefix. Supply ordered replies and the raw checks for each notification literal and submit request. Both scenarios replay the same turns and require the same effects.

- Operation ownership, host requirements and observable fields — [`Conformance.operationMatches`](lean/Spec/Conformance.lean)
- Rejection of a changed effect list — [`Conformance.runner_rejects_changed_effects`](lean/Spec/Conformance.lean)
- Acceptance of a checked runner trace from a reachable start — [`Conformance.runner_check_iff`](lean/Spec/Conformance.lean)
- Execution traces and observations — [`Conformance.Accepts`](lean/Spec/Conformance.lean)
- Inherited protocol state — [`Conformance.World.Reachable`](lean/Spec/Conformance.lean)
- Extension calls in session order — [`Conformance.extensionTrace`](lean/Spec/Conformance.lean)
- Notification processing and Director actions — [`Conformance.agentTrace`](lean/Spec/Conformance.lean)

## 2. Host requirements

Host observations describe the filesystem, processes, terminal, multiplexer and SQLite environment in which a scenario runs.

- SQLite and operation-specific host requirements — [`Release.hostSupports`](lean/Spec/Release.lean)

## 3. Release inputs

The release version, [shipped skills](assets/skills/), [presets](assets/presets/), [extensions](assets/extensions/) and [database schema](#8-database-schema) accompany the executable. The [publication workflow](.github/workflows/release.yml) identifies the build targets.

- Visible asset files in relative path order — [`Release.collectAssets`](lean/Spec/Release.lean)
- Embedded schema and release asset bytes — [`Release.embed`](lean/Spec/Release.lean)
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

A fleet groups a Director and its Members. Messages join a sender to a recipient. A placement describes a pane, and a run identifies the process that owns a PTY. The [schema](#8-database-schema) gives their storage representation.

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

See [configuration](#68-configuration) for database path and SQLite filename resolution.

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
- Final fleet deletion — [`Broker.deleteFleet`](lean/Spec/Broker.lean)

#### Members

- Pending registration and ordinal advancement — [`Broker.registerMember`](lean/Spec/Broker.lean)
- Concrete placement publication — [`Broker.publishPlacement`](lean/Spec/Broker.lean)
- Ordinary member deregistration — [`Broker.deregisterMember`](lean/Spec/Broker.lean)
- Joined active member lookup — [`Broker.getMember`](lean/Spec/Broker.lean)
- Active roster — [`Broker.listMembers`](lean/Spec/Broker.lean)

#### Messaging

- Read-only message lookup — [`Broker.showMessage`](lean/Spec/Broker.lean)
- Immediate send transaction — [`Broker.sendTransaction`](lean/Spec/Broker.lean)
- Executable selector agreement with SQL — [`Messaging.sqlHead_agrees`](lean/Spec/Queue.lean)
- Queue head and empty queue — [`Messaging.Select`](lean/Spec/Messaging.lean)
- Reservation and accounting histories — [`Messaging.Reachable`](lean/Spec/Messaging.lean)
- Exclusive reservation — [`Messaging.reservation_unique`](lean/Spec/Messaging.lean)
- Attempt bound per message — [`Messaging.at_most_one_attempt`](lean/Spec/Messaging.lean)
- Delivery guarantee for a sent row — [`Messaging.sent_delivered`](lean/Spec/Messaging.lean)

#### Broker errors

- Transaction result and durable branch — [`Broker.finish`](lean/Spec/Broker.lean)
- Rollback preserves rows — [`Broker.rollback_preserves_rows`](lean/Spec/Broker.lean)
- Committed state survives a lost reply — [`Broker.committed_lost_reply_preserves_update`](lean/Spec/Broker.lean)

### 6.3 CLI

Every command follows the same path through argument parsing, validation and dispatch. Commands that share a protocol use one contract. For example, [member prompt](#member-prompt) and [member exec](#member-exec) both use ordinary input dispatch, which binds a request to a run and records its outcome.

- Byte-level command observations and parser variation — [`Cli.acceptsBytes`](lean/Spec/Cli.lean)
- Invocation effects and completion — [`Cli.run`](lean/Spec/Cli.lean)
- Byte argv validation — [`Cli.runBytes`](lean/Spec/Cli.lean)
- Admissible invocation inputs — [`Cli.admissible`](lean/Spec/Cli.lean)
- Required host observations for a transition — [`Cli.Transition.completeEvidence`](lean/Spec/Cli/Execution.lean)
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

- Active roster output — [`Cli.Member.roster`](lean/Spec/Cli/Member.lean)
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

- Common invocation gates and command preparation — [`Cli.prepareDispatch`](lean/Spec/Cli/Core.lean)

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

- Verified Director registration and existing window label — [`Cli.Fleet.create`](lean/Spec/Cli/Fleet.lean)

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
- Verify caller — [`Cli.Fleet.verifyCaller`](lean/Spec/Cli/Fleet.lean)
- Launch and fleet command execution — [`Cli.Fleet.execute`](lean/Spec/Cli/Fleet.lean)

###### Director launch discovery

- Discover — [`Cli.Fleet.discover`](lean/Spec/Cli/Fleet.lean)

##### `fleet list`

- List result — [`Cli.Fleet.listResult`](lean/Spec/Cli/Fleet.lean)

##### `fleet delete`

- Fleet teardown, deregistration and signal handling during cleanup — [`Cli.Fleet.delete`](lean/Spec/Cli/Fleet.lean)

#### `cafleet doctor` — Environment Diagnosis

- Read-only diagnostic command and output completion — [`Cli.Doctor.execute`](lean/Spec/Cli/Doctor.lean)
- Independent diagnostic checks and probe order — [`Cli.Doctor.gather`](lean/Spec/Cli/Doctor.lean)

##### Diagnostic output

Use the same ordered checks for the JSON array and for flat `status name: escaped detail` lines on every terminal and stream.

- Report formatting from one ordered snapshot — [`Cli.Doctor.render`](lean/Spec/Cli/Doctor.lean)

##### Check rows

- Multiplexer, server and caller-pane checks — [`Cli.Doctor.multiplexerChecks`](lean/Spec/Cli/Doctor.lean)
- Backend configuration, executable and installation checks — [`Cli.Doctor.backendChecks`](lean/Spec/Cli/Doctor.lean)
- Native version response decoding — [`Cli.Doctor.parseProbe`](lean/Spec/Cli/Doctor.lean)

###### Member runtime checks

- Runner reply identity and process generation validation — [`Cli.Doctor.validateMemberReply`](lean/Spec/Cli/Doctor.lean)
- Member runtime, geometry and exceptional delivery rows — [`Cli.Doctor.memberChecks`](lean/Spec/Cli/Doctor.lean)
- Strict observation gap cutoff — [`Cli.Doctor.gapExpired`](lean/Spec/Cli/Doctor.lean)

###### Director session checks

- Shared sample freshness, including timestamp validation — [`DirectorStatus.freshAt`](lean/Spec/DirectorStatus.lean)
- Inclusive five-second bound — [`DirectorStatus.freshAt_inclusive`](lean/Spec/DirectorStatus.lean)
- Freshness of a stored sample — [`DirectorStatus.fresh`](lean/Spec/DirectorStatus.lean)
- Live and stored delivery projection — [`DirectorStatus.selectEvidence`](lean/Spec/DirectorStatus.lean)
- Director binding liveness, delivery and sample geometry checks — [`Cli.Doctor.directorChecks`](lean/Spec/Cli/Doctor.lean)

#### `cafleet message` — Message Broker

Resolve `message show` and its nullable `event_id` in one snapshot. Return the receipt fields in order, then the exact `text` and `event_id`. Only the unique event link establishes an association.

- `message send` transaction and `message show` lookup, with output for both operations — [`Cli.messageCommand`](lean/Spec/Cli/Core.lean)
- Requested message lookup and public row decoding — [`Cli.readPublicMessage`](lean/Spec/Cli/Core.lean)

#### `cafleet member` — Member Lifecycle + Pane Interaction

- Member lifecycle, signal deferral and roster commands — [`Cli.Member.execute`](lean/Spec/Cli/Member.lean)
- `member delete` target refresh, recorded run recovery and cleanup before pane close — [`Cli.Member.delete`](lean/Spec/Cli/Member.lean)
- `member show` recorded run, correlated health, unresolved receipts and delivery status — [`Cli.Member.showMember`](lean/Spec/Cli/Member.lean)

##### `member create`

- Creation deadline from layout acquisition through the start acknowledgement — [`Cli.Member.create`](lean/Spec/Cli/Member.lean)
- Requested and resolved permission modes for the registered run — [`Cli.Member.LaunchIntent.encode`](lean/Spec/Cli/Member.lean)

###### Member startup prompt

Generate the fleet, Director, member, backend, database and ready command lines from the registration. Separate the header from the literal body with two LF bytes. Quote a non-default database URL as one shell argument and reject CR or LF before registration.

- Identity header and literal body — [`Cli.Member.renderSpawnPrompt`](lean/Spec/Cli/Member.lean)

###### Creation failure compensation

The [member creation path](#member-create) includes pane, descriptor, process and transaction cleanup through the [runner creation transaction](#runner-boundary-and-creation-transaction).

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

- Capture on the registered server, content rendering and capture time — [`Cli.Control.captureMember`](lean/Spec/Cli/Control.lean)

#### Runtime presentation

- Ordered runtime summary — [`Cli.Control.runtimeValue`](lean/Spec/Cli/Control.lean)

#### Runtime event and input commands

- `event show` verified event and interaction output — [`Cli.Control.eventPresentation`](lean/Spec/Cli/Control.lean)
- `input show` durable receipt output — [`Cli.Control.inputPresentation`](lean/Spec/Cli/Control.lean)
- `input reconcile` idempotence and owner synchronization before settlement — [`Cli.Control.reconcileInput`](lean/Spec/Cli/Control.lean)

#### Permission commands

- Immutable response binding — [`Permission.fixedResponse`](lean/Spec/Permission.lean)
- `permission inspect` and `permission respond` association checks and pinned runner dispatch — [`Cli.Control.permissionCommand`](lean/Spec/Cli/Control.lean)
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

- Result bytes and exact cleaned capture output — [`Formatting.render`](lean/Spec/Formatting.lean)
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

Use the verified event payload as the durable message body. The [notification](#push-notifications) carries its message and sender IDs.

#### ANSI stripping and CR-defrag

- Shared CSI stripping — [`Formatting.stripCsi`](lean/Spec/Formatting.lean)
- Capture cleanup — [`Formatting.stripAnsi`](lean/Spec/Formatting.lean)

#### Formatter helper semantics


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

#### Pane input lock

- Canonical pane and fleet lock paths — [`Multiplexer.Lock.path`](lean/Spec/Multiplexer/Lock.lean)
- Open flags — [`Multiplexer.Lock.openFlags`](lean/Spec/Multiplexer/Lock.lean)
- Check attempt — [`Multiplexer.Lock.checkAttempt`](lean/Spec/Multiplexer/Lock.lean)
- Held descriptor and pathname identity check — [`Multiplexer.Lock.checkBinding`](lean/Spec/Multiplexer/Lock.lean)
- Release failure — [`Multiplexer.Lock.releaseFailure`](lean/Spec/Multiplexer/Lock.lean)
- Member error — [`Multiplexer.Lock.memberError`](lean/Spec/Multiplexer/Lock.lean)
- Wait bound — [`Multiplexer.Lock.waitBound`](lean/Spec/Multiplexer/Lock.lean)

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

#### Push notifications

Send `[cafleet #ID from #SENDER] resume your work if something was running | fetch` for every queued message. If the reference cannot fit, keep the head queued. At selection and immediately before reservation, verify the same message and event association, including absence. A bound record requires the original run database, the correct endpoints and an exact match with the canonical event bytes.

On the original database, run `cafleet message show MESSAGE_ID --json`. Verify the requested ID and both endpoints before handling the body once per database and message ID. For a bound message, use `cafleet event show EVENT_ID --json` to verify the matching link and full payload. Derive the next command from verified facts and current state. Keep failed lookups and mismatches available for recovery.

- Envelope and message identity — [`Agent.parseEnvelope`](lean/Spec/Agent.lean)
- Fetch syntax — [`Agent.parsePreview`](lean/Spec/Agent.lean)

#### Multiplexer context

- Explicit server selector — [`Multiplexer.Server.argv`](lean/Spec/Multiplexer.lean)

#### Fleet window layout

Under the layout lock, verify the registry against live pane geometry and skip windows shared with unrelated panes. Recheck the selected window before splitting. Keep the Director on the left. In ordinal order, refill the shorter eligible overflow stack, choosing left on a tie. Open a right column beside a singleton. A lone stack with several panes accepts vertical growth only. Each stack admits up to eight panes with 14 content rows plus chrome per pane, except that the first pane of an overflow column may use a shorter slot.

- Placement from registry occupancy and live pane geometry — [`Multiplexer.choosePlacement`](lean/Spec/Multiplexer.lean)
- Arithmetic capacity — [`Layout.fits`](lean/Spec/Layout.lean)
- Admission predicate — [`Layout.admits`](lean/Spec/Layout.lean)
- Slot size with pane chrome — [`Layout.slotRows`](lean/Spec/Layout.lean)
- Candidate columns — [`Layout.eligibleSides`](lean/Spec/Layout.lean)
- Column admission — [`Layout.canAdmit`](lean/Spec/Layout.lean)

#### Capture windowing

Widen the requested positive line count to `u64` before adding 1,000 lines of context. Both adapters use the full decimal depth. Capture succeeds after the last output flush.

- Capture args — [`Multiplexer.captureArgs`](lean/Spec/Multiplexer.lean)
- Capture window — [`Multiplexer.captureWindow`](lean/Spec/Multiplexer.lean)

#### Backend operations

- tmux list panes — [`Multiplexer.tmuxListPanes`](lean/Spec/Multiplexer.lean)
- tmux live geometry and pane identities — [`Multiplexer.tmuxLayout`](lean/Spec/Multiplexer.lean)
- tmux equalize — [`Multiplexer.tmuxEqualize`](lean/Spec/Multiplexer.lean)
- herdr live geometry and split tree — [`Multiplexer.Herdr.liveLayout`](lean/Spec/Multiplexer.lean)
- Create plan — [`Multiplexer.Herdr.createPlan`](lean/Spec/Multiplexer.lean)
- Multiplexer request and response correlation — [`Multiplexer.runOperation`](lean/Spec/Multiplexer.lean)
- Read pane context — [`Multiplexer.readPaneContext`](lean/Spec/Multiplexer.lean)
- Read the Director window label and revalidate the pane context — [`Multiplexer.readRegistrationContext`](lean/Spec/Multiplexer.lean)
- Close and restore — [`Multiplexer.closeAndRestore`](lean/Spec/Multiplexer.lean)

#### Member pane creation

- Spawn pane — [`Multiplexer.spawnPane`](lean/Spec/Multiplexer.lean)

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

On failed goal activation, report the original error and the observed recovery outcome. Pause only the generation that failed. Check persisted status after an ambiguous write and report an unreadable status as unknown.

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

##### Detection algorithm

- Typed detector classification from a raw terminal snapshot — [`Detector.inspectFrame`](lean/Spec/Detector.lean)
- Shared episode replay from a raw terminal snapshot — [`Detector.observeFrame`](lean/Spec/Detector.lean)
- Candidate and verified-clear observation deadlines — [`Detector.recheckDue`](lean/Spec/Detector.lean)
- Visible active episode and measured rule identity — [`Detector.measuredInteraction`](lean/Spec/Detector.lean)

- Raw rule regions — [`Detector.rawMatchRegions`](lean/Spec/Detector/Editor.lean)
- Rule selection and conflicts — [`Detector.selectRaw`](lean/Spec/Detector.lean)

##### Fixture replay and expected observation

- Byte replay of a fixture — [`Detector.Screen.decode`](lean/Spec/Detector/Screen.lean)
- Replay observation projection — [`Detector.observe`](lean/Spec/Detector.lean)
- Reconstructed screen observation — [`Detector.observeScreen`](lean/Spec/Detector.lean)
- Required citation subjects — [`Detector.citationSubjects`](lean/Spec/Detector/Registry.lean)
- Admissible citation subjects — [`Detector.admissibleCitation`](lean/Spec/Detector/Registry.lean)

##### Diff sidebar clipping

- Aligned diff panel clipping — [`Detector.Screen.clippedLines`](lean/Spec/Detector/Screen.lean)

##### Executable native plans

- Backend rule and semantic action resolution — [`Permission.Detection.registeredPlan`](lean/Spec/Permission/Detection.lean)
- Exact registered plan validation — [`Permission.Detection.validatePlan`](lean/Spec/Permission/Detection.lean)
- Request-bound answer plans — [`Detector.answerPlans`](lean/Spec/Detector/Registry.lean)
- Applicable native answers — [`Detector.answerMatches`](lean/Spec/Detector.lean)
- Answer choice identifiers — [`Detector.validChoiceId`](lean/Spec/Detector/Registry.lean)
- Literal and submit stages — [`Detector.selectStages`](lean/Spec/Detector/Submission.lean)

##### Measured submission plans and settle intervals

- Acceptance of a checked trace — [`Runner.InterruptedPaste.checked_accepts`](lean/Spec/Runner/Interrupted.lean)
- Interrupted-paste replay checks — [`Runner.InterruptedPaste.checkExamples`](lean/Spec/Runner/Interrupted.lean)
- Existence of the observed successor — [`Runner.InterruptedPaste.checked_successor`](lean/Spec/Runner/Interrupted.lean)
- Submit suppression on every interrupted trace — [`Runner.InterruptedPaste.checked_no_submit`](lean/Spec/Runner/Interrupted.lean)
- Verified prompt and exec submit-key bound — [`Runner.VerifiedSubmit.checked_no_second_enter`](lean/Spec/Runner/Submission.lean)
- Fresh editor observation after submission — [`Runner.verifySubmit`](lean/Spec/Runner/Timing.lean)

###### Submission proof

- Verification by a new interaction after submission — [`Runner.InputService.verifyMeasuredInteraction`](lean/Spec/Runner/InputService.lean)

- Executable boundary checker — [`Runner.VerifiedSubmit.checkCases`](lean/Spec/Runner/Submission.lean)
- Accepted witnesses at the runner entry point — [`Runner.VerifiedSubmit.checked_accepts`](lean/Spec/Runner/Submission.lean)
- 49 ms and 50 ms clearance and retention outcomes — [`Runner.VerifiedSubmit.bare_corroboration`](lean/Spec/Runner/Submission.lean)
- Evaluation at cutoff after earlier acquisition — [`Runner.VerifiedSubmit.acquired_before_cutoff`](lean/Spec/Runner/Submission.lean)
- Fresh observation and clearance — [`Detector.verifySubmission`](lean/Spec/Detector/Submission.lean)

#### Runner boundary and creation transaction

Arm compensation for a committed registration before checking the remaining launch budget. A late return still owns that run. On expiry, roll back the run and member before starting a child.

- Entry checks for creation, attachment and recovery — [`Runtime.initial`](lean/Spec/Runtime.lean)
- Runtime lifecycle, including locked recovery and `Events.databaseOnlyRecovery` — [`Runtime.step`](lean/Spec/Runtime.lean)
- Durable registration and ownership handoff — [`Lifecycle.registrationHandoff`](lean/Spec/Lifecycle.lean)
- Ordered creator and runner handshake — [`Lifecycle.advanceCreation`](lean/Spec/Lifecycle.lean)
- Compensation for owned creation effects — [`Lifecycle.creationCompensation`](lean/Spec/Lifecycle.lean)
- Proof that Start follows concrete placement — [`Lifecycle.startRequiresPublishedPlacement`](lean/Spec/Lifecycle.lean)
- Hidden runner CLI descriptor and handshake — [`Cli.Control.runMember`](lean/Spec/Cli/Control.lean)

#### Terminal transport and lifecycle

- Chronological message and write logs — [`Runner.Frame.LogExtends`](lean/Spec/Runner/Frame.lean)
- Durable runtime observations — [`Runtime.visible`](lean/Spec/Runtime.lean)
- Ordered effects and terminal completion — [`Runtime.runObservation`](lean/Spec/Runtime.lean)
- Reachable runtime history — [`Runtime.Reachable`](lean/Spec/Runtime.lean)
- Composed runtime conformance — [`Runtime.Accepts`](lean/Spec/Runtime.lean)
- Proof that effect omissions change conformance — [`Runtime.rejectsChangedEffects`](lean/Spec/Runtime.lean)
- Proof that a completed runtime trace has no next turn — [`Runtime.noTurnsAfterCompletion`](lean/Spec/Runtime.lean)

##### Screen model facts

- Model dimensions and initialization — [`Terminal.initial`](lean/Spec/Terminal.lean)
- PTY byte reads and ordered observations — [`Terminal.feed`](lean/Spec/Terminal.lean)
- Snapshot contents, modes, cursor and sequence — [`Terminal.snapshot`](lean/Spec/Terminal.lean)
- Valid cell coordinates — [`Terminal.validCell`](lean/Spec/Terminal.lean)
- Cell text and attributes — [`Terminal.cell`](lean/Spec/Terminal.lean)
- Coordinate bounds equivalence — [`Terminal.validCell_iff`](lean/Spec/Terminal.lean)

##### Terminal emulation

- Final screen after a complete read — [`Terminal.feedFinal`](lean/Spec/Terminal.lean)
- Agreement with the observing feed — [`Terminal.feedFinal_eq`](lean/Spec/Terminal.lean)
- Unicode scalar widths — [`Terminal.scalarWidth`](lean/Spec/Terminal.lean)
- Pending wrap before printing — [`Terminal.pendingWrap`](lean/Spec/Terminal.lean)
- Positive-width printing at the pending-wrap position — [`Terminal.pendingWrap_at_last_column`](lean/Spec/Terminal.lean)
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
- Byte forwarding and submit detection — [`OuterInput.forward`](lean/Spec/OuterInput.lean)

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
- Run identity and typed transition validation — [`Events.validateTransition`](lean/Spec/Events.lean)
- Event replay from current associated rows — [`Events.validateRead`](lean/Spec/Events.lean)

##### Input delivery result event

The first result survives reconciliation and recovery. A manual cancellation before dispatch stays silent. An automatic cancellation records its reason, and an interrupted attempt keeps the original stop cause. Commit the submitted result before changing an accepted deferred receipt to a conflicting disposition.

- First immutable delivery result, with its recorded stage and stop cause — [`Events.firstDeliveryResult`](lean/Spec/Events.lean)
- Committed submitted result for an accepted receipt — [`Events.submittedResultCommitted`](lean/Spec/Events.lean)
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

#### Input arbitration and the original native answer

- Input at reopen — [`Runner.Frame.reopen_input`](lean/Spec/Runner/Frame.lean)
- Input at shutdown — [`Runner.Frame.shutdown_input`](lean/Spec/Runner/Frame.lean)
- Input before inbox service — [`Runner.Frame.prepareTransport_input`](lean/Spec/Runner/Frame.lean)
- Ordinary service factor — [`Runner.Frame.serviceOrdinary_factor`](lean/Spec/Runner/Frame.lean)
- Ordinary PTY request projection — [`Runner.Frame.ordinaryRequests`](lean/Spec/Runner/Frame.lean)
- Ordinary PTY record projection — [`Runner.Frame.ordinaryWrites`](lean/Spec/Runner/Frame.lean)
- Service request and record agreement — [`Runner.Frame.service_write_projection`](lean/Spec/Runner/Frame.lean)

##### Input control frames and deadlines

Protocol 3 binds the run, owner epoch and Director in the envelope. Inspect identifies the interaction and event. Respond also carries the request token and one answer. Validate the caller’s expectations before dispatch and the envelope against the live owner before use. Receipt replies carry a status and its input ID, null for `missing` and positive for `present`, `settled` or `retired`. Incompatible frames fail validation. After dispatch, a rejected reply cannot acknowledge the write or authorize a repeat.

- Input and lifecycle request decoding — [`ControlFrame.decodeRequest`](lean/Spec/ControlFrame.lean)
- Request-correlated input and lifecycle replies — [`ControlFrame.decodeReply`](lean/Spec/ControlFrame.lean)
- Ordered shutdown fields and native exit validation — [`ControlFrame.decodeShutdownOutcome`](lean/Spec/ControlFrame.lean)
- Executable control exchange validation — [`ControlFrame.verifyConversation`](lean/Spec/ControlFrame.lean)
- Confirm the shutdown reply against the selected run and cleanup result — [`ControlExchange.checkShutdown`](lean/Spec/ControlExchange.lean)
- Correlate partial socket transfers, service timing, recorded backend, operation identity and reply — [`ControlExchange.run`](lean/Spec/ControlExchange.lean)

##### Bounded input draining

- Replay with intermediate terminal observations — [`Drain.runObserved`](lean/Spec/Drain.lean)

- Turn entry checks — [`Runner.entryAdmissible`](lean/Spec/Runner.lean)
- One submission per available intake opportunity — [`Runner.intakeObserved`](lean/Spec/Runner.lean)
- Ordered outcomes for outstanding and newly issued requests — [`Runner.correlatedResponses`](lean/Spec/Runner.lean)
- Drain trace replay — [`Drain.run`](lean/Spec/Drain.lean)
- Live transport proof validation — [`Drain.validate`](lean/Spec/Drain.lean)

##### Durable input receipts and settlement

- Live receipt query, reconciliation or retirement — [`Runner.ReceiptControl`](lean/Spec/Runner/Types.lean)
- Observed receipt, settlement, retirement or rejection — [`Runner.ReceiptControlResult`](lean/Spec/Runner/Types.lean)

- Reconciliation after owner, writer and attempt checks — [`Runner.InputService.settlementCheck`](lean/Spec/Runner/InputService.lean)

- Operation key, bound identity, durable row and delivery metadata — [`Runner.Receipt`](lean/Spec/Runner/Types.lean)

- Receipt admission and conflict — [`Runner.preflight`](lean/Spec/Runner/Ordinary.lean)
- Durable receipt binding — [`Runner.insertion`](lean/Spec/Runner/Ordinary.lean)
- Release of in-memory authority on teardown — [`Runner.InputService.retire`](lean/Spec/Runner/InputService.lean)
- Receipt and write histories — [`Input.Trace`](lean/Spec/Input.lean)
- Attempt bound per operation — [`Input.atMostOneAttempt`](lean/Spec/Input.lean)
- Settlement and future write authority — [`Input.settledContinuation`](lean/Spec/Input.lean)

##### Delivery method and interaction priority

The [submission plans](#measured-submission-plans-and-settle-intervals) and [message accounting](#message-accounting) entries follow delivery from admission to settlement.

- Message and operational fields across inbox preparation — [`Runner.InboxFields`](lean/Spec/Runner/Message/LineageInbox.lean)
- A running prepared inbox has a running predecessor — [`Runner.InboxFields.running`](lean/Spec/Runner/Message/LineageInbox.lean)
- Recipient preservation when a notification write resolves — [`Runner.Message.Targets.resolveNotificationLocal`](lean/Spec/Runner/Message/TargetsNotification.lean)
- Queue and native plan selection — [`Runner.Delivery.select`](lean/Spec/Runner/Delivery.lean)
- Correlated stage step and finite replay — [`Runner.Delivery.step`](lean/Spec/Runner/Delivery.lean)

##### Runner-owned deferred delivery

A queued reply describes admission even if the receipt has since advanced. Keep the original literal and its FIFO position across an uncertain commit. Resolve ownership and the operation key in a fresh read transaction. Block later automatic input until the outcome is known. Only a fresh eligible turn can write.

- Durable admission recovery, queue position and ownership conflicts — [`Input.resolveDeferredAdmission`](lean/Spec/Input.lean)
- Ordinary write accounting transitions — [`Runner.InputService.AccountingEdit`](lean/Spec/Runner/InputService.lean)
- Independent successor observations — [`Runner.DeferredWitness.check`](lean/Spec/Runner/Deferred.lean)
- Executable deferred witness checks — [`Runner.DeferredWitness.checkAll`](lean/Spec/Runner/Deferred.lean)

##### Immediate attempt failure bookkeeping

- Remaining deadline or bounded bookkeeping reserve — [`Runner.Housekeeping.bookkeepingDeadline`](lean/Spec/Runner/InputService.lean)
- Bookkeeping reserve at the original cutoff proof — [`Runner.Housekeeping.bookkeeping_at_deadline`](lean/Spec/Runner/Housekeeping.lean)
- Preservation of primary failure, stage and durable disposition — [`Runner.Housekeeping.immediateFailure`](lean/Spec/Runner/InputService.lean)

##### Queue housekeeping

- Housekeeping input-state frame — [`Runner.Housekeeping.InputFrame`](lean/Spec/Runner/Housekeeping.lean)
- Keyed replacement of the canceled entry — [`Runner.Housekeeping.replaceEntry`](lean/Spec/Runner/Housekeeping.lean)
- Due blocker and queue checks — [`Runner.Housekeeping.service`](lean/Spec/Runner/Housekeeping.lean)
- Due reads with unavailable observations — [`Runner.Housekeeping.serviceWithoutResponse`](lean/Spec/Runner/Housekeeping.lean)
- Single-snapshot receipt and target validation — [`Runner.Housekeeping.validateSweep`](lean/Spec/Runner/Housekeeping.lean)
- Stored owner, run and placement validation — [`Runner.Housekeeping.validateTarget`](lean/Spec/Runner/Ordinary.lean)

##### Director delivery samples

- Delivery reason priority — [`DirectorStatus.determine`](lean/Spec/DirectorStatus.lean)
- Bounded publication and uncertainty retention — [`DirectorStatus.publish`](lean/Spec/DirectorStatus.lean)

###### Live Director delivery status

- Exact Director delivery state and reason pairs — [`DirectorStatus.validateDelivery`](lean/Spec/DirectorStatus.lean)
- Incremental frame and raw numeric validation — [`DirectorStatus.decodeFrame`](lean/Spec/DirectorStatus.lean)
- Identity and delivery response validation — [`DirectorStatus.decodeReply`](lean/Spec/DirectorStatus.lean)
- Private namespace and database manifest — [`DirectorStatus.validateNamespace`](lean/Spec/DirectorStatus.lean)
- Ownership and identity validation at bind — [`DirectorStatus.validateSocket`](lean/Spec/DirectorStatus.lean)
- Status lifecycle, binding and publication turn — [`DirectorStatus.step`](lean/Spec/DirectorStatus.lean)

##### Recipient PTY delivery

- Literal reply preservation — [`Runner.resolve_literal_coherent`](lean/Spec/Runner/Coherence.lean)
- Reachable reservation coherence — [`Runner.Reachable.reservation_coherent`](lean/Spec/Runner/Coherence.lean)
- Inbox and occupied-slot deadlines — [`Runner.schedule`](lean/Spec/Runner/Timing.lean)
- Fetch reference admission — [`Runner.planNotification`](lean/Spec/Runner/Notification.lean)
- Literal request from the saved offset — [`Runner.ActiveWrite.request`](lean/Spec/Runner/Write.lean)
- Notification admission and fit in verified empty chat — [`Runner.Editor.Inspection.notificationInsertion`](lean/Spec/Runner/Editor.lean)

###### Notification submission and release

Require the staged literal or its verified paste representation before automatic Enter. An editor-affecting input or confirmed content conflict revokes that authority for the notification. After submission, wait for fresh verified empty chat before advancing.

- Resume after observing fresh child output — [`Runner.resizeOutputCurrent_after_child`](lean/Spec/Runner/Resize.lean)

- Commit notification accounting before automatic submission — [`Runner.NotificationTrace.accounting_before_submission`](lean/Spec/Runner/NotificationTrace.lean)
- Verified empty editor after submission — [`Runner.Editor.Inspection.cleared`](lean/Spec/Runner/Editor.lean)

###### Message accounting

- Exactly one zero-wait transaction in a due turn — [`Runner.pending_accounting_exact`](lean/Spec/Runner.lean)
- Required accounting in composed effects — [`Runner.pending_accounting_evaluate`](lean/Spec/Runner.lean)
- Retire a reserved notification after a crash — [`Runner.Crash.notification_crash_retirement`](lean/Spec/Runner/Crash.lean)
- Takeover after a possible notification write — [`Runner.Crash.takeover_reserved_attempt`](lean/Spec/Runner/Crash.lean)
- Required zero-wait accounting request — [`Runner.accountingRequest`](lean/Spec/Runner.lean)
- Accounting outcome and durable rows — [`Runner.applyAccounting`](lean/Spec/Runner.lean)
- Complete write accounting and sent settlement — [`Queue.complete`](lean/Spec/Queue.lean)
- Teardown retirement — [`Queue.retire`](lean/Spec/Queue.lean)

##### Composer diagnostics

- Bounded composer observation record — [`Events.composerDiagnostic`](lean/Spec/Events.lean)

##### Delivery reporting

- Receipt-derived delivery status, method and reason — [`Events.projectDelivery`](lean/Spec/Events.lean)
- Stage after cached observations expire — [`Events.cachedStage`](lean/Spec/Events.lean)

###### Stop cause

- Split-frame and cleanup failure precedence — [`Events.stoppedWriteCause`](lean/Spec/Events.lean)

#### Request-bound permission responses

- Frame, episode and activity binding — [`Permission.Detection.derive`](lean/Spec/Permission/Detection.lean)
- Validation of an expected observation against the raw frame — [`Permission.Detection.validateObservation`](lean/Spec/Permission/Detection.lean)
- Frame-backed permission transition — [`Permission.Detection.step`](lean/Spec/Permission/Detection.lean)
- Authority reconstruction from lifecycle inputs — [`Permission.Detection.replay`](lean/Spec/Permission/Detection.lean)
- Observation and activity invalidation — [`Permission.observe`](lean/Spec/Permission.lean)
- Episode transition and effects — [`Permission.step`](lean/Spec/Permission.lean)
- Executable observation histories — [`Permission.Trace`](lean/Spec/Permission.lean)

##### One answer per episode

- Count of potentially effective attempts — [`Permission.attemptCount`](lean/Spec/Permission.lean)
- Per-episode attempt bound — [`Permission.atMostOneAttempt`](lean/Spec/Permission.lean)
- Preserved episode disposition after progress — [`Permission.afterProgress`](lean/Spec/Permission.lean)
- Refusal of a new answer after progress — [`Permission.secondAnswerRefused`](lean/Spec/Permission.lean)
- Unrecorded write outcome and exclusion of a repeat — [`Permission.unknownWriteCounts`](lean/Spec/Permission.lean)

#### Director consumption and continuation

- Command and risk associated with a request — [`Agent.observedOperation`](lean/Spec/Agent.lean)
- Message reception, durable association and request-bound consumption — [`Agent.receive`](lean/Spec/Agent.lean)
- Event verification required for inherited response authority — [`Agent.State.inheritedAuthority`](lean/Spec/Agent.lean)
- Current inspection and response binding — [`Agent.inspectionBinding`](lean/Spec/Agent.lean)

#### Delivery latency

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

Release layout and signal guards before writing creation output or warnings. Keep stderr backpressure outside the runner loop. Preserve the original database selection in recovery commands.

- Ordered output and diagnostic attempts — [`Formatting.output`](lean/Spec/Formatting.lean)

### 7.5 Time discipline

Close the input gate and signal the child before storage work. Keep the child cutoff independent of database contention. Confirm cleanup for a started child only after its exit is durable. Retry recovery when lock ownership remains ambiguous.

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
- Offline setup results and database schema — [`Release.setupMatches`](lean/Spec/Release.lean)
- Release conformance entry point — [`Release.Accepts`](lean/Spec/Release.lean)

### 7.7 Agent-operation contract — one-shot command isolation

- Native host decision for a single command — [`Backend.commandDecision`](lean/Spec/Backend.lean)
- Broker recognition, prefix coverage, and native authorization — [`Agent.authorizeCommand`](lean/Spec/Agent.lean)
- Isolated invocation of a generated agent command — [`Agent.Effect.commandInvocation`](lean/Spec/Agent.lean)

- Broker command eligibility — [`Agent.brokerVerb`](lean/Spec/Agent.lean)

## 8. Database schema

SQLite files use application ID `1128351299`. The tables below list columns in storage order. A `?` marks a nullable column. Foreign keys reference the target table’s primary key. A referenced row must remain present unless the relationship specifies cascading deletion.

- SQLite file classification — [`Storage.classify`](lean/Spec/Storage.lean)
- Initialization decision under the write lock — [`Storage.initializeSchema`](lean/Spec/Storage.lean)
- Reservation timestamp constraint — [`Storage.previewConstraint`](lean/Spec/Storage.lean)

### `members`

A member belongs to one fleet. Index the roster by fleet and status.

| Column | Type | Constraints |
|---|---|---|
| `member_id` | integer | Auto-incrementing primary key |
| `fleet_id` | integer | References `fleets` |
| `name` | text | — |
| `status` | text | — |
| `registered_at` | text | — |

### `fleets`

The Director link is optional during registration. The window ordinal starts at zero and stays nonnegative.

| Column | Type | Constraints |
|---|---|---|
| `fleet_id` | integer | Auto-incrementing primary key |
| `name` | text | — |
| `created_at` | text | — |
| `deleted_at` | text? | — |
| `director_member_id` | integer? | References `members` |
| `last_window_ordinal` | integer | Default 0 |

### `member_placements`

Each member has at most one placement and supplies its public `created_at` from `registered_at`. Publish the pending window ID, label and pane ID together, with a nonnegative window ordinal. Deleting the member removes its placement.

| Column | Type | Constraints |
|---|---|---|
| `member_id` | integer | Primary key. References `members` |
| `mux_session` | text | — |
| `mux_window_id` | text? | — |
| `mux_window_name` | text? | — |
| `window_ordinal` | integer | — |
| `mux_pane_id` | text? | — |
| `backend` | text | — |
| `mux_server` | text | — |
| `coding_agent` | text | — |

### `director_sessions`

A runner process and its start time identify one session. Each fleet binds at most one session. Record the native PID and start time together before binding. A sample requires a bound fleet. Record the sample time, delivery state and reason together. Each geometry pair is complete or absent. The last uncertain timestamp and message ID also form a pair.

| Column | Type | Constraints |
|---|---|---|
| `session_id` | text | Primary key. Defaults to 16 random bytes in lowercase hexadecimal |
| `runner_pid` | integer | Positive |
| `runner_started_at` | text | Nonempty |
| `executable_identity` | text | Nonempty |
| `native_pid` | integer? | Positive |
| `native_started_at` | text? | Nonempty |
| `database_identity` | text | Valid JSON |
| `coding_agent` | text | — |
| `mux_backend` | text | — |
| `mux_server` | text | — |
| `mux_session` | text | — |
| `mux_window_id` | text | — |
| `mux_pane_id` | text | — |
| `fleet_id` | integer? | References `fleets`. Unique |
| `observed_at` | text? | — |
| `rows` | integer? | Positive |
| `columns` | integer? | Positive |
| `min_rows` | integer? | Positive |
| `min_columns` | integer? | Positive |
| `delivery_state` | text? | `ready`, `held`, `unavailable` |
| `reason` | text? | `ready`, `paste_disabled`, `waiting_for_clear`, `composer_busy`, `composer_too_small`, `storage_unavailable`, `draining`, `pane_busy`, `accounting_pending`, `fenced` |
| `message_id` | integer? | References `messages` |
| `last_uncertain_at` | text? | — |
| `last_uncertain_message_id` | integer? | References `messages` |

### `messages`

Index each sender’s and recipient’s history by creation time. Index queued rows by `(to_member_id, message_id)`. Serve the recipient’s reservation first, otherwise select its least queued ID. A non-null reservation timestamp requires a queued message. A partial unique index permits one reservation per recipient.

| Column | Type | Constraints |
|---|---|---|
| `message_id` | integer | Auto-incrementing primary key |
| `from_member_id` | integer | References `members` |
| `to_member_id` | integer | References `members` |
| `created_at` | text | — |
| `status_state` | text | `queued`, `sent`, `uncertain` |
| `status_timestamp` | text | — |
| `text` | text | — |
| `preview_reserved_at` | text? | — |

### `runtime_database_identity`

Initialize the single row with key 1 and a fresh random instance ID. The ID distinguishes separate databases created at the same path.

| Column | Type | Constraints |
|---|---|---|
| `singleton_id` | integer | Primary key. Always 1 |
| `instance_id` | text | 32 lowercase hexadecimal digits |

### `cafleet_database`

Store the creating release’s version in the single row with key 1.

| Column | Type | Constraints |
|---|---|---|
| `singleton_id` | integer | Primary key. Always 1 |
| `cafleet_version` | text | Nonblank |

### `member_runs`

Each member has at most one run outside the terminal states `exited`, `failed` and `lost`. The owner epoch identifies the current generation of ownership.

| Column | Type | Constraints |
|---|---|---|
| `run_id` | integer | Auto-incrementing primary key |
| `member_id` | integer | References `members` |
| `fleet_id` | integer | References `fleets` |
| `director_member_id` | integer | References `members` |
| `backend` | text | Registered [backend name](#backend-terminal-behavior) |
| `database_identity_json` | text | JSON object |
| `launch_nonce` | text | 64 lowercase hexadecimal digits |
| `runtime_path` | text | Nonblank |
| `requested_mode` | text? | — |
| `resolved_mode` | text | Nonblank |
| `status` | text | `starting`, `prepared`, `running`, `degraded`, `recovering`, `exited`, `failed`, `lost` |
| `native_version` | text? | — |
| `owner_epoch` | integer | Positive |
| `owner_kind` | text | `creator`, `runner`, `reconciler` |
| `owner_pid` | integer | Positive |
| `owner_start_identity` | text | Nonblank |
| `cleanup_state` | text | `complete`, `incomplete` |
| `runtime_dir_identity_json` | text? | JSON object |
| `run_lock_identity_json` | text? | JSON object |
| `runner_pid` | integer? | Positive |
| `runner_start_identity` | text? | — |
| `child_pid` | integer? | Positive |
| `child_start_identity` | text? | — |
| `started_at` | text? | — |
| `last_health_at` | text? | — |
| `ended_at` | text? | — |
| `exit_code` | integer? | — |
| `cleanup_diagnostics_json` | text? | JSON array |
| `recovery_origin_status` | text? | Same domain as `status`. In the [runtime lifecycle](#runner-boundary-and-creation-transaction), locked and database-only recovery takeovers persist the existing origin or the prior status. |

### `member_interactions`

Episode numbers are unique within a run. Each run has at most one open interaction. Set the closing time and reason together. Verify the digest inside `evidence_json` against canonical evidence before storage and on authoritative reads. Expose the verified digest as `interaction.evidence_digest`.

| Column | Type | Constraints |
|---|---|---|
| `interaction_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `episode_seq` | integer | Positive |
| `classification` | text | `permission_request`, `question`, `unknown_interaction` |
| `opened_at` | text | — |
| `closed_at` | text? | — |
| `close_reason` | text? | `not_visible`, `superseded`, `process_exited`, `monitor_lost` |
| `evidence_json` | text | JSON object |

### `member_runtime_events`

Event numbers are unique within a run. Exactly one association is present. A unique message projects `notification_state` as `inbox`, and an archive reason projects it as `archived`.

| Column | Type | Constraints |
|---|---|---|
| `event_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `event_seq` | integer | Positive |
| `interaction_id` | integer? | References `member_interactions` |
| `kind` | text | `interaction_opened`, `interaction_closed`, `input_delivery_result`, `input_delivery_stalled`, `runner_degraded`, `runner_lost`, `runner_exited` |
| `observed_at` | text | — |
| `payload_json` | text | JSON object |
| `message_id` | integer? | References `messages`. Unique |
| `archive_reason` | text? | `member_inactive`, `fleet_deleted`, `director_inactive`, `head_not_ready`, `duplicate_delivery` |

### `member_input_operations`

Operation keys are unique within a run. Only settled operations have a disposition and every settled operation has one. Record the deferral time and reason together. Only uncertain or settled operations may carry a stop cause.

| Column | Type | Constraints |
|---|---|---|
| `input_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `operation_key` | text | Nonblank |
| `kind` | text | `prompt`, `exec` |
| `payload_digest` | text | 64 lowercase hexadecimal digits |
| `state` | text | `ready`, `in_progress`, `accepted`, `uncertain`, `settled` |
| `created_at` | text | — |
| `updated_at` | text | — |
| `disposition` | text? | `submitted`, `not_submitted`, `abandoned_uncertain` |
| `evidence_ref` | text? | — |
| `delivery_method` | text? | — |
| `delivery_reason` | text? | Nonblank |
| `deferred_at` | text? | — |
| `defer_reason` | text? | — |
| `stop_cause` | text? | `interaction_open`, `interaction_candidate`, `literal_mismatch`, `composer_clipped`, `composer_unreadable`, `submit_unconfirmed`, `deadline_expired`, `short_write`, `write_failed`, `runner_stopped` |

### `member_runner_diagnostics`

Group occurrences by run, source and message. Index recent diagnostics by run and last occurrence.

| Column | Type | Constraints |
|---|---|---|
| `diagnostic_id` | integer | Auto-incrementing primary key |
| `run_id` | integer | References `member_runs` |
| `source` | text | `event_writer`, `observation`, `deferred_input`, `queue_housekeeping`, `preview_sweep`, `input_result`, `permission_answer`, `shutdown` |
| `message` | text | Nonblank, at most 512 bytes |
| `first_at` | text | — |
| `last_at` | text | — |
| `count` | integer | Positive |

## 9. Testing strategy

Run `mise //:proof` to verify the Lean contracts. Test each implementation independently against the observable behavior described here. The [testing guide](docs/docs/contributing.md) covers the execution environments and observed effects.

### 9.1 Conformance levels

Check command output bytes, exit status and durable rows. Check how runtime writes affect receipts and events. Exercise PTYs, locks, processes and shutdown on the host. Verify packaging, asset installation and schema initialization on release builds.

- Message lineage and freshness on reachable histories — [`Runner.Reachable.lineage`](lean/Spec/Runner/Message/History.lean)
- Retained messaging transitions from a concrete runner history — [`Runner.message_projection`](lean/Spec/Runner/Message/History.lean)
- At most one actual attempt for an operation key — [`Runner.at_most_one_input_attempt`](lean/Spec/Runner/InputProjection.lean)
- Absence of actual PTY requests before binding — [`Runner.input_unbound_no_requests`](lean/Spec/Runner/InputProjection.lean)
- Preserved settlement and absence of actual PTY requests across a Runner continuation — [`Runner.settled_input_continuation`](lean/Spec/Runner/InputProjection.lean)
- Projection of a bound operation's trace — [`Runner.input_projection`](lean/Spec/Runner/InputProjection.lean)

#### Message reconciliation and delivery diagnostics

Hold a separate reader transaction through a busy commit. Verify that accounting rolls back and retries without repeating the terminal write. Compare the final stored status with the visible diagnostics for both roles.

#### Safety proofs

The [obligation checker](lean/Verify.lean) pairs theorem names with independent statements. The input and message histories use different event orders. The projection results below connect them to runner histories.

##### Safety of complete histories

- Joint preservation of the reservation and its write history — [`Runner.Reachable.active_supported`](lean/Spec/Runner/Message/ActiveStep.lean)
- Projection of one step for the served recipient — [`Runner.Reachable.active_advance`](lean/Spec/Runner/Message/ActiveStep.lean)
- Preservation of write identity and request order across a runner step — [`Runner.Reachable.step_lineage`](lean/Spec/Runner/Message/History.lean)
- Recipient and owner identities for a complete history — [`Runner.MessageProjection.forHistory`](lean/Spec/Runner/Message/History.lean)
- Projected recipient trace with original creation times — [`Runner.Reachable.projected`](lean/Spec/Runner/Message/History.lean)
- At most one potentially effective attempt per message — [`Runner.message_attempt_bound`](lean/Spec/Runner/Message/History.lean)

##### Queue order and reservation priority

- Raw ID selection with reservation priority — [`Messaging.selectRaw`](lean/Spec/Broker/QueueHead.lean)
- Raw selection agrees on decoded message rows — [`Messaging.selectRaw_typed`](lean/Spec/Broker/QueueHead.lean)
- Public broker head-ID agreement on decoded rows — [`Broker.queuedHeadId_typed`](lean/Spec/Broker/QueueHead.lean)
- Reservation validation across concurrent inserts — [`Queue.validate_append`](lean/Spec/Runner/QueueLemmas.lean)

##### Recipient identity and unrelated writes

- Stuttering for a different database — [`Runner.Reachable.foreign_advance`](lean/Spec/Runner/Message/Foreign.lean)
- Database and recipient identity — [`Runner.State.recipientKey`](lean/Spec/Runner/Message/Identity.lean)
- Key of each journal entry in a reachable history — [`Runner.Reachable.message_keys_local`](lean/Spec/Runner/Message/Journal.lean)
- Shared key of a scenario and its entries — [`Runner.LocalEntries`](lean/Spec/Runner/Message/Owners.lean)
- Preserve a passive recipient while resolving a PTY write response — [`Runner.Passive.resolveNotificationWrite_passive`](lean/Spec/Runner/Message/PassiveNotification.lean)
- Queue and reservation invariant for a different recipient — [`Runner.Reachable.passive`](lean/Spec/Runner/Message/PassiveService.lean)

##### Writer exclusion during delivery

- Running owner and open editor path for every active notification — [`Runner.Reachable.notificationLive`](lean/Spec/Runner/Message/Live.lean)
- Separation of manual writes from active notifications — [`Runner.Reachable.notificationIsolated`](lean/Spec/Runner/Message/Live.lean)
- Notification liveness through status publication — [`Runner.finishDirectorStatus_notificationLive`](lean/Spec/Runner/Message/LiveFinish.lean)
- Notification liveness through finish or transport completion — [`Runner.finishPrepared_notificationLive`](lean/Spec/Runner/Message/LiveFinish.lean)
- Writer and transport conditions during notification delivery — [`Runner.NotificationIsolated`](lean/Spec/Runner/Message/LiveIsolation.lean)
- Writer exclusion after a notification write result — [`Runner.resolveNotificationWrite_notificationIsolated`](lean/Spec/Runner/Message/LiveNotificationIsolation.lean)

##### Request identifiers and write attempts

- Fresh request authority identifiers in reachable Runner states — [`Runner.reachable_authorityFrontier`](lean/Spec/Runner/Message/Frontier.lean)
- Causal request order for message writes — [`Runner.MessageWriteOrder`](lean/Spec/Runner/Message/Lineage.lean)
- Message write order and attempt bounds in reachable states — [`Runner.Reachable.messageFresh`](lean/Spec/Runner/Message/History.lean)
- Retained literal request authority through later queue insertions — [`Runner.State.literalAuthority`](lean/Spec/Runner/Message/Requests.lean)
- Potentially effective syscall results — [`Runner.WriteRecord.possiblyEffective`](lean/Spec/Runner/Write.lean)
- Request-level write-attempt counts — [`Runner.countAttempts`](lean/Spec/Runner/Write.lean)

##### Frame and event order

- Ordinary input invocation and write projection — [`Runner.Frame.InputFactor`](lean/Spec/Runner/FrameEnd.lean)
- Input and log framing of the inbox decision — [`Runner.Frame.EndFactor`](lean/Spec/Runner/FrameEnd.lean)
- Input state selected by the pre-service phases — [`Runner.Frame.evaluationInput`](lean/Spec/Runner/FrameEnd.lean)
- Composition of transport, inbox servicing and status publication — [`Runner.Frame.service_factor`](lean/Spec/Runner/FrameEnd.lean)
- Ordinary write and request projection for a public Runner transition — [`Runner.Frame.evaluate_factor`](lean/Spec/Runner/FrameEnd.lean)
- Induction with the actual prior reachable history — [`Runner.Reachable.message_projection_of_step`](lean/Spec/Runner/Message/Reachable.lean)

##### Reservation and write identity

- Paste cleanup reply projection — [`Runner.resolveClosing_advance`](lean/Spec/Runner/Message/Keys.lean)
- Literal bytes and remaining offset attached to a request — [`Runner.LiteralPin`](lean/Spec/Runner/Message/Lineage.lean)
- Message request, reservation and attempt lineage — [`Runner.MessageLineage`](lean/Spec/Runner/Message/Lineage.lean)
- Key response attributed to the original attempt — [`Runner.KeyReplyLineage.project`](lean/Spec/Runner/Message/LineageKeys.lean)
- Preservation of request identity when staging a preview — [`Runner.startNotification_messageLineage`](lean/Spec/Runner/Message/LineageReserve.lean)
- Literal reply preserves message lineage — [`Runner.resolveNotificationWrite_lineage`](lean/Spec/Runner/Message/LineageResolve.lean)

##### Notification service

- Runner turn checked against the measured write receipts — [`Runner.WriteBoundary.checkTurn`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- A checked turn proves the Runner step, exact notification effects and every grant — [`Runner.WriteBoundary.checkTurn_validated`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Checked turn replay with the carried registration and attempt ledger — [`Runner.WriteBoundary.replay`](lean/Spec/Runner/WriteBoundary/Runner.lean)
- Executable planning history with final state and effects — [`Runner.Planning.run`](lean/Spec/Runner/Planning.lean)
- Runner execution behind the planning history — [`Runner.Planning.run_runner`](lean/Spec/Runner/Planning.lean)
- Planning states reached from the initial runner — [`Runner.Planning.Reachable`](lean/Spec/Runner/Planning.lean)

- Bounded notification planning and actual runner effects — [`Runner.Planning.evaluate`](lean/Spec/Runner/Planning.lean)
- Raw planning observations — [`Runner.Planning.Trace`](lean/Spec/Runner/Planning.lean)

- A second use of the same drain fails — [`Runner.WriteBoundary.consume_once`](lean/Spec/Runner/WriteBoundary.lean)

##### Message views and attempt counts

- Earlier effective writes for a message and request group — [`Runner.messageAttemptSeen`](lean/Spec/Runner/MessagingProjection.lean)
- Recipient queue and phase — [`Runner.MessageView.ofRows`](lean/Spec/Runner/MessagingProjection.lean)
- Queue and phase projection from Runner state — [`Runner.MessageProjection.view`](lean/Spec/Runner/MessagingProjection.lean)
- Journal projection into the retained model — [`Runner.messaging_projection`](lean/Spec/Runner/MessagingProjection.lean)
- Agreement between journal and syscall attempt counts — [`Runner.messaging_attempt_count`](lean/Spec/Runner/MessagingProjection.lean)
- Request-level attempt bound from the journal — [`Runner.at_most_one_message_attempt`](lean/Spec/Runner/MessagingProjection.lean)

##### Changes to a reservation

- Projection of durable write accounting — [`Runner.MessageMove.account`](lean/Spec/Runner/MessagingProjection.lean)
- Release after zero progress — [`Runner.MessageMove.release`](lean/Spec/Runner/MessagingProjection.lean)
- Abstract message microstep — [`Runner.MessageMove`](lean/Spec/Runner/MessagingProjection.lean)
- Reservation microstep — [`Runner.MessageMove.reserve`](lean/Spec/Runner/MessagingProjection.lean)
- First write microstep — [`Runner.MessageMove.writeFirst`](lean/Spec/Runner/MessagingProjection.lean)
- Verified retirement microstep — [`Runner.MessageMove.retire`](lean/Spec/Runner/MessagingProjection.lean)

##### Projection across journal entries

- Unchanged recipient state and write records — [`Runner.MessageProjection.Advance.frame`](lean/Spec/Runner/MessagingProjection.lean)
- Effect correspondence over consecutive operations — [`Runner.MessageSegment`](lean/Spec/Runner/MessagingProjection.lean)
- Extending the complete journal — [`Runner.MessageJournal.appendSegment`](lean/Spec/Runner/MessagingProjection.lean)
- Agreement across one concrete transition — [`Runner.MessageProjection.Advance`](lean/Spec/Runner/MessagingProjection.lean)
- Induction from a concrete Runner step projection — [`Runner.MessageProjection.reachable_of_advance`](lean/Spec/Runner/MessagingProjection.lean)
- Message projection journal — [`Runner.MessageJournal`](lean/Spec/Runner/MessagingProjection.lean)

##### Runner obligations

- Joint planning and write validation — [`Runner.Checked.run`](lean/Spec/Runner/Checked.lean)
- Agreement on the final runner state and all effects — [`Runner.Checked.run_checked`](lean/Spec/Runner/Checked.lean)
- Inherited prefixes validated from creation — [`Runner.Checked.Reachable`](lean/Spec/Runner/Checked.lean)
- Comparison with the supplied observation — [`Runner.Checked.check`](lean/Spec/Runner/Checked.lean)
- Runner acceptance from a validated prefix — [`Runner.Checked.Accepts`](lean/Spec/Runner/Checked.lean)

- Inherited histories — [`Runner.Reachable`](lean/Spec/Runner.lean)

### 9.2 Detection conformance

Compare the [detector’s observations](#fixture-replay-and-expected-observation) with the [native recordings](assets/conformance/screens/). Check each recording at its captured geometry, including cursor position, styling and wrap state. Verify that the selected rule, extracted text and available answers match the observed interaction.
