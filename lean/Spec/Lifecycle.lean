import Spec.Guide
import Spec.Digest
import Spec.Wire

namespace Lifecycle

structure FileIdentity where
  device : UInt64
  inode : UInt64
  deriving DecidableEq, Repr

structure DatabaseIdentity where
  canonicalPath : String
  instanceId : String
  file : FileIdentity
  deriving DecidableEq, Repr

def databaseIdentityPreimage (database : DatabaseIdentity) : Except String String :=
  Wire.canonical (.obj [("canonical_path", .str database.canonicalPath),
    ("instance_id", .str database.instanceId), ("device", .num ⟨database.file.device.toNat, 0⟩),
    ("inode", .num ⟨database.file.inode.toNat, 0⟩)])

def databaseNamespace (database : DatabaseIdentity) : Except String String := do
  let preimage ← databaseIdentityPreimage database
  let hash ← Digest.sha256 preimage.toUTF8
  let mut value := 0
  for digit in hash.toList do
    let code := digit.toNat
    let nibble := if digit.isDigit then code - '0'.toNat else code - 'a'.toNat + 10
    value := value * 16 + nibble
  let symbols := (List.range 26).map fun index =>
    let n := value / 2 ^ (256 - (index + 1) * 5) % 32
    Char.ofNat (if n < 26 then 'a'.toNat + n else '2'.toNat + n - 26)
  return String.ofList symbols

structure Paths where
  namespaceDir : String
  manifest : String
  runDir : String
  descriptor : String
  ownerLock : String
  controlSocket : String
  deriving DecidableEq, Repr

def runtimePaths (database : DatabaseIdentity) (runId : Nat) : Except String Paths := do
  if runId == 0 then throw "runtime run ID must be positive"
  let pieces := database.canonicalPath.splitOn "/"
  if !database.canonicalPath.startsWith "/" || database.canonicalPath.endsWith "/" then
    throw "runtime database requires an absolute canonical file path"
  let ns ← databaseNamespace database
  let parent := String.intercalate "/" pieces.dropLast
  let namespaceDir := parent ++ "/.cafleet-runs/" ++ ns
  let runDir := namespaceDir ++ "/" ++ toString runId
  return ⟨namespaceDir, namespaceDir ++ "/identity.json", runDir, runDir ++ "/launch.json",
    runDir ++ "/owner.lock", runDir ++ "/control.sock"⟩

inductive ManifestObservation where
  | absent | present (database : DatabaseIdentity)
  deriving DecidableEq, Repr

def validateManifest (selected : DatabaseIdentity) (observation : ManifestObservation) :
    Except String Bool :=
  match observation with
  | .absent => .ok true
  | .present present =>
    if present == selected then .ok false else .error "runtime namespace identity collision"

structure ProcessIdentity where
  pid : Nat
  started : String
  deriving DecidableEq, Repr

def linuxProcessIdentity (pid : Nat) (bootId stat : String) : Except String ProcessIdentity := do
  let tail ← match (stat.splitOn ")").reverse with
    | final :: _ :: _ => pure final
    | _ => throw "malformed process stat"
  let fields := (tail.splitOn " ").filter (!·.isEmpty)
  let some start := fields[19]? | throw "missing process birth time"
  return ⟨pid, bootId.trimAscii.toString ++ ":" ++ start⟩

def macProcessIdentity (pid : Nat) (seconds microseconds : Int) : ProcessIdentity :=
  ⟨pid, toString seconds ++ ":" ++ toString microseconds⟩

inductive OwnerKind where
  | creator | runner | reconciler
  deriving DecidableEq, Repr

structure Ownership where
  database : DatabaseIdentity
  runId : Nat
  epoch : Nat
  kind : OwnerKind
  process : ProcessIdentity
  directory : FileIdentity
  lock : FileIdentity
  nonce : String
  deriving DecidableEq, Repr

inductive HostPlatform where
  | linux | macOS
  deriving DecidableEq, Repr

def validateSocketPath (platform : HostPlatform) (path : String) : Except String Unit := do
  if path.contains '\x00' then
    throw "complete runtime socket path contains a NUL byte"
  let limit := match platform with
    | .linux => 107
    | .macOS => 103
  if path.utf8ByteSize > limit then
    throw "complete runtime socket path exceeds platform limit"

