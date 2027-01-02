import Spec.Events
import Spec.ControlFrame
import Spec.Detector
import Spec.Runtime.ControlSocket

namespace Runtime

structure Creation where
  executable : String
  platform : Lifecycle.HostPlatform
  runId : Nat
  requestedMode : Option String
  resolvedMode : String
  continueAfterCreation : Bool := false
  deriving Repr

inductive Scenario where
  | create (config : Creation)
  | attached (runId : Nat)
  | recover (runId : Nat) (deadline : Nat)
  deriving Repr

inductive Completion where
  | created (member run : Nat) (pane : String)
  | creationFailed (cause : String) (cleanup : List String)
  | terminated (exitCode : Int) (native : Option Lifecycle.NativeExit) (cleanup : List String)
  | recovered (status : Lifecycle.RunStatus) (cleanup : List String)
  | liveOrUnreachable
  | recoveryFailed (cause : String)
  deriving DecidableEq, Repr

inductive Effect where
  | reservePending (member run : Nat)
  | publishManifest (path : String) (identity : String)
  | writeDescriptor (path : String) (mode : Nat)
  | spawnPane (argv : List String)
  | acquireOwnership (run : Nat) (lock : Lifecycle.FileIdentity)
  | transferOwnership (run epoch : Nat) (owner : Lifecycle.OwnerKind)
  | connectPrepare (path : String) (deadline : Nat)
  | controlExchange (request : List UInt8)
  | controlReply (reply : List UInt8)
  | publishPlacement (pane : String)
  | spawnChild (argv : List String) (cwd : String) (environment : List (String × String))
  | recordPermissionArgv (argv : List String)
  | recordRunning (child : Lifecycle.ProcessIdentity)
  | removeDescriptor (path : String)
  | compensate (operation : Lifecycle.Compensation)
  | creationResult (result : Completion)
  | transportInput (requested accepted : List UInt8)
  | transportOutput (bytes : List UInt8)
  | screenObserved (sequence : UInt64) (idle : Bool)
  | outerEof
  | eventQueued (kind : Events.Kind)
  | eventTransaction (sequence deadline : Nat)
  | eventCommitted (sequence id : Nat) (payload : String)
  | inboxCommitted (message sender recipient : Nat) (payload : String)
  | writerRetry (sequence atTime : Nat)
  | writerFenced (unsaved : Nat) (cause : String)
  | holdProgrammaticInput
  | resumeClassification
  | diagnostic (message : String)
  | terminate (process : Lifecycle.ProcessIdentity)
  | kill (process : Lifecycle.ProcessIdentity)
  | waitChildUntil (deadline : Nat)
  | closePty
  | displayUntil (deadline : Nat)
  | displayTruncated (bytes : Nat)
  | stopWriter (deadline joinUntil : Nat)
  | restoreTerminal
  | cleanupTransaction (deadline : Nat)
  | cancelQueuedInputs (deadline : Nat)
  | releaseOwnership
  | probeRecovery (run deadline : Nat)
  | recoveryTransaction (deadline : Nat)
  | recoveryReceipt (id : Nat) (status : Events.ReceiptState) (reason : Option String)
  | complete (result : Completion)
  deriving DecidableEq, Repr

structure CreationState where
  phase : Lifecycle.CreationPhase := .initial
  origin : Nat
  creator : Lifecycle.Ownership
  pane : Option String := none
  child : Option Lifecycle.ProcessIdentity := none
  prepareSent : Bool := false
  childSpec : Option (List String × String × List (String × String)) := none
  startBytes : Option (List UInt8) := none
  deriving Repr

structure FailureCleanup where
  path : String
  remaining : List Lifecycle.Compensation
  cause : String
  errors : List String := []
  deriving Repr

inductive StopReason where
  | nativeExit | outerEof | signal | runnerFailure
  deriving DecidableEq, Repr

structure Shutdown where
  reason : StopReason
  origin : Nat
  deadlines : Lifecycle.ShutdownDeadlines
  native : Option Lifecycle.NativeExit
  heldDescendants : List Lifecycle.ProcessIdentity
  errors : List String := []
  ptyClosed : Bool := false
  outputEnded : Bool := false
  writerJoined : Bool := false
  receiptCommit : Option (Except String Unit) := none
  deriving Repr

structure Recovering where
  deadline : Nat
  target : Lifecycle.RunStatus
  remaining : List Events.EventBody
  receipts : List Events.Receipt
  deriving Repr

inductive Phase where
  | creating (state : CreationState)
  | compensating (state : FailureCleanup)
  | live
  | shuttingDown (state : Shutdown)
  | recoverable
  | recovering (state : Recovering)
  | done (result : Completion)
  deriving Repr

structure ScreenMonitor where
  terminal : Option Terminal.State := none
  episodes : Detector.EpisodeState := {}
  openingEvidence : Option Events.Evidence := none
  pending : List Events.Transition := []
  refresh : Bool := false

instance : Repr ScreenMonitor where
  reprPrec monitor _ :=
    repr (monitor.terminal.map Terminal.snapshot, monitor.episodes.active.map (·.sequence),
      monitor.openingEvidence, monitor.pending.length, monitor.refresh)

structure State where
  durable : Events.State
  phase : Phase
  now : Nat := 0
  writer : Events.Writer := ⟨[], 0, 0, 0, none, 0, false, none⟩
  gapWall : Option String := none
  outer : Lifecycle.TransportInput := ⟨[], false⟩
  display : List UInt8 := []
  cleanupComplete : Bool := false
  cleanupDiagnostics : List String := []
  outputSeq : UInt64 := 0
  screen : ScreenMonitor := {}
  deriving Repr

structure CreationDescriptor where
  path : String
  owner : Lifecycle.Ownership
  actualSize : Nat
  maxSize : Nat
  privateRegular : Bool
  pinned : Bool
  argv : List String
  cwd : String
  environment : List (String × String)
  deriving Repr

inductive CreationTurn where
  | reserve (manifest : Lifecycle.ManifestObservation) (commit : Except String Unit)
  | descriptor (write : Except String Unit)
  | pane (spawn : Except String String)
  | prepareEndpoint (endpoint : Lifecycle.PrepareEndpoint)
  | prepared (descriptor : CreationDescriptor) (creator : Lifecycle.ProcessEvidence)
      (process : Lifecycle.ProcessIdentity) (locked : Bool) (wire : ControlFrame.Conversation)
  | publish (rows : Except String Nat)
  | start (request : ByteArray)
  | child (descriptor : CreationDescriptor) (spawn : Except String Lifecycle.ProcessIdentity)
  | running (commit : Except String Unit)
  | started (wire : ControlFrame.Conversation)
  | unlink (pinned current : Option Lifecycle.DescriptorPin)
      (ownerAndPathMatch privateRegular : Bool) (result : Except String Unit)
  | creatorLost
  | timer

structure WorkerEvidence where
  context : Events.Context
  reply : Events.CommitObservation
  replacement : Option Events.CommitObservation := none

structure ProcessObservation where
  expected : Lifecycle.ProcessIdentity
  actual : Lifecycle.ProcessEvidence
  signalResult : Option (Except String Unit) := none
  deriving Repr

structure StopEvidence where
  reason : StopReason
  native : Option Lifecycle.NativeExit
  descendants : List ProcessObservation
  receiptCommit : Option (Except String Unit) := none
  runnerDiagnostic : Option String := none

structure ShutdownTurn where
  survivors : List ProcessObservation := []
  reap : Option (Except String (Option Lifecycle.NativeExit)) := none
  close : Option (Except String Unit) := none
  flushed : Option (Except String Nat) := none
  joinedAt : Option Nat := none
  restored : Option (Except String Unit) := none
  cleanupCommit : Option (Except String Unit) := none