def runnerArgv (cafleet descriptor : String) (database : DatabaseIdentity) :
    Except String (List String) := do
  if !cafleet.startsWith "/" then throw "absolute CAFleet executable required"
  if !descriptor.startsWith "/" then throw "absolute launch descriptor required"
  return [cafleet, "--database-url", "sqlite:///" ++ database.canonicalPath,
    "__member-run", "--descriptor", descriptor]

inductive DescriptorAccess where
  | launch | recovery
  deriving DecidableEq, Repr

structure DescriptorPin where
  file : FileIdentity
  bytes : ByteArray

def validateDescriptorEpoch (access : DescriptorAccess) (stored observed : Ownership)
    (matchingDirectoryAndLock privateRegular : Bool) (actualBytes maxBytes : Nat) :
    Except String Unit := do
  if actualBytes > maxBytes then throw "launch descriptor exceeds private size limit"
  if !matchingDirectoryAndLock then
    throw "runtime directory or owner lock identity changed; explicit recovery required"
  if !privateRegular || stored.database != observed.database || stored.runId != observed.runId ||
      stored.nonce != observed.nonce then
    throw "descriptor runtime ownership changed"
  match access with
  | .launch =>
    if stored.kind != .creator || observed.kind != .creator || stored.process != observed.process ||
        stored.epoch == 0 || stored.epoch != observed.epoch then
      throw "descriptor runtime ownership changed"
  | .recovery =>
    if stored.epoch == 0 || stored.epoch > observed.epoch then
      throw "descriptor runtime ownership changed"

def validateDescriptorUnlink (pinned current : Option DescriptorPin)
    (ownershipUnchanged privateRegular : Bool) (now deadline : Nat) : Except String Unit := do
  if now >= deadline then throw "descriptor unlink deadline expired"
  if !ownershipUnchanged then throw "recovery ownership changed before CAS"
  match pinned, current with
  | none, none => pure ()
  | none, some _ => throw "descriptor appeared after absence was pinned"
  | some _, none => throw "descriptor pathname changed"
  | some before, some after =>
    if !privateRegular || before.file != after.file then
      throw "descriptor identity changed before unlink"
    if before.bytes.data != after.bytes.data then
      throw "descriptor content changed before unlink"

inductive PrepareEndpoint where
  | absent | awaitingOwnerMode | boundNotListening | listening
  | wrongType | symlink | wrongOwner
  deriving DecidableEq, Repr

inductive PrepareAction where
  | retryConnection | sendPrepare
  deriving DecidableEq, Repr

def prepareAction (endpoint : PrepareEndpoint) (possibleWrite : Bool) (now deadline : Nat) :
    Except String PrepareAction :=
  if possibleWrite then .error "prepare request outcome is uncertain"
  else if now >= deadline then .error "operation exceeded its deadline"
  else match endpoint with
    | .absent | .awaitingOwnerMode | .boundNotListening => .ok .retryConnection
    | .listening => .ok .sendPrepare
    | .wrongType | .symlink | .wrongOwner => .error "private control socket identity required"

inductive CreationPhase where
  | initial | reserved | descriptorWritten | paneCreated | prepared | published | startSent
  | childSpawned | running | started | finished
  deriving DecidableEq, Repr

inductive CreationEvidence where
  | validationAndReservation | privateDescriptor | spawnedPane | preparedReply (epoch : Nat)
  | publication (matchedRows : Nat) | startFrame | childSpawn | runningCommit | startedReply
  | descriptorRemoved
  deriving DecidableEq, Repr

def creationDeadline (start : Nat) : Nat := start + 10000

def advanceCreation (phase : CreationPhase) (evidence : CreationEvidence)
    (now deadline currentEpoch : Nat) : Except String CreationPhase :=
  if now >= deadline && phase != .started then
    if phase == .startSent || phase == .childSpawned || phase == .running then
      .error "native startup outcome is uncertain"
    else .error "operation exceeded its deadline"
  else match phase, evidence with
  | .initial, .validationAndReservation => .ok .reserved
  | .reserved, .privateDescriptor => .ok .descriptorWritten
  | .descriptorWritten, .spawnedPane => .ok .paneCreated
  | .paneCreated, .preparedReply epoch =>
    if epoch == currentEpoch + 1 then .ok .prepared
    else .error "creator ownership transfer lost CAS"
  | .prepared, .publication rows =>
    if rows == 1 then .ok .published
    else .error "pending placement vanished or changed before start"
  | .published, .startFrame => .ok .startSent
  | .startSent, .childSpawn => .ok .childSpawned
  | .childSpawned, .runningCommit => .ok .running
  | .running, .startedReply => .ok .started
  | .started, .descriptorRemoved => .ok .finished
  | _, _ => .error "unexpected creation evidence for the current handshake phase"

inductive Compensation where
  | inspectAndStopOwnedRun | closeKnownPane | deregisterPending | retainFailedRun | unlinkDescriptor
  deriving DecidableEq, Repr

def creationCompensation (phase : CreationPhase) (runnerOwned : Bool) : List Compensation :=
  match phase with
  | .initial | .finished => []
  | .reserved => [.deregisterPending, .retainFailedRun]
  | .descriptorWritten => [.unlinkDescriptor, .deregisterPending, .retainFailedRun]
  | .paneCreated | .prepared | .published | .startSent | .childSpawned | .running | .started =>
    (if runnerOwned then [.inspectAndStopOwnedRun] else []) ++
      [.closeKnownPane, .unlinkDescriptor, .deregisterPending, .retainFailedRun]

inductive RegistrationReturn where
  | uncommitted (cause : String)
  | committed (runId : Nat) (budgetResult : Except String Unit)

inductive RegistrationHandoff where
  | fail (cause : String)
  | rollback (runId : Nat) (cause : String)
  | prepare (runId : Nat)
  deriving DecidableEq, Repr

def registrationHandoff (registration : RegistrationReturn) (now deadline : Nat) :
    RegistrationHandoff :=
  match registration with
  | .uncommitted cause => .fail cause
  | .committed runId (.error cause) => .rollback runId cause
  | .committed runId (.ok ()) =>
    if now >= deadline then .rollback runId "operation exceeded its deadline"
    else .prepare runId

theorem registrationFailureRollsBackCommittedRun (runId now deadline : Nat) (cause : String) :
    registrationHandoff (.committed runId (.error cause)) now deadline = .rollback runId cause :=
  rfl

theorem expiredRegistrationRollsBackCommittedRun (runId now deadline : Nat) (h : now ≥ deadline) :
    registrationHandoff (.committed runId (.ok ())) now deadline =
      .rollback runId "operation exceeded its deadline" := by
  simp [registrationHandoff, h]

structure ShutdownDeadlines where
  child : Nat
  display : Nat
  storage : Nat
  join : Nat
  deriving DecidableEq, Repr

def shutdownDeadlines (startedAt : Nat) (limit : Option Nat) : ShutdownDeadlines :=
  let boundary := fun delta => limit.elim (startedAt + delta) (min (startedAt + delta))
  let storage := boundary 4000
  ⟨boundary 2000, boundary 3000, storage, storage + 50⟩

inductive NativeExit where
  | code (code : Int)
  | signal (signal : Int)
  deriving DecidableEq, Repr

def runnerExitStatus (native : Option NativeExit) (cleanupComplete : Bool) : Except String Int := do
  let status ← match native with
    | some (.code code) =>
      if code < 0 then throw "negative native exit code" else pure code
    | some (.signal signal) =>
      if signal <= 0 then throw "positive native signal required"
      else if signal > 2147483519 then throw "native exit signal overflow"
      else pure (128 + signal)
    | none =>
      if cleanupComplete then throw "complete cleanup requires actual native status" else pure 1
  return if !cleanupComplete && status == 0 then 1 else status

inductive ProcessEvidence where
  | absent | unknown | live (identity : ProcessIdentity) | zombie (identity : ProcessIdentity)
  deriving DecidableEq, Repr

def verifiedTerminated (recorded : ProcessIdentity) : ProcessEvidence → Bool
  | .absent => true
  | .unknown => false
  | .live current => recorded != current
  | .zombie _ => true

def maySignal (recorded : ProcessIdentity) (observed : ProcessEvidence) (osPermits : Bool) : Bool :=
  osPermits && observed == .live recorded

inductive RunStatus where
  | starting | prepared | running | degraded | recovering | exited | failed | lost
  deriving DecidableEq, Repr

def RunStatus.terminal : RunStatus → Bool
  | .exited | .failed | .lost => true
  | _ => false

def terminalOutcome (latestTerminalEvents : List (Nat × RunStatus))
    (origin : Option RunStatus) (current : RunStatus) : Option RunStatus :=
  let latest := latestTerminalEvents.foldl (fun prior candidate =>
    if candidate.2 != .exited && candidate.2 != .lost then prior
    else if prior.all (fun (old : Nat × RunStatus) => old.1 < candidate.1) then some candidate else prior) none
  (latest.map Prod.snd) <|> (origin.filter RunStatus.terminal) <|>
    (if current.terminal then some current else none)