structure RecoveryEvidence where
  context : Events.Context
  path : Lifecycle.RuntimePathEvidence
  ownerProcess : Lifecycle.ProcessEvidence
  creatorProcess : Option (Lifecycle.ProcessIdentity × Lifecycle.ProcessEvidence)
  matchingHealth : Bool
  pinnedPlacementMatches : Bool
  nextOwner : Lifecycle.ProcessIdentity
  writes : List Events.RecoveryWrite
  completedAt : Nat
  endedWall : String
  outcome : Except String Unit
  recheckedPath : Option Lifecycle.RuntimePathEvidence := none

inductive Action where
  | creation (observed : CreationTurn)
  | compensation (result : Except String Unit)
  | observe (transition : Events.Transition)
  | transport (reads : List Lifecycle.OuterRead) (written : Nat)
      (childOutput : List UInt8) (displayAccepted : Nat) (observationSeq : UInt64)
  | resize (rows cols : Nat) (observationSeq : UInt64)
  | service (worker : Option WorkerEvidence) (shutdown : Option ShutdownTurn)
  | stop (evidence : StopEvidence)
  | ownerLost (observed : Lifecycle.ProcessEvidence)
  | recover (evidence : RecoveryEvidence)
  | advanceRecovery (context : Events.Context) (write : Option Events.RecoveryWrite)
      (result : Except String Unit)

structure Turn where
  now : Nat
  wall : String
  action : Action

structure Visible where
  run : Events.Run
  events : List Events.Row
  interactions : List Events.Interaction
  messages : List Events.Message
  inputs : List Events.InputRow
  cleanupComplete : Bool
  cleanupDiagnostics : List String
  pendingEvents : Nat
  unsavedEvents : Nat
  outputSeq : UInt64
  interactionHeld : Bool
  measuredInteraction : Option (Nat × String)
  deriving Repr

inductive Observation where
  | runningPrefix (effects : List Effect) (visible : Visible)
  | completed (effects : List Effect) (visible : Visible) (result : Completion)
  deriving Repr

def visible (state : State) : Visible :=
  ⟨state.durable.run, state.durable.events, state.durable.interactions, state.durable.messages,
    state.durable.inputs, state.cleanupComplete, state.cleanupDiagnostics,
    state.writer.queue.length + state.screen.pending.length,
    state.writer.unsaved, state.outputSeq,
    state.screen.episodes.active.isSome || state.screen.episodes.candidate.isSome,
    (if Events.writeHoldsInput state.writer || !state.screen.pending.isEmpty then none
      else Detector.measuredInteraction state.screen.episodes)⟩

private def check (p : Bool) (error : String) : Except String Unit :=
  if p then .ok () else .error error

private def finish (state : State) (result : Completion) (effects : List Effect) :
    State × List Effect :=
  ({state with phase := .done result}, effects ++ [.complete result])

private def activeReceipts (state : State) : List Events.Receipt :=
  state.durable.inputs.map Events.InputRow.receipt

private def nextSequence (state : State) : Nat :=
  (state.durable.events.foldl (fun latest row =>
    if row.original.runId == state.durable.run.owner.runId then max latest row.original.eventSeq
    else latest) 0) + 1

private def eventEffects (previous after : Events.State) : List Effect :=
  (after.events.drop previous.events.length).flatMap fun row =>
    let persisted := Effect.eventCommitted row.original.eventSeq row.id row.payload
    match row.notification with
    | .archived _ => [persisted]
    | .inbox id => [persisted, .inboxCommitted id after.run.memberId after.run.directorId row.payload]

private def setRun (state : State) (run : Events.Run) : State :=
  {state with durable := {state.durable with run}}

private def expectKind (run : Events.Run) (request : ControlFrame.Request)
    (kind : String) (epoch : Nat) : Except String Unit := do
  let identity ← Lifecycle.databaseIdentityPreimage run.owner.database
  check (request.kind == kind && request.identity.database == identity &&
    request.identity.fleetId == run.fleetId && request.identity.memberId == run.memberId &&
    request.identity.directorId == run.directorId && request.identity.runId == run.owner.runId &&
    request.identity.ownerEpoch == epoch && request.identity.launchNonce == run.owner.nonce)
    "stale ownership token"

private def controlReply (run : Events.Run) (wire : ControlFrame.Conversation) (kind : String)
    (now deadline epoch : Nat) : Except String Wire.Value := do
  let request ← ControlFrame.decodeRequest wire.request
  expectKind run request kind epoch
  check (wire.repliedAt <= 1000000 * now) "control reply observation is in the future"
  check (wire.originalDeadline <= 1000000 * deadline) "control exchange extended its original deadline"
  match ← ControlFrame.verifyConversation wire with
  | .result value => pure value
  | .remoteError error => throw ("runner control: " ++ error)

private def field (value : Wire.Value) (name : String) : Option Wire.Value := do
  let .obj fields := value | none
  (fields.find? (fun pair => pair.1 == name)).map Prod.snd

private def processReplyMatches (value : Wire.Value) (name : String)
    (process : Lifecycle.ProcessIdentity) : Bool :=
  match field value name with
  | some result =>
    match field result "pid", field result "start_identity" with
    | some (.num pid), some (.str start) =>
      pid.exponent == 0 && pid.mantissa == Int.ofNat process.pid && start == process.started
    | _, _ => false
  | none => false

private def descriptorValid (config : Creation) (path : String) (descriptor : CreationDescriptor)
    (creator : Lifecycle.Ownership) : Except String Unit := do
  check (path == descriptor.path && creator.runId == config.runId) "descriptor pathname changed"
  check (!(descriptor.argv.head?.all String.isEmpty) && descriptor.cwd.startsWith "/")
    "invalid launch descriptor child invocation"
  Lifecycle.validateDescriptorEpoch .launch descriptor.owner creator descriptor.pinned
    descriptor.privateRegular descriptor.actualSize descriptor.maxSize

private def creationFailure (state : State) (creation : CreationState) (path cause : String)
    (effects : List Effect) : State × List Effect :=
  let pending := Lifecycle.creationCompensation creation.phase (state.durable.run.owner.kind == .runner)
  if pending.isEmpty then finish state (.creationFailed cause []) effects
  else ({state with phase := .compensating ⟨path, pending, cause, []⟩}, effects)

private def nextCreation (state : State) (creation : CreationState)
    (evidence : Lifecycle.CreationEvidence) : Except String State := do
  let phase ← Lifecycle.advanceCreation creation.phase evidence state.now
    (Lifecycle.creationDeadline creation.origin) creation.creator.epoch
  return {state with phase := .creating {creation with phase}}

private def createStep (config : Creation) (state : State) (pending : CreationState)
    (turn : CreationTurn) : Except String (State × List Effect) := do
  let run := state.durable.run
  let paths ← Lifecycle.runtimePaths pending.creator.database config.runId
  let deadline := Lifecycle.creationDeadline pending.origin
  let fail := fun cause effects => creationFailure state pending paths.descriptor cause effects
  let advance := fun evidence effects => do return (← nextCreation state pending evidence, effects)
  if state.now >= deadline && pending.phase != .started then
    let error := if pending.phase == .startSent || pending.phase == .childSpawned || pending.phase == .running
      then "native startup outcome is uncertain" else "operation exceeded its deadline"
    return fail error []
  match turn with
  | .reserve manifest commit =>
    check (pending.phase == .initial) "creation has already reserved a run"
    let allowed := do
      Lifecycle.validateSocketPath config.platform paths.controlSocket
      Lifecycle.validateManifest run.owner.database manifest
    match allowed with
    | .error cause => return fail cause []
    | .ok publish =>
      let pathEffect ← if publish then do
        let identity ← Lifecycle.databaseIdentityPreimage run.owner.database
        pure [Effect.publishManifest paths.manifest identity]
      else pure []
      let effects := pathEffect ++ [.reservePending run.memberId run.owner.runId]
      match commit with
      | .error cause => return fail cause effects
      | .ok () => advance .validationAndReservation effects
  | .descriptor result =>
    let effects := [Effect.writeDescriptor paths.descriptor 0o600]
    match result with
    | .ok () => advance .privateDescriptor effects
    | .error cause => return fail cause effects
  | .pane result =>
    let argv ← Lifecycle.runnerArgv config.executable paths.descriptor run.owner.database
    let effects := [Effect.spawnPane argv]
    match result with
    | .error cause => return fail ("runner pane spawn failed: " ++ cause) effects
    | .ok pane =>
      check (!pane.isEmpty) "missing concrete pane identity"
      let next ← nextCreation state {pending with pane := some pane} .spawnedPane
      return (next, effects)
  | .prepareEndpoint endpoint =>
    check (pending.phase == .paneCreated) "prepare requires a spawned runner pane"
    let effects := [Effect.connectPrepare paths.controlSocket deadline]
    match Lifecycle.prepareAction endpoint pending.prepareSent state.now deadline with
    | .error cause => return fail cause effects
    | .ok .retryConnection => return (state, effects)
    | .ok .sendPrepare => return ({state with phase := .creating {pending with prepareSent := true}}, effects)
  | .prepared descriptor creator process locked wire =>
    check (pending.phase == .paneCreated && pending.prepareSent) "prepare request has no connected endpoint"
    let request := Effect.controlExchange wire.request.data.toList
    let outcome := do
      descriptorValid config paths.descriptor descriptor pending.creator
      let backend ← Backend.stored run.backend
      let permission ← Backend.emittedPermissionArgv backend config.requestedMode config.resolvedMode descriptor.argv
      check (creator == Lifecycle.ProcessEvidence.live pending.creator.process)
        "launch creator process identity changed"
      let owner ← Lifecycle.transferCreator pending.creator run.owner process locked
      pure (owner, permission)
    match outcome with
    | .error cause => return fail cause [request]
    | .ok (owner, permission) =>
      let owned := setRun state {run with owner}
      let effects := [request, .acquireOwnership owner.runId owner.lock,
        .transferOwnership owner.runId owner.epoch .runner]
      let reply := do
        let payload ← controlReply run wire "prepare" state.now deadline pending.creator.epoch
        check (processReplyMatches payload "runner" process) "prepared runner identity changed"
      match reply with
      | .error cause => return creationFailure owned pending paths.descriptor cause effects
      | .ok () =>
        let spec := (descriptor.argv, descriptor.cwd, descriptor.environment)
        let next ← nextCreation owned {pending with childSpec := some spec} (.preparedReply owner.epoch)
        return (next, effects ++ [.recordPermissionArgv permission, .controlReply wire.reply.data.toList])
  | .publish rows =>
    let some pane := pending.pane | throw "placement has no concrete pane"
    let effects := [Effect.publishPlacement pane]
    match rows with
    | .ok 1 =>
      check (run.owner.kind == .runner && run.status == .starting) "prepared publication lost run ownership"
      let published := setRun state {run with status := .prepared}
      return (← nextCreation published pending (.publication 1), effects)
    | .ok _ => return fail "pending placement vanished or changed before start" effects
    | .error cause => return fail cause effects
  | .start bytes =>
    let request ← ControlFrame.decodeRequest bytes
    expectKind run request "start" run.owner.epoch
    let some pane := pending.pane | throw "placement has no concrete pane"
    check ((request.fields.find? (fun pair => pair.1 == "pane_id")).any (fun entry =>
      match entry.2 with | .str actual => actual == pane | _ => false)) "start placement changed"
    let next ← nextCreation state {pending with startBytes := some bytes.data.toList} .startFrame
    return (next, [.controlExchange bytes.data.toList])
  | .child descriptor result =>
    descriptorValid config paths.descriptor descriptor pending.creator
    check (pending.childSpec == some (descriptor.argv, descriptor.cwd, descriptor.environment))
      "descriptor content changed before native start"
    let effects := [Effect.spawnChild descriptor.argv descriptor.cwd descriptor.environment]
    match result with
    | .error cause => return fail ("native startup failed; owned compensation required: " ++ cause) effects
    | .ok child =>
      check (child.pid > 0 && !child.started.isEmpty) "native child start identity unavailable"
      let next ← nextCreation state {pending with child := some child} .childSpawn
      return (next, effects)
  | .running result =>
    let some child := pending.child | throw "native child start identity unavailable"
    let effects := [Effect.recordRunning child]
    match result with
    | .ok () =>
      let running := setRun state {run with status := .running}
      return (← nextCreation running pending .runningCommit, effects)
    | .error cause => return fail cause effects
  | .started wire =>
    let result := do
      check (pending.startBytes == some wire.request.data.toList) "control reply describes another Start request"
      let payload ← controlReply run wire "start" state.now deadline run.owner.epoch
      let some child := pending.child | throw "native child start identity unavailable"
      check (processReplyMatches payload "runner" run.owner.process && processReplyMatches payload "child" child)
        "native start identity changed"
    match result with
    | .ok () => advance .startedReply [.controlReply wire.reply.data.toList]
    | .error cause => return fail cause []
  | .unlink pin actual matchesPath privateRegular result =>
    check (pending.phase == .started) "launch descriptor cleanup precedes started"
    let effects := [Effect.removeDescriptor paths.descriptor]
    let unlinked := do
      Lifecycle.validateDescriptorUnlink pin actual matchesPath privateRegular state.now
        (max (state.now + 1) deadline)
      result.mapError ("descriptor unlink failed: " ++ ·)
    match unlinked with
    | .error cause => return fail cause effects
    | .ok () =>
      let some pane := pending.pane | throw "placement has no concrete pane"
      let created := Completion.created run.memberId run.owner.runId pane
      if config.continueAfterCreation then return ({state with phase := .live}, effects ++ [.creationResult created])
      return finish state created effects
  | .creatorLost => return fail "creator disconnected before native start" []
  | .timer => return (state, [])

private def compensationStep (state : State) (cleanup : FailureCleanup) (result : Except String Unit) :
    Except String (State × List Effect) := do
  let operation :: rest := cleanup.remaining | throw "creation compensation queue is empty"
  let errors := match result with
    | .ok () => cleanup.errors
    | .error cause => cleanup.errors ++ [cause]
  let (state, effects) := match operation with
    | .retainFailedRun =>
      match result with
      | .ok () => (setRun state {state.durable.run with status := .failed}, [Effect.compensate operation])
      | .error _ => (state, [Effect.compensate operation])
    | .unlinkDescriptor => (state, [Effect.removeDescriptor cleanup.path, .compensate operation])
    | _ => (state, [Effect.compensate operation])
  if rest.isEmpty then return finish state (.creationFailed cleanup.cause errors) effects
  return ({state with phase := .compensating {cleanup with remaining := rest, errors := errors}}, effects)

private def queueEvent (state : State) (transition : Events.Transition) (retained : Bool := false) :
    Except String (State × List Effect) := do
  check (transition.runId == state.durable.run.owner.runId) "event run identity changed"
  let held := Events.writeHoldsInput state.writer
  let (writer, queued) := Events.enqueue state.writer state.now transition retained
  let effects := if queued then [Effect.eventQueued transition.body.kind]
    else if !held && Events.writeHoldsInput writer then [.holdProgrammaticInput]
    else []
  let gapWall := if !held && Events.writeHoldsInput writer then some transition.observedAt else state.gapWall
  return ({state with writer, gapWall}, effects)