def recoveryDeadline (entry callerDeadline : Nat) : Nat := min (entry + 5000) callerDeadline

inductive ArtifactLoss where
  | directoryMissing | lockMissing
  | directoryReplaced (identity : FileIdentity)
  | lockReplaced (identity : FileIdentity)
  deriving DecidableEq, Repr

inductive RuntimePathEvidence where
  | pinnedAcquired | pinnedHeld
  | verifiedLoss (evidence : ArtifactLoss)
  | failed (cause : String)
  deriving DecidableEq, Repr

structure RecoveryEvidence where
  databaseRunAndPlacementMatch : Bool
  status : RunStatus
  cleanupComplete : Bool
  ownerVerifiedTerminated : Bool
  matchingHealth : Bool
  liveOrUnverifiedCreator : Bool
  path : RuntimePathEvidence
  deriving Repr

inductive RecoveryAction where
  | recovered | liveOrUnreachable | normalTakeover | databaseOnlyTakeover
  deriving DecidableEq, Repr

def recoveryAction (e : RecoveryEvidence) : Except String RecoveryAction :=
  if !e.databaseRunAndPlacementMatch then .error "runtime ownership or placement changed during recovery"
  else if e.status.terminal && e.cleanupComplete then .ok .recovered
  else if !e.ownerVerifiedTerminated || e.matchingHealth || e.liveOrUnverifiedCreator then
    .ok .liveOrUnreachable
  else match e.path with
    | .pinnedHeld => .ok .liveOrUnreachable
    | .pinnedAcquired => .ok .normalTakeover
    | .verifiedLoss _ => .ok .databaseOnlyTakeover
    | .failed cause => .error cause

def takeover (pinned current : Ownership) (reconciler : ProcessIdentity)
    (action : RecoveryAction) : Except String Ownership := do
  if pinned != current || current.epoch == 0 then throw "recovery takeover lost CAS"
  if action != .normalTakeover && action != .databaseOnlyTakeover then
    throw "runtime recovery has no exclusive takeover"
  return {current with epoch := current.epoch + 1, kind := .reconciler, process := reconciler}

def transferCreator (pinned current : Ownership) (runner : ProcessIdentity)
    (originalLockAcquired : Bool) : Except String Ownership := do
  if pinned != current || current.kind != .creator || current.epoch == 0 then
    throw "creator ownership transfer lost CAS"
  if !originalLockAcquired then throw "run ownership lock is held"
  return {current with epoch := current.epoch + 1, kind := .runner, process := runner}

structure StartupBinding where
  owner : Ownership
  connection : Nat
  pane : String
  deriving DecidableEq, Repr

inductive StartupEvidence where
  | prepare (binding : StartupBinding) (consumed : Except String Unit)
  | publish (window windowName pane : String) (matchedRows : Nat)
  | start (binding : StartupBinding)
  | spawn (child : ProcessIdentity)
  | running (child : ProcessIdentity)
  | started (binding : StartupBinding) (child : ProcessIdentity)
  | disconnect (endedAt : String)

def checkStartupBinding (expected observed : StartupBinding) : Except String Unit := do
  unless expected.owner == observed.owner do throw "runner control identity changed"
  unless expected.connection == observed.connection do throw "start requires the prepared connection"
  unless expected.pane == observed.pane do throw "start pane differs from published placement"

def checkPrepared (creator : Ownership) (pane : String) (observed : StartupBinding) :
    Except String Unit := do
  let owner ← transferCreator creator creator observed.owner.process true
  unless owner == observed.owner && owner.process.pid > 0 && !owner.process.started.isEmpty do
    throw "creator ownership transfer lost CAS"
  unless pane == observed.pane do throw "start pane differs from published placement"

def checkStarted (expected observed : StartupBinding) (reply committed : ProcessIdentity) :
    Except String Unit := do
  checkStartupBinding expected observed
  unless reply == committed && reply.pid > 0 && !reply.started.isEmpty do
    throw "started child differs from durable run evidence"

def validateChildInvocation (argv : List String) (cwd : String)
    (environment : List (String × String)) : Except String Unit := do
  if argv.head?.all String.isEmpty then throw "native argv requires an executable"
  if argv.any (·.contains '\x00') then throw "native argv contains a NUL"
  unless cwd.startsWith "/" && !cwd.contains '\x00' do
    throw "native cwd must be an existing absolute directory"
  if environment.any (fun (key, value) => key.isEmpty || key.contains '=' ||
      key.contains '\x00' || value.contains '\x00') then
    throw "invalid native environment override"