private def frameSequence (frame : Terminal.Snapshot) : Except String UInt64 := do
  check (frame.screenSeq < 18446744073709551616) "child output observation sequence exhausted"
  return UInt64.ofNat frame.screenSeq

private def episodeClassification (episode : Detector.Episode) : Except String Events.Classification :=
  match episode.opening.kind with
  | .permission => .ok .permissionRequest
  | .question => .ok .question
  | .unknownInteraction => .ok .unknownInteraction
  | _ => .error "noninteraction opened a detector episode"

private def episodeTransition (run : Events.Run) (wall : String) (current : Events.Evidence)
    (previous : Option Events.Evidence) (event : Detector.EpisodeEvent) :
    Except String Events.Transition := do
  let (body, evidence) ← match event with
    | .opened episode =>
      pure (Events.EventBody.opened episode.sequence (← episodeClassification episode), current)
    | .closed episode reason => do
      let classification ← episodeClassification episode
      match reason with
      | "not_visible" => pure (.closed episode.sequence classification .notVisible, current)
      | "superseded" =>
        let some opening := previous | throw "superseded episode lacks opening evidence"
        pure (.closed episode.sequence classification .superseded, opening)
      | _ => throw "unexpected detector episode close reason"
  return ⟨run.owner.runId, 0, wall, evidence, body⟩

private def ScreenMonitor.pause (screen : ScreenMonitor) : ScreenMonitor :=
  {screen with
    episodes := {screen.episodes with
      active := screen.episodes.active.map fun active => {active with visible := false}
      candidate := none
      clearSince := none}
    refresh := true}

private def flushScreenTransitions (state : State) : Except String (State × List Effect) := do
  let mut next := state
  let mut remaining := state.screen.pending
  let mut effects := []
  for transition in state.screen.pending do
    let (updated, emitted) ← queueEvent next transition true
    effects := effects ++ emitted
    next := updated
    if !emitted.contains (.eventQueued transition.body.kind) then
      next := {next with screen := next.screen.pause}
      break
    remaining := remaining.drop 1
  return ({next with screen := {next.screen with pending := remaining}}, effects)

private def observeFrame (state : State) (wall : String) (frame : Terminal.Snapshot)
    (idle : Bool) : Except String (State × List Effect) := do
  if Events.writeHoldsInput state.writer || !state.screen.pending.isEmpty then
    return ({state with screen := state.screen.pause}, [])
  let run := state.durable.run
  let sequence ← frameSequence frame
  let backend ← Detector.Backend.parse run.backend
  let (observation, semantic) := Detector.inspectFrame backend .member frame
  let (episodes, events) := Detector.observeEpisode state.screen.episodes state.now observation semantic
  let effects := [Effect.screenObserved sequence idle]
  if events.isEmpty then
    return ({state with screen := {state.screen with episodes, refresh := false}}, effects)
  let current ← Events.lifecycleEvidence run observation.ruleId sequence
  let pending ← events.mapM (episodeTransition run wall current state.screen.openingEvidence)
  let screen := {state.screen with
    episodes
    openingEvidence := if episodes.active.isSome then some current else none
    pending
    refresh := false}
  let (next, emitted) ← flushScreenTransitions {state with screen}
  return (next, effects ++ emitted)

private def idleObservation (state : State) (wall : String) :
    Except String (State × List Effect) := do
  let (next, effects) ← flushScreenTransitions state
  if !next.screen.refresh && !Detector.recheckDue next.screen.episodes next.now then
    return (next, effects)
  let some terminal := next.screen.terminal | return (next, effects)
  let (observed, emitted) ← observeFrame next wall (Terminal.snapshot terminal) true
  return (observed, effects ++ emitted)

private def resize (state : State) (rows cols : Nat) (claimed : UInt64) (wall : String)
    (classify : Bool) : Except String (State × List Effect) := do
  let terminal ← match state.screen.terminal with
    | none => Terminal.initial rows cols
    | some terminal => Terminal.resize terminal rows cols
  let frame := Terminal.snapshot terminal
  let sequence ← frameSequence frame
  check (sequence == claimed) "child output observation sequence changed"
  let episodes := {state.screen.episodes with
    active := state.screen.episodes.active.map fun active => {active with visible := false}}
  let next := {state with screen := {state.screen with terminal := some terminal, episodes}, outputSeq := sequence}
  if classify then idleObservation next wall else return (next, [])

private def transport (state : State) (reads : List Lifecycle.OuterRead) (written : Nat)
    (childOutput : List UInt8) (displayAccepted : Nat) (observeSeq : UInt64)
    (wall : String) (classify : Bool) :
    Except String (State × List Effect) := do
  let outer ← Lifecycle.transportTick state.outer reads written
  let received := reads.flatMap fun read =>
    match read with | .bytes bytes => bytes | _ => []
  let requested := state.outer.queue ++ received
  let queued := state.display ++ childOutput
  check (queued.length <= 262144 && displayAccepted <= queued.length) "invalid outer display write count"
  let effects := (if requested.isEmpty then [] else [Effect.transportInput requested outer.written]) ++
    (if displayAccepted == 0 then [] else [.transportOutput (queued.take displayAccepted)]) ++
    (if outer.eofReported && (!state.outer.eof || !state.outer.queue.isEmpty) then [.outerEof] else [])
  let next := {state with outer := outer.state, display := queued.drop displayAccepted}
  if childOutput.isEmpty then
    check (observeSeq == state.outputSeq) "child output observation sequence changed"
    if classify then
      let (observed, emitted) ← idleObservation next wall
      return (observed, effects ++ emitted)
    return (next, effects)
  let some terminal := state.screen.terminal | throw "child output requires a raw viewport"
  let (terminal, frames) := Terminal.feed terminal ⟨childOutput.toArray⟩
  let sequence ← frameSequence (Terminal.snapshot terminal)
  check (sequence == observeSeq) "child output observation sequence changed"
  let (ready, pendingEffects) ← flushScreenTransitions
    {next with screen := {next.screen with terminal := some terminal}, outputSeq := sequence}
  let mut next := ready
  let mut emitted := effects ++ pendingEffects
  if classify then
    for frame in frames do
      let (observed, frameEffects) ← observeFrame next wall frame false
      next := observed
      emitted := emitted ++ frameEffects
  return (next, emitted)

private def freshGapEvents (state : State) (wall : String) :
    Except String (List Events.Transition) := do
  let run := state.durable.run
  let evidence ← Events.lifecycleEvidence run "runner-lifecycle" state.outputSeq
  let some started := state.gapWall | throw "pending observation gap lacks its start time"
  let count := some state.writer.gapCount
  return [⟨run.owner.runId, 0, started, evidence, .gap .storagePressure count (some started) none⟩,
    ⟨run.owner.runId, 0, wall, evidence, .gap .storageRecovered count (some started) (some wall)⟩]

private def serviceWriter (state : State) (observation : Option WorkerEvidence)
    (stopAt : Option Nat) (wall : String) : Except String (State × List Effect) := do
  let due := !state.writer.fenced && !state.writer.queue.isEmpty && state.now >= state.writer.retryAt &&
    stopAt.all (state.now < ·)
  if !due then
    check observation.isNone "event writer observation has no due transaction"
    return (state, [])
  let some observed := observation | throw "due event transaction lacks a host response"
  let head :: rest := state.writer.queue | throw "due event transaction has an empty worker queue"
  let seq := nextSequence state
  let sequence := if head.eventSeq == 0 then seq else head.eventSeq
  check (observed.reply.responseAt >= state.now) "event writer reply predates its request"
  check ((observed.replacement.all (fun reply => reply.responseAt >= observed.reply.responseAt)))
    "replacement writer reply predates its request"
  let writer := {state.writer with queue := {head with eventSeq := sequence} :: rest}
  let context := {observed.context with receipts := activeReceipts state, mode := .live}
  let deadline := Events.writeDeadline state.now stopAt
  let result ← Events.serviceWriter state.durable writer context state.now stopAt observed.reply
    observed.replacement wall
  let opensGap := stopAt.isNone && result.effect == .retrySame && writer.gapStarted.isNone
  let counted := if result.writer.fenced then
    {result.writer with unsaved := result.writer.unsaved + state.screen.pending.length}
    else if opensGap then {result.writer with gapStarted := some state.now, gapCount := 1}
    else result.writer
  let replacementEffects := if result.replacement.isSome then
    [Effect.eventTransaction sequence (Events.writeDeadline (max state.now observed.reply.responseAt) stopAt)]
    else []
  let hasHold := Events.writeHoldsInput result.writer
  let newHold := stopAt.isNone && !Events.writeHoldsInput writer && hasHold
  let diagnostic := match result.effect with
    | .fenceAndCount =>
      counted.writerDiagnostic.toList.map (Effect.writerFenced counted.unsaved)
    | .retrySame => [Effect.writerRetry sequence result.writer.retryAt]
    | _ => []
  let heldEffects := if newHold then [Effect.holdProgrammaticInput] else []
  let replied := if result.replacement.isSome then
    observed.replacement.elim observed.reply.responseAt Events.CommitObservation.responseAt
    else observed.reply.responseAt
  let screen := if counted.fenced then {state.screen.pause with pending := []}
    else if newHold then state.screen.pause else state.screen
  let next := {
    state with
    durable := result.state
    writer := counted
    now := replied
    gapWall := if newHold then some wall else state.gapWall
    screen
  }
  let effects := [Effect.eventTransaction sequence deadline] ++ replacementEffects ++
    eventEffects state.durable result.state ++ diagnostic ++ heldEffects
  if !counted.fenced && counted.queue.isEmpty && next.screen.pending.isEmpty && stopAt.isNone then
    if counted.gapStarted.isSome then
      let gap ← freshGapEvents next wall
      let clean := {counted with queue := gap, gapStarted := none}
      return ({next with writer := clean, gapWall := none},
        effects ++ [.eventQueued .degraded, .eventQueued .degraded, .resumeClassification])
  return (next, effects)

private def diagnosticResult (outcome : Except String α) : List String :=
  match outcome with | .ok _ => [] | .error cause => [cause]

private def signalAll (targets : List ProcessObservation) (kill : Bool) :
    Except String (List Effect × List String) := do
  let mut effects := []
  let mut errors := []
  for process in targets do
    if Lifecycle.maySignal process.expected process.actual true then
      let some outcome := process.signalResult | throw "verified descendant lacks a signal result"
      effects := effects ++ [if kill then .kill process.expected else .terminate process.expected]
      errors := errors ++ diagnosticResult outcome
    else
      check process.signalResult.isNone "signal result supplied for an unverified descendant"
      if process.actual == .unknown then
        errors := errors ++ ["owned descendants remain unconfirmed"]
  return (effects, errors)

private def nativeExitBody : Lifecycle.NativeExit → Events.EventBody
  | .code code => .exited (some code) none
  | .signal signal => .exited none (some signal)

private def recordNativeExit (state : State) (native : Lifecycle.NativeExit) (wall : String) :
    Except String (State × List Effect) := do
  let run := state.durable.run
  let openEpisode := state.durable.interactions.find? (fun i =>
    i.runId == run.owner.runId && i.closed.isNone)
  let (episodes, events) := Detector.closeEpisode state.screen.episodes true false
  let next := {state with screen := {state.screen with episodes, openingEvidence := none, refresh := false}}
  let closing ← match events with
    | [.closed active _] => do
      let some evidence := state.screen.openingEvidence | throw "exiting episode lacks opening evidence"
      pure (some (Events.Transition.mk run.owner.runId 0 wall evidence
        (.closed active.sequence (← episodeClassification active) .processExited)))
    | [] => pure (openEpisode.bind fun interaction =>
      if (state.writer.queue ++ state.screen.pending).any (fun transition => match transition.body with
          | .closed episode _ _ => episode == interaction.episode
          | _ => false) then none
      else some ⟨run.owner.runId, 0, wall, interaction.openingEvidence,
        .closed interaction.episode interaction.classification .processExited⟩)
    | _ => throw "invalid detector process-exit transition"
  let results ← Events.unpublishedResults next.durable (activeReceipts next)
  let evidence ← Events.lifecycleEvidence run "runner-lifecycle" state.outputSeq
  let required := results.filter fun result =>
    !(next.writer.queue ++ next.screen.pending).any (fun already => already.body == result)
  let terminal := (required ++ [nativeExitBody native]).map fun body =>
    Events.Transition.mk run.owner.runId 0 wall evidence body
  let pending := next.screen.pending ++ closing.toList ++ terminal
  if next.writer.fenced then
    let writer := {next.writer with unsaved := next.writer.unsaved + pending.length}
    return ({next with writer, screen := {next.screen with pending := []}}, [])
  flushScreenTransitions {next with screen := {next.screen with pending}}

private def stopStart (state : State) (report : StopEvidence) :
    Except String (State × List Effect) := do
  check (report.reason != .nativeExit || report.native.isSome) "native exit remains unconfirmed"
  check (report.reason != .outerEof || state.outer.eof) "outer terminal is still open"
  check (report.reason != .runnerFailure || report.runnerDiagnostic.isSome) "missing runner failure"
  let deadlines := Lifecycle.shutdownDeadlines state.now none
  let (signals, diagnostics) ← signalAll report.descendants false
  let cleanup : Shutdown := ⟨report.reason, state.now, deadlines, report.native,
    report.descendants.map ProcessObservation.expected, report.runnerDiagnostic.toList ++ diagnostics,
    false, false, false, report.receiptCommit⟩
  let next := {state with phase := .shuttingDown cleanup}
  return (next, [Effect.holdProgrammaticInput] ++ signals ++ [.waitChildUntil deadlines.child])

private def finishStoppedInputs (state : State) (cleanup : Shutdown) (wall : String) :
    Except String (State × Shutdown × List Effect) := do
  let mut effects := []
  let mut next := state
  let mut progress := cleanup
  let ready := (activeReceipts next).any (fun input =>
    input.runId == state.durable.run.owner.runId && input.state == .ready && input.deferred.isSome)
  check (ready == cleanup.receiptCommit.isSome) "shutdown receipt transaction observation mismatch"
  if let some commit := cleanup.receiptCommit then
    effects := effects ++ [.cancelQueuedInputs cleanup.deadlines.storage]
    let reasons := diagnosticResult commit
    progress := {cleanup with errors := cleanup.errors ++ reasons}
  if cleanup.receiptCommit.any (fun result => match result with | .ok () => true | .error _ => false) then
    let runId := next.durable.run.owner.runId
    let inputs := next.durable.inputs.map fun input =>
      let r := input.receipt
      if r.runId == runId && r.state == .ready && r.deferred.isSome then
        let receipt := {
          r with
          state := .settledNotSubmitted
          method := none
          reason := some "runner_stopped"
        }
        {input with receipt, updatedAt := wall}
      else input
    let receiptEffects := inputs.filterMap fun input =>
      if next.durable.inputs.any (fun old => old.receipt.id == input.receipt.id &&
          old.receipt.state != input.receipt.state) then
        some (Effect.recoveryReceipt input.receipt.id input.receipt.state input.receipt.reason)
      else none
    next := {next with durable := {next.durable with inputs}}
    effects := effects ++ receiptEffects
  if !cleanup.receiptCommit.any (fun result => match result with | .ok () => false | .error _ => true) then
    if let some native := cleanup.native then
      let (after, emitted) ← recordNativeExit next native wall
      next := after
      effects := effects ++ emitted
  return (next, progress, effects)