def inputHealth (pinned current : Ownership) (databaseAndLockMatch freshHealth : Bool) : Bool :=
  pinned == current && current.kind == .runner && databaseAndLockMatch && freshHealth

inductive OuterRead where
  | bytes (data : List UInt8)
  | wouldBlock | eof
  deriving DecidableEq, Repr

structure TransportInput where
  queue : List UInt8
  eof : Bool
  deriving DecidableEq, Repr

structure TransportTick where
  state : TransportInput
  written : List UInt8
  eofReported : Bool
  nextTickImmediately : Bool
  deriving DecidableEq, Repr

private def readOuter (state : TransportInput) : List OuterRead → Except String TransportInput
  | [] =>
    if state.eof || state.queue.length == 65536 then .ok state
    else .error "outer read observations ended before a blocking boundary"
  | read :: rest => do
    if state.eof || state.queue.length == 65536 then
      throw "outer read followed the end of the transport tick"
    match read with
    | .bytes data =>
      if data.isEmpty || data.length > min 4096 (65536 - state.queue.length) then
        throw "outer read exceeded the requested byte count"
      readOuter {state with queue := state.queue ++ data} rest
    | .wouldBlock =>
      if rest.isEmpty then pure state else throw "outer read followed would-block"
    | .eof =>
      if rest.isEmpty then pure {state with eof := true} else throw "outer read followed EOF"

def transportTick (initial : TransportInput) (reads : List OuterRead) (acceptedByMaster : Nat) :
    Except String TransportTick := do
  if initial.queue.length > 65536 then throw "outer input queue exceeds capacity"
  let filled ← readOuter initial reads
  if acceptedByMaster > filled.queue.length then throw "PTY accepted more bytes than requested"
  let remaining := filled.queue.drop acceptedByMaster
  return ⟨{filled with queue := remaining}, filled.queue.take acceptedByMaster,
    filled.eof && remaining.isEmpty, filled.queue.length > initial.queue.length || acceptedByMaster > 0⟩

def promptToCommitTargetMs : Nat := 2000
def commitToAttemptTargetMs : Nat := 2000

theorem missingLockPreservesUnverifiedOwner (e : RecoveryEvidence)
    (identityMatches : e.databaseRunAndPlacementMatch = true)
    (unsettled : (e.status.terminal && e.cleanupComplete) = false)
    (unverified : e.ownerVerifiedTerminated = false) :
    recoveryAction e = .ok .liveOrUnreachable := by
  simp [recoveryAction, identityMatches, unsettled, unverified]

theorem startRequiresPublishedPlacement (phase : CreationPhase) (now deadline epoch : Nat)
    (h : advanceCreation phase .startFrame now deadline epoch = .ok .startSent) :
    phase = .published := by
  cases phase <;> simp_all [advanceCreation] <;> split at h <;>
    simp_all (config := { failIfUnchanged := false })

attribute [spec_entry] validateSocketPath runnerArgv validateDescriptorEpoch validateDescriptorUnlink
  prepareAction creationDeadline advanceCreation creationCompensation shutdownDeadlines runnerExitStatus
  verifiedTerminated maySignal recoveryAction takeover inputHealth promptToCommitTargetMs
  commitToAttemptTargetMs missingLockPreservesUnverifiedOwner startRequiresPublishedPlacement
  databaseIdentityPreimage databaseNamespace runtimePaths validateManifest linuxProcessIdentity
  macProcessIdentity terminalOutcome recoveryDeadline transportTick
  transferCreator registrationHandoff registrationFailureRollsBackCommittedRun
  expiredRegistrationRollsBackCommittedRun

end Lifecycle

attribute [guide_entry] Lifecycle.registrationHandoff Lifecycle.advanceCreation
  Lifecycle.creationCompensation Lifecycle.startRequiresPublishedPlacement
  Lifecycle.linuxProcessIdentity Lifecycle.macProcessIdentity Lifecycle.terminalOutcome
  Lifecycle.recoveryDeadline Lifecycle.recoveryAction Lifecycle.takeover
  Lifecycle.missingLockPreservesUnverifiedOwner Lifecycle.promptToCommitTargetMs
  Lifecycle.commitToAttemptTargetMs