private def durableNativeExit (state : State) (native : Lifecycle.NativeExit) : Bool :=
  let run := state.durable.run
  run.status == .exited && state.durable.events.any fun row =>
    let event := row.original
    event.runId == run.owner.runId && event.body == nativeExitBody native &&
      run.endedAt == some event.observedAt &&
      match event.body with
      | .exited code _ => run.exitCode == code
      | _ => false

private def noteReap (cleanup : Shutdown) (result : Except String (Option Lifecycle.NativeExit)) :
    Shutdown :=
  match result with
  | .error cause => {cleanup with errors := cleanup.errors ++ [cause]}
  | .ok none => cleanup
  | .ok (some native) =>
    match cleanup.native with
    | none => {cleanup with native := some native}
    | some previous =>
      if previous == native then cleanup
      else {cleanup with errors := cleanup.errors ++ ["conflicting final native exit status"]}

private def shutdownStep (state : State) (entered : Shutdown) (observed : ShutdownTurn) (wall : String) :
    Except String (State × List Effect) := do
  let mut cleanup := entered
  let mut next := state
  let mut effects := []
  let childDue := !cleanup.ptyClosed && state.now >= cleanup.deadlines.child
  if childDue then
    let some reaped := observed.reap | throw "due child cleanup has no reap observation"
    let some close := observed.close | throw "due child cleanup has no PTY close result"
    check (observed.survivors.map ProcessObservation.expected == cleanup.heldDescendants)
      "shutdown descendants do not match pinned generations"
    let (issued, errors) ← signalAll observed.survivors true
    cleanup := noteReap cleanup reaped
    cleanup := {
      cleanup with
      errors := cleanup.errors ++ errors ++ diagnosticResult close
      ptyClosed := true
    }
    effects := effects ++ issued ++ [.closePty, .displayUntil cleanup.deadlines.display]
  else
    check (observed.reap.isNone && observed.close.isNone && observed.survivors.isEmpty)
      "child cleanup observation has no due operation"
  if !cleanup.outputEnded && state.now >= cleanup.deadlines.display then
    let some flushed := observed.flushed | throw "display cutoff requires a flush result"
    match flushed with
    | .error cause => cleanup := {cleanup with errors := cleanup.errors ++ [cause]}
    | .ok delivered =>
      check (delivered <= state.display.length) "display cutoff accepted too many bytes"
      if delivered > 0 then effects := effects ++ [.transportOutput (state.display.take delivered)]
      let dropped := state.display.length - delivered
      if dropped > 0 then
        let detail := s!"display truncated: {dropped} undelivered bytes"
        cleanup := {cleanup with errors := cleanup.errors ++ [detail]}
        effects := effects ++ [.displayTruncated dropped, .diagnostic detail]
    next := {next with display := []}
    cleanup := {cleanup with outputEnded := true}
    if state.now < cleanup.deadlines.storage then
      let (after, progress, emitted) ← finishStoppedInputs next cleanup wall
      next := after
      cleanup := progress
      effects := effects ++ emitted
  else check observed.flushed.isNone "display flush result has no due operation"
  if !cleanup.writerJoined && state.now >= cleanup.deadlines.storage then
    let some joinedAt := observed.joinedAt | throw "storage cutoff requires a writer join observation"
    check (joinedAt >= cleanup.deadlines.storage && joinedAt <= state.now &&
      joinedAt <= cleanup.deadlines.join) "writer did not join within its deadline"
    effects := effects ++ [.stopWriter cleanup.deadlines.storage cleanup.deadlines.join]
    let unsaved := next.writer.queue.length + next.screen.pending.length + next.writer.unsaved
    let gap := if next.writer.gapStarted.isSome then next.writer.gapCount else 0
    if joinedAt > cleanup.deadlines.storage then
      cleanup := {cleanup with errors := cleanup.errors ++ ["shutdown exceeded its original storage deadline"]}
    if unsaved > 0 || gap > 0 then
      let detail := s!"pending events={unsaved} unsaved observation gap={gap}"
      cleanup := {cleanup with errors := cleanup.errors ++ [detail]}
      effects := effects ++ [.diagnostic detail]
    let writer := {next.writer with queue := [], unsaved := unsaved}
    next := {next with writer, screen := {next.screen with pending := []}}
    cleanup := {cleanup with writerJoined := true}
  else check observed.joinedAt.isNone "writer join result has no due operation"
  if cleanup.ptyClosed && cleanup.outputEnded && cleanup.writerJoined then
    let some restored := observed.restored | throw "shutdown lacks terminal restoration evidence"
    let some commit := observed.cleanupCommit | throw "shutdown lacks cleanup storage response"
    let baseReasons := cleanup.errors ++ diagnosticResult restored
    let nativeError := match cleanup.native with
      | none => ["native exit remains unconfirmed"]
      | some native =>
        if !baseReasons.isEmpty || durableNativeExit next native then []
        else ["started child has no matching durable exit evidence"]
    let reasons := baseReasons ++ nativeError
    let recorded := match commit with
      | .ok () => {next with cleanupComplete := reasons.isEmpty, cleanupDiagnostics := reasons}
      | .error _ => next
    let persistedError := match commit with
      | .ok () => []
      | .error cause => ["cleanup evidence pending: " ++ cause]
    let diagnostics := reasons ++ persistedError
    let status ← Lifecycle.runnerExitStatus cleanup.native diagnostics.isEmpty
    return finish recorded (.terminated status cleanup.native diagnostics)
      (effects ++ [.restoreTerminal, .cleanupTransaction cleanup.deadlines.storage] ++
        persistedError.map Effect.diagnostic ++ [.releaseOwnership])
  check (observed.restored.isNone && observed.cleanupCommit.isNone)
    "shutdown completion ahead of PTY, display and writer cleanup"
  return ({next with phase := .shuttingDown cleanup}, effects)

private def settleInputRows (inputRows : List Events.InputRow) (receipts : List Events.Receipt)
    (wall : String) : List Events.InputRow :=
  inputRows.map fun input =>
    match receipts.find? (fun r => r.id == input.receipt.id) with
    | some receipt =>
      if receipt == input.receipt then input else {input with receipt := receipt, updatedAt := wall}
    | none => input

private def recoveryEffects (previous after : State) : List Effect :=
  after.durable.inputs.filterMap fun input =>
    if previous.durable.inputs.any (fun row =>
        row.receipt.id == input.receipt.id && row.receipt.state != input.receipt.state) then
      some (.recoveryReceipt input.receipt.id input.receipt.state input.receipt.reason)
    else none

private def recoverStart (state : State) (report : RecoveryEvidence) (callerDeadline : Nat) :
    Except String (State × List Effect) := do
  let run := state.durable.run
  let bound := Lifecycle.recoveryDeadline state.now callerDeadline
  let observed : Lifecycle.RecoveryEvidence := ⟨report.pinnedPlacementMatches, run.status,
    state.cleanupComplete, Lifecycle.verifiedTerminated run.owner.process report.ownerProcess,
    report.matchingHealth,
    report.creatorProcess.any (fun (creator, current) => !Lifecycle.verifiedTerminated creator current),
    report.path⟩
  let probe := Effect.probeRecovery run.owner.runId bound
  check (report.completedAt >= state.now) "recovery reply predates its request"
  let action ← Lifecycle.recoveryAction observed
  match action with
  | .recovered =>
    return finish {state with now := report.completedAt}
      (.recovered run.status state.cleanupDiagnostics) [probe]
  | .liveOrUnreachable =>
    return finish {state with now := report.completedAt} .liveOrUnreachable [probe]
  | .normalTakeover | .databaseOnlyTakeover =>
    let done := fun cause =>
      finish {state with now := report.completedAt} (.recoveryFailed cause)
        [probe, .recoveryTransaction bound]
    if report.completedAt >= bound then return done "operation exceeded its deadline"
    match report.outcome with
    | .error cause => return done cause
    | .ok () =>
      let ctx := {report.context with receipts := activeReceipts state}
      if action == .databaseOnlyTakeover then
        if report.recheckedPath != some report.path then
          return finish {state with now := report.completedAt} .liveOrUnreachable
            [probe, .recoveryTransaction bound]
        match Events.databaseOnlyRecovery state.durable ctx observed report.nextOwner
          report.writes report.endedWall with
        | .error cause => return done cause
        | .ok (durable, receipts, diagnostic) =>
          let records := settleInputRows state.durable.inputs receipts report.endedWall
          let after := {
            state with
            now := report.completedAt
            durable := {durable with inputs := records}
            cleanupComplete := true
            cleanupDiagnostics := state.cleanupDiagnostics ++ diagnostic.toList
            writer := {state.writer with queue := [], gapCount := state.writer.gapCount + 1}
          }
          let newEvents := eventEffects state.durable durable
          let beforeReceipt := newEvents.takeWhile (fun effect => match effect with
            | .eventCommitted seq _ _ =>
              !(durable.events.any (fun row => row.original.eventSeq == seq && row.original.body.kind == .result))
            | _ => true)
          let effects := [probe, .recoveryTransaction bound,
            .transferOwnership run.owner.runId durable.run.owner.epoch .reconciler] ++ beforeReceipt ++
            recoveryEffects state after ++ newEvents.drop beforeReceipt.length ++ [.releaseOwnership]
          return finish after (.recovered durable.run.status after.cleanupDiagnostics) effects
      check report.writes.isEmpty "normal ownership takeover cannot bundle future event responses"
      let owner ← Lifecycle.takeover ctx.requestedOwner run.owner report.nextOwner action
      check (ctx.selectedDatabase == run.owner.database) "database identity changed"
      let plan ← Events.planRecovery state.durable ctx.receipts false
      let origin := run.recoveryOriginStatus <|> some run.status
      let after := setRun state {run with owner, status := .recovering, recoveryOriginStatus := origin}
      let after := {
        after with
        now := report.completedAt
        phase := .recovering ⟨bound, plan.terminal, plan.records, plan.receipts⟩
      }
      return (after, [probe, .acquireOwnership run.owner.runId owner.lock, .recoveryTransaction bound,
        .transferOwnership run.owner.runId owner.epoch .reconciler])

private def recoveryStep (state : State) (resume : Recovering) (context : Events.Context)
    (write : Option Events.RecoveryWrite) (response : Except String Unit) (wall : String) :
    Except String (State × List Effect) := do
  let request := Effect.recoveryTransaction resume.deadline
  if state.now >= resume.deadline then
    return finish state (.recoveryFailed "operation exceeded its deadline") [request, .releaseOwnership]
  if let .error cause := response then return finish state (.recoveryFailed cause) [request, .releaseOwnership]
  let run := state.durable.run
  check (context.requestedOwner == run.owner && context.selectedDatabase == run.owner.database)
    "recovery ownership changed before CAS"
  let updateReceipts := fun (s : State) =>
    {s with durable := {s.durable with inputs := settleInputRows s.durable.inputs resume.receipts wall}}
  match resume.remaining with
  | [] =>
    check write.isNone "unexpected event response after recovery records"
    let next := updateReceipts state
    let completed := setRun next {run with status := resume.target, endedAt := run.endedAt <|> some wall}
    let completed := {completed with cleanupComplete := true, writer := {completed.writer with queue := []}}
    return finish completed (.recovered resume.target completed.cleanupDiagnostics)
      ([request] ++ recoveryEffects state completed ++ [.releaseOwnership])
  | body :: rest =>
    let some observed := write | throw "recovery event transaction lacks an allocation observation"
    let before := if body.kind == .result then updateReceipts state else state
    let metadata ← match body with
      | .closed episode _ _ =>
        let some interaction := before.durable.interactions.find? (fun i =>
          i.runId == run.owner.runId && i.episode == episode)
          | throw "pending recovery interaction missing"
        pure interaction.openingEvidence
      | _ => Events.lifecycleEvidence run "runtime-recovery" 0
    let transition : Events.Transition := ⟨run.owner.runId, nextSequence state, observed.observedAt, metadata, body⟩
    let eventContext := {context with
      mode := .recovery
      receipts := activeReceipts before
      allocation := observed.ids
    }
    let (after, _, fresh) ← Events.persist before.durable eventContext transition
    check fresh "recovery requires a fresh event transition"
    return ({before with durable := after, phase := .recovering {resume with remaining := rest}},
      [request] ++ recoveryEffects state before ++ eventEffects before.durable after)

def initial (scenario : Scenario) (durable : Events.State) (now : Nat)
    (previousCleanup : Bool) (diagnostics : List String) : Except String State := do
  let run := durable.run
  let phase ← match scenario with
    | .create config => do
      check (config.runId == run.owner.runId && run.owner.kind == .creator &&
        run.owner.epoch == 1 && run.status == .starting && durable.events.isEmpty &&
        durable.interactions.isEmpty && durable.messages.isEmpty && durable.inputs.isEmpty &&
        !previousCleanup && diagnostics.isEmpty && run.endedAt.isNone && run.exitCode.isNone &&
        run.recoveryOriginStatus.isNone)
        "creation requires a fresh run"
      pure (.creating {origin := now, creator := run.owner})
    | .attached id => do
      check (id == run.owner.runId && run.owner.kind == .runner && run.owner.epoch > 0 &&
        (run.status == .running || run.status == .degraded) && !previousCleanup)
        "attached runtime requires a live recorded owner"
      pure .live
    | .recover id limit => do
      check (id == run.owner.runId && run.owner.epoch > 0 && now < limit)
        "recovery requires a recorded run within its original deadline"
      pure .recoverable
  let nextEpisode := durable.interactions.foldl
    (fun next interaction => if interaction.runId == run.owner.runId then max next (interaction.episode + 1)
      else next) 1
  return {
    durable := durable
    phase := phase
    now := now
    cleanupComplete := previousCleanup
    cleanupDiagnostics := diagnostics
    screen := {episodes := {nextSequence := nextEpisode}}
  }

private def monotonic (previous : State) (turn : Turn) : Except String State := do
  check (turn.now >= previous.now) "runtime turn moved backwards"
  check (Events.validTimestamp turn.wall) "runtime turn requires an RFC 3339 wall observation"
  return {previous with now := turn.now}

private def recoveryLimit (scenario : Scenario) (now : Nat) : Nat :=
  match scenario with | .recover _ limit => limit | _ => now + 5000

private def applyTurn (scenario : Scenario) (state : State) (turn : Turn) :
    Except String (State × List Effect) := do
  match state.phase, turn.action with
  | .creating pending, .creation observation =>
    let .create config := scenario | throw "creation turn requires a creation scenario"
    createStep config state pending observation
  | .compensating cleanup, .compensation result => compensationStep state cleanup result
  | .live, .observe transition =>
    check (transition.body.kind != .opened && transition.body.kind != .closed)
      "screen episode transitions require raw terminal observations"
    let (observed, effects) ← idleObservation state turn.wall
    let (after, queued) ← queueEvent observed transition
    return (after, effects ++ queued)
  | .live, .transport reads written output displayAccepted seq =>
    transport state reads written output displayAccepted seq turn.wall true
  | .live, .resize rows cols seq => resize state rows cols seq turn.wall true
  | .live, .service worker none =>
    let (observed, effects) ← idleObservation state turn.wall
    let (after, written) ← serviceWriter observed worker none turn.wall
    return (after, effects ++ written)
  | .live, .stop snapshot => stopStart state snapshot
  | .live, .ownerLost observed | .shuttingDown _, .ownerLost observed =>
    check (Lifecycle.verifiedTerminated state.durable.run.owner.process observed)
      "recorded runtime owner remains live or unreachable"
    return ({state with phase := .recoverable}, [.holdProgrammaticInput])
  | .shuttingDown cleanup, .transport reads written output displayAccepted seq =>
    check (!cleanup.ptyClosed && state.now < cleanup.deadlines.child)
      "transport is beyond the child shutdown deadline"
    transport state reads written output displayAccepted seq turn.wall cleanup.native.isNone
  | .shuttingDown cleanup, .resize rows cols seq =>
    check (!cleanup.ptyClosed && state.now < cleanup.deadlines.child)
      "transport is beyond the child shutdown deadline"
    resize state rows cols seq turn.wall cleanup.native.isNone
  | .shuttingDown cleanup, .service worker observed =>
    let (ready, screenEffects) ← if state.now >= cleanup.deadlines.storage then pure (state, [])
      else if cleanup.native.isNone && !cleanup.ptyClosed && state.now < cleanup.deadlines.child then
        idleObservation state turn.wall else flushScreenTransitions state
    let (next, writerEffects) ← serviceWriter ready worker (some cleanup.deadlines.storage) turn.wall
    let acting := (!cleanup.ptyClosed && state.now >= cleanup.deadlines.child) ||
      (!cleanup.outputEnded && state.now >= cleanup.deadlines.display) ||
      (!cleanup.writerJoined && state.now >= cleanup.deadlines.storage)
    if acting then
      let some response := observed | throw "shutdown service lacks due cleanup observations"
      let (after, shutdownEffects) ← shutdownStep next cleanup response turn.wall
      return (after, screenEffects ++ writerEffects ++ shutdownEffects)
    check observed.isNone "shutdown service supplied an observation before a cleanup boundary"
    return (next, screenEffects ++ writerEffects)
  | .recoverable, .recover observed => recoverStart state observed (recoveryLimit scenario state.now)
  | .recovering resume, .advanceRecovery context write response =>
    recoveryStep state resume context write response turn.wall
  | .done _, _ => throw "runtime invocation already completed"
  | _, _ => throw "turn is not admissible in the runtime phase"

private def creationEffectAllowed (phase : Phase) : Effect → Bool
  | .writeDescriptor .. => phaseIs .reserved
  | .spawnPane .. => phaseIs .descriptorWritten
  | .publishPlacement .. => phaseIs .prepared
  | .spawnChild argv cwd environment =>
    match phase with
    | .creating pending =>
      pending.phase == .startSent && pending.pane.isSome && pending.startBytes.isSome &&
        pending.childSpec == some (argv, cwd, environment)
    | _ => false
  | .recordRunning .. => phaseIs .childSpawned
  | _ => true
where
  phaseIs (expected : Lifecycle.CreationPhase) : Bool :=
    match phase with
    | .creating pending => pending.phase == expected
    | _ => false

def step (scenario : Scenario) (previous : State) (turn : Turn) :
    Except String (State × List Effect) :=
  match previous.phase with
  | .done _ => .error "runtime invocation already completed"
  | _ => do
    let state ← monotonic previous turn
    let (after, effects) ← applyTurn scenario state turn
    if effects.all (creationEffectAllowed previous.phase) then return (after, effects)
    throw "creation effect does not match the current handshake phase"

@[spec_entry] theorem spawnChildRequiresStart
    {scenario : Scenario} {before after : State} {turn : Turn} {effects : List Effect}
    {argv : List String} {cwd : String} {environment : List (String × String)}
    (accepted : step scenario before turn = .ok (after, effects))
    (spawned : Effect.spawnChild argv cwd environment ∈ effects) :
    ∃ pending : CreationState, before.phase = .creating pending ∧ pending.phase = .startSent ∧
      pending.pane.isSome = true ∧ pending.startBytes.isSome = true ∧
      pending.childSpec = some (argv, cwd, environment) := by
  have allowed : effects.all (creationEffectAllowed before.phase) = true := by
    unfold step at accepted
    split at accepted
    · contradiction
    · cases clock : monotonic before turn with
      | error => simp [clock, bind, Except.bind] at accepted
      | ok state =>
        cases applied : applyTurn scenario state turn with
        | error => simp [clock, applied, bind, Except.bind] at accepted
        | ok pair =>
          obtain ⟨next, emitted⟩ := pair
          simp only [clock, applied, bind, Except.bind] at accepted
          split at accepted
          · cases accepted
            assumption
          · contradiction
  have valid := List.all_eq_true.mp allowed _ spawned
  cases h : before.phase <;> simp [creationEffectAllowed, h] at valid
  exact ⟨_, rfl, valid.1.1.1, valid.1.1.2, valid.1.2, valid.2⟩

def run (scenario : Scenario) (state : State) :
    List Turn → Except String (State × List Effect)
  | [] => .ok (state, [])
  | turn :: rest => do
    let (next, first) ← step scenario state turn
    let (final, later) ← run scenario next rest
    return (final, first ++ later)

def observation (state : State) (effects : List Effect) : Observation :=
  match state.phase with
  | .done result => .completed effects (visible state) result
  | _ => .runningPrefix effects (visible state)

def runObservation (scenario : Scenario) (state : State) (turns : List Turn) :
    Except String Observation := do
  let (final, effects) ← run scenario state turns
  return observation final effects

inductive Reachable (scenario : Scenario) : State → Prop where
  | initial (durable : Events.State) (now : Nat) (clean : Bool) (diagnostics : List String)
      (state : State) (started : Runtime.initial scenario durable now clean diagnostics = .ok state) :
      Reachable scenario state
  | advance (state after : State) (turn : Turn) (effects : List Effect)
      (prior : Reachable scenario state) (accepted : step scenario state turn = .ok (after, effects)) :
      Reachable scenario after

def Accepts (scenario : Scenario) (state : State) (turns : List Turn) (observed : Observation) : Prop :=
  Reachable scenario state ∧ runObservation scenario state turns = .ok observed

def Observation.effects : Observation → List Effect
  | .runningPrefix effects _ | .completed effects _ _ => effects

theorem rejectsChangedEffects (accepted : Accepts scenario state turns observed)
    (changed : altered.effects ≠ observed.effects) :
    ¬ Accepts scenario state turns altered := by
  intro other
  have eq := Except.ok.inj (other.2.symm.trans accepted.2)
  exact changed (congrArg Observation.effects eq)

theorem noTurnsAfterCompletion (scenario : Scenario) (state : State) (result : Completion)
    (done : state.phase = .done result) (turn : Turn) :
    ∀ after effects, step scenario state turn ≠ .ok (after, effects) := by
  intro after effects accepted
  simp [step, done] at accepted

attribute [spec_entry] initial visible step runObservation Reachable Accepts
  rejectsChangedEffects noTurnsAfterCompletion

end Runtime
