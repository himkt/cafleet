import Spec.Agent
import Spec.Digest

namespace AgentEfficiency

inductive Failure where
  | invalidRequest | forbidden | notFound | conflict | staleCursor | unsupported
  | busy | integrityError | uncertain
  deriving DecidableEq

structure Scope where
  database : Agent.Database
  fleet : Nat
  generation : Nat
  deriving BEq

inductive Authority where
  | member (id run : Nat)
  | director (id : Nat)
  | operator (session : String)
  deriving BEq

structure Actor where
  scope : Scope
  authority : Authority
  deriving BEq

structure Registration where
  actor : Actor
  processId : Nat
  startIdentity : String
  deriving BEq

def authenticate (current : Scope) (registered : Registration)
    (observedAncestry : List (Nat × String)) : Except Failure Actor :=
  if registered.actor.scope == current &&
      observedAncestry.contains (registered.processId, registered.startIdentity) then
    .ok registered.actor
  else .error .forbidden

structure Envelope where
  version : Nat
  requestId : String
  fleet : Nat
  unknownFields : List String

def validateEnvelope (actor : Actor) (request : Envelope) : Except Failure Unit :=
  if request.version != 1 || request.requestId.isEmpty || request.fleet == 0 ||
      !request.unknownFields.isEmpty then .error .invalidRequest
  else if request.fleet != actor.scope.fleet then .error .forbidden
  else .ok ()

structure RequestKey where
  actor : Actor
  operation : String
  requestId : String
  deriving BEq

structure Receipt (α : Type) where
  key : RequestKey
  canonicalDigest : String
  result : α

inductive Execution (α : Type) where
  | replay (result : α)
  | commit (receipt : Receipt α)

def write (key : RequestKey) (digest : String) (receipts : List (Receipt α))
    (expected current : Nat) (execute : Unit → Except Failure α) : Except Failure (Execution α) := do
  match receipts.find? (·.key == key) with
  | some receipt =>
    if receipt.canonicalDigest == digest then return .replay receipt.result
    else throw .conflict
  | none =>
    if expected != current then throw .conflict
    return .commit ⟨key, digest, ← execute ()⟩

theorem write_replay {key : RequestKey} {receipts : List (Receipt α)} {receipt : Receipt α}
    (found : receipts.find? (·.key == key) = some receipt) (digest : String)
    (expected current : Nat) (execute : Unit → Except Failure α) :
    write key digest receipts expected current execute =
      (if receipt.canonicalDigest == digest then .ok (.replay receipt.result)
       else .error .conflict) := by
  simp only [write, found]
  split <;> rfl

inductive NamespacePhase where
  | active | draining | tombstoned
  deriving BEq

def retireNamespace (phase : NamespacePhase) (openReads : Nat) :
    Except Failure NamespacePhase :=
  if phase == .tombstoned then .ok .tombstoned
  else if phase == .draining && openReads == 0 then .ok .tombstoned
  else .error .busy

structure Evidence where
  database : Agent.Database
  fleet : Nat
  id : String
  kind : String
  sourceRevision : Nat
  producer : Authority
  grants : List Authority
  formatVersion : Nat
  digest : String
  length : Nat
  original : ByteArray

def verifyOriginal (evidence : Evidence) : Except Failure ByteArray := do
  let digest ← (Digest.sha256 evidence.original).mapError fun _ => Failure.integrityError
  if digest != evidence.digest || evidence.original.size != evidence.length then
    throw .integrityError
  return evidence.original

inductive EvidenceFormat where
  | utf8 | binary
  deriving BEq

def readEvidence (actor : Actor) (phase : NamespacePhase) (evidence : Evidence)
    (offset length : Nat) (format : EvidenceFormat) : Except Failure ByteArray := do
  unless actor.scope.database == evidence.database && actor.scope.fleet == evidence.fleet &&
      evidence.grants.contains actor.authority do throw .forbidden
  unless phase == .active do throw .notFound
  let original ← verifyOriginal evidence
  unless offset ≤ original.size do throw .invalidRequest
  let stop := min original.size (offset + min length (64 * 1024))
  if format == .binary then return original.extract offset stop
  unless (String.fromUTF8? (original.extract 0 offset)).isSome do throw .invalidRequest
  let page := original.extract offset stop
  let some valid := (List.range 4).findSome? (fun trim =>
    if trim ≤ page.size then
      (String.fromUTF8? (page.extract 0 (page.size - trim))).map String.toUTF8
    else none) | throw .integrityError
  return valid

def exportEvidence (actor : Actor) (authorizedDestination : Option String)
    (destination : String) (evidence : Evidence) : Except Failure ByteArray := do
  let .operator _ := actor.authority | throw .forbidden
  unless actor.scope.database == evidence.database && actor.scope.fleet == evidence.fleet &&
      authorizedDestination == some destination do throw .forbidden
  verifyOriginal evidence

def collectOrphan (referenced leased : Bool) (ageSeconds : Nat) : Bool :=
  !referenced && !leased && ageSeconds ≥ 24 * 60 * 60

inductive PublicationMode where
  | inline | structured | privateWriter

def publishEvidence (actor : Actor) (phase : NamespacePhase) (mode : PublicationMode)
    (id kind : String) (revision : Nat) (grants : List Authority) (original : ByteArray)
    (authorizedScope atomicallyPublished : Bool) : Except Failure Evidence := do
  unless authorizedScope && phase == .active do throw .forbidden
  let fits := match mode with
    | .inline => original.size ≤ 16 * 1024
    | .structured => original.size ≤ 1024 * 1024
    | .privateWriter => true
  unless fits && !id.isEmpty do throw .invalidRequest
  unless atomicallyPublished do throw .uncertain
  let digest ← (Digest.sha256 original).mapError fun _ => Failure.integrityError
  return ⟨actor.scope.database, actor.scope.fleet, id, kind, revision, actor.authority,
    (actor.authority :: grants).eraseDups, 1, digest, original.size, original⟩

structure Capability where
  enabled : Bool
  generation : Nat

def changeCapability (capability : Capability) (expected pending : Nat)
    (desired verifiedReleaseGate : Bool) : Except Failure Capability :=
  if expected != capability.generation then .error .conflict
  else if desired == capability.enabled then .ok capability
  else if desired && !verifiedReleaseGate then .error .unsupported
  else if pending != 0 then .error .busy
  else .ok ⟨desired, capability.generation + 1⟩

structure Cursor where
  reader : Actor
  capabilityGeneration : Nat
  query : String
  snapshot : String
  position : Nat

def resumeCursor (cursor : Cursor) (reader : Actor) (generation : Nat)
    (query snapshot : String) (unexpired : Bool) : Except Failure Nat :=
  if unexpired && cursor.reader == reader && cursor.capabilityGeneration == generation &&
      cursor.query == query && cursor.snapshot == snapshot then .ok cursor.position
  else .error .staleCursor

structure StartupFragment where
  id : String
  parts : List (String ⊕ String)
  reference : Option String

structure LaunchPlan where
  version : Nat
  fragments : List String
  startup : String
  literalTask : String
  argv : List String
  startupDigest : String

def compileStartup (version : Nat) (fragments : List StartupFragment)
    (required : List String) (bindings : List (String × String))
    (literalTask : String) (argv : List String) : Except Failure LaunchPlan := do
  let ids := fragments.map StartupFragment.id
  unless version > 0 && decide ids.Nodup && required.all ids.contains do throw .invalidRequest
  let lines ← fragments.mapM fun fragment => do
    let parts ← fragment.parts.mapM fun part => match part with
      | .inl text => pure text
      | .inr key => Backend.orError (bindings.lookup key) Failure.invalidRequest
    pure (String.join parts ++ (fragment.reference.map ("\n" ++ ·)).getD "")
  let startup := String.intercalate "\n" lines
  let digest ← (Digest.sha256 startup.toUTF8).mapError fun _ => Failure.integrityError
  return ⟨version, ids, startup, literalTask, argv, digest⟩

def selectBackend (explicit : Option Backend.Agent) (providerQualified : Bool)
    (nativeFamily : Option Backend.Agent) (catalog : List Backend.Agent)
    (hasModel : Bool) (inherited : Backend.Agent) : Except Failure Backend.Agent :=
  match explicit, providerQualified, nativeFamily, catalog, hasModel with
  | some backend, _, _, _, _ => .ok backend
  | none, true, _, _, _ => .ok .opencode
  | none, false, some backend, _, _ => .ok backend
  | none, false, none, _, false => .ok inherited
  | none, false, none, [backend], true => .ok backend
  | _, _, _, _, _ => .error .invalidRequest

structure Assignment where
  recipient : Actor
  workflowRevision : Nat
  taskRevision : Option Nat
  messageId : Nat
  exactText : String

inductive ReadyResult where
  | generic
  | direct (id : Nat) (exactText : String)

def ready (member : Actor) (assignment : Option Assignment) (workflowRevision : Nat)
    (taskRevision ordinaryHead : Option Nat) (headUnreserved : Bool) : ReadyResult :=
  match assignment with
  | some bound =>
    if bound.recipient == member && bound.workflowRevision == workflowRevision &&
        bound.taskRevision == taskRevision && ordinaryHead == some bound.messageId &&
        headUnreserved then .direct bound.messageId bound.exactText else .generic
  | none => .generic

structure MessagePayload where
  id : Nat
  body : String
  deriving BEq

structure Claim where
  owner : Actor
  nativeSubmission : String
  messages : List MessagePayload

def claim (owner : Actor) (submission : String) (eligible selected : List MessagePayload)
    (editorClear priorReservation explicitInputWaiting : Bool) : Except Failure Claim :=
  if !editorClear || priorReservation || explicitInputWaiting then .error .busy
  else if selected.isEmpty || selected != eligible.take selected.length then .error .conflict
  else if selected.length > 8 || (selected.map (·.body.toUTF8.size)).sum > 16 * 1024 then
    .error .unsupported
  else .ok ⟨owner, submission, selected⟩

inductive NativeEffect where
  | admitted (owner : Actor) (submission : String) (ids : List Nat) (withinBudget : Bool)
  | acknowledged (owner : Actor) (ids : List Nat)
  | zeroEffect
  | unknown

inductive Disposition where
  | delivered | released | uncertain
  deriving DecidableEq

def settle (bound : Claim) (observed : NativeEffect) : Disposition :=
  match observed with
  | .admitted owner submission ids withinBudget =>
    if owner == bound.owner && submission == bound.nativeSubmission &&
        ids == bound.messages.map MessagePayload.id && withinBudget then .delivered else .uncertain
  | .acknowledged owner ids =>
    if owner == bound.owner && ids == bound.messages.map MessagePayload.id then .delivered
    else .uncertain
  | .zeroEffect => .released
  | .unknown => .uncertain

theorem unknown_claim_stays_held (bound : Claim) : settle bound .unknown = .uncertain := rfl

def settlePrefix (bound : Claim) (observed : NativeEffect) (admitted : Nat)
    (untouchedSuffix : Bool) : Except Failure (List Disposition) :=
  if admitted > bound.messages.length then .error .invalidRequest
  else if admitted == 0 || settle { bound with messages := bound.messages.take admitted }
      observed == .delivered then
    .ok (List.replicate admitted .delivered ++ List.replicate (bound.messages.length - admitted)
      (if untouchedSuffix then .released else .uncertain))
  else .error .uncertain

structure Wake where
  ownerGeneration : Nat
  goalGeneration : Nat
  sequences : List Nat

def wake (ownerGeneration goalGeneration : Nat) (paused alreadyQueued : Bool)
    (unacknowledgedActionable : List Nat) : Option Wake :=
  if paused || alreadyQueued || unacknowledgedActionable.isEmpty then none
  else some ⟨ownerGeneration, goalGeneration, unacknowledgedActionable⟩

def submitWake (pending : Wake) (ownerGeneration goalGeneration : Nat) (paused : Bool) : Bool :=
  !paused && pending.ownerGeneration == ownerGeneration && pending.goalGeneration == goalGeneration

theorem paused_wake_refused (pending : Wake) (ownerGeneration goalGeneration : Nat) :
    submitWake pending ownerGeneration goalGeneration true = false := by
  simp [submitWake]

def stallDue (pending emitted : Bool) (lastProgress now : Nat) : Bool :=
  pending && !emitted && lastProgress + 120 ≤ now

structure CommandBinding where
  run : Nat
  inputReceipt : Nat
  executionId : String
  child : Nat × String
  deriving BEq

inductive CommandExit where
  | code (value : Int)
  | signal (number : Nat)

structure CommandOutcome where
  exit : CommandExit
  stdoutEvidence : String
  stderrEvidence : String

def commandOutcome (bound reporter : CommandBinding) (alreadyRecorded : Option CommandOutcome)
    (reported : CommandOutcome) : Except Failure CommandOutcome :=
  if bound == reporter then .ok (alreadyRecorded.getD reported) else .error .forbidden

structure Snapshot where
  repository : String
  head : String
  index : String
  worktree : String
  parserVersion : String
  deriving BEq

inductive SnapshotResult where
  | unchanged (snapshot : Snapshot)
  | fresh (snapshot : Snapshot)

def snapshotResult (expected : Option Snapshot) (before after : Snapshot) :
    Except Failure SnapshotResult :=
  if before != after then .error .conflict
  else if expected == some after then .ok (.unchanged after)
  else .ok (.fresh after)

structure QueryRecord where
  evidenceId : String
  encoded : ByteArray

inductive QueryItem where
  | inline (record : QueryRecord)
  | oversized (evidenceId : String) (length : Nat)

private def inlinePage (remaining : Nat) : List QueryRecord → List QueryItem
  | [] => []
  | record :: rest =>
    if record.encoded.size ≤ remaining then
      .inline record :: inlinePage (remaining - record.encoded.size) rest
    else []

def queryPage (available : List QueryRecord) : List QueryItem :=
  match available with
  | [] => []
  | first :: _ =>
    if first.encoded.size > 32 * 1024 then [.oversized first.evidenceId first.encoded.size]
    else inlinePage (32 * 1024) (available.take 100)

structure ReviewBasis where
  reviewer : Nat
  base : String
  snapshot : Snapshot
  coverageComplete : Bool
  globalAssumptions : String
  dependencies : List (String × String)
  openFindings : List String

inductive ReviewScope where
  | full
  | delta (targets : List String)

private def closure (edges : List (String × String)) (seeds : List String) : List String :=
  (List.range edges.length).foldl (init := seeds.eraseDups) fun nodes _ =>
    (nodes ++ (edges.filterMap fun (key, dependent) =>
      if nodes.contains key then some dependent else none)).eraseDups

def reviewScope (previous : Option ReviewBasis) (current : ReviewBasis)
    (changed : List String) (relationshipsKnown independentFresh : Bool) :
    Except Failure ReviewScope :=
  match previous with
  | some prior =>
    if prior.reviewer == current.reviewer && prior.base == current.base &&
        prior.snapshot.repository == current.snapshot.repository &&
        prior.coverageComplete && current.coverageComplete && relationshipsKnown &&
        prior.globalAssumptions == current.globalAssumptions then
      .ok (.delta (closure (prior.dependencies ++ current.dependencies) (changed ++
        prior.openFindings ++ current.openFindings)))
    else if independentFresh then .ok .full else .error .forbidden
  | none => if independentFresh then .ok .full else .error .forbidden

structure CheckKey where
  snapshot : Snapshot
  argv : List String
  dependencyInputs : String
  configuration : String
  toolchain : String
  externalInputs : String
  harnessVersion : String
  deriving BEq

def reuseCheck (recorded required : CheckKey) (observedCoverage requiredCoverage : List String)
    (fresh reproducible permitsReuse : Bool) : Bool :=
  recorded == required && fresh && reproducible && permitsReuse &&
    requiredCoverage.all observedCoverage.contains

inductive CreateEntry where
  | clarification (originalDigest : Option String)
  | resume (digest : String)
  | reviewOnly (digest : String)

inductive ExistingChoice where
  | reviewOnly | rewrite

def createEntry (observedDigest : Option String) (userRelay : Bool)
    (choice : Option ExistingChoice) : Except Failure CreateEntry :=
  match observedDigest, userRelay, choice with
  | none, false, _ => .ok (.clarification none)
  | some digest, true, _ => .ok (.resume digest)
  | some digest, false, some .reviewOnly => .ok (.reviewOnly digest)
  | some digest, false, some .rewrite => .ok (.clarification (some digest))
  | _, _, _ => .error .invalidRequest

inductive Projection where
  | confirmed | retry | externalEdit
  deriving DecidableEq

def recoverProjection (prior next current : String) : Projection :=
  if current == next then .confirmed else if current == prior then .retry else .externalEdit

theorem projection_external_edit (prior next current : String) (notPrior : current ≠ prior)
    (notNext : current ≠ next) : recoverProjection prior next current = .externalEdit := by
  simp [recoverProjection, notPrior, notNext]

structure Revision where
  workflow : Nat
  task : Option Nat
  document : String
  deriving BEq

inductive Role where
  | director | drafter | tester | programmer | verifier | reviewer
  deriving DecidableEq

inductive WorkflowKind where
  | create | execute
  deriving DecidableEq

inductive Action where
  | recordAnswers | submitDraft | assignTask | submitTask | acceptTask
  | recordVerification | recordReview | routeRework | submitFix
  | block | resume | recordUserApproval | finalizeCreate | finalizeExecute
  deriving DecidableEq

structure Workflow where
  kind : WorkflowKind
  revision : Revision
  eventSequence : Nat
  blocked : Bool
  finalized : Bool
  candidateReviewed : Bool
  approvedRevision : Option Revision

structure TransitionEvidence where
  ownsAssignment : Bool
  prerequisitesSatisfied : Bool
  checksAndMarkersCleared : Bool
  verifiedResolution : Bool
  independentReviewApproved : Bool
  exactUserAuthorization : Bool
  changedDocument : Option String
  actionable : Bool

private def authorized (kind : WorkflowKind) (role : Role) (action : Action) : Bool :=
  match action with
  | .recordAnswers => kind == .create && role == .director
  | .submitDraft | .finalizeCreate => kind == .create && role == .drafter
  | .assignTask | .acceptTask | .finalizeExecute => kind == .execute && role == .director
  | .submitTask => kind == .execute && (role == .programmer || role == .tester)
  | .recordVerification => role == .verifier
  | .recordReview => role == .reviewer
  | .routeRework | .resume | .recordUserApproval => role == .director
  | .submitFix | .block => true

structure Transition where
  state : Workflow
  outboxSequence : Option Nat

def transition (before : Workflow) (expected : Revision) (role : Role) (action : Action)
    (evidence : TransitionEvidence) : Except Failure Transition := do
  unless before.revision == expected do throw .conflict
  unless authorized before.kind role action do throw .forbidden
  unless evidence.prerequisitesSatisfied && !before.finalized &&
      (before.blocked == (action == .resume)) do throw .conflict
  let sequence := before.eventSequence + 1
  let revision := { before.revision with
    workflow := before.revision.workflow + 1
    task := if [.assignTask, .submitTask, .acceptTask, .submitFix, .routeRework].contains action
      then before.revision.task.map (· + 1) else before.revision.task
    document := evidence.changedDocument.getD before.revision.document }
  let changed := evidence.changedDocument.isSome ||
    [.submitDraft, .submitTask, .routeRework, .submitFix].contains action
  let mut after := { before with
    revision := revision
    eventSequence := sequence
    candidateReviewed := !changed && before.candidateReviewed
    approvedRevision := if changed then none else before.approvedRevision }
  match action with
  | .submitTask | .submitFix | .block =>
    unless evidence.ownsAssignment do throw .forbidden
    if action == .block then after := { after with blocked := true }
  | .resume =>
    unless evidence.verifiedResolution do throw .conflict
    after := { after with blocked := false }
  | .acceptTask =>
    unless evidence.checksAndMarkersCleared do throw .conflict
  | .recordReview =>
    after := { after with
      candidateReviewed := evidence.independentReviewApproved
      approvedRevision := none }
  | .recordUserApproval =>
    unless before.candidateReviewed && !changed && evidence.checksAndMarkersCleared &&
        evidence.exactUserAuthorization do throw .conflict
    after := { after with approvedRevision := some revision }
  | .finalizeCreate | .finalizeExecute =>
    unless before.approvedRevision == some before.revision &&
        !changed && evidence.checksAndMarkersCleared do throw .conflict
    after := { after with finalized := true }
  | _ => pure ()
  return ⟨after, if evidence.actionable then some sequence else none⟩

structure Checkpoint where
  workflowRevision : Nat
  capabilityGeneration : Nat
  consumedThrough : Nat

def resumeEvents (checkpoint : Checkpoint) (workflowRevision capabilityGeneration : Nat)
    (sequences : List Nat) : Except Failure (List Nat) :=
  if checkpoint.workflowRevision > workflowRevision ||
      checkpoint.capabilityGeneration != capabilityGeneration then .error .conflict
  else .ok ((sequences.filter (· > checkpoint.consumedThrough)).eraseDups.mergeSort)

structure Owner where
  scope : Scope
  directorId : Nat
  session : String
  phase : NamespacePhase

def ownerPermit (owner : Owner) (requested : Scope) : Bool :=
  owner.phase == .active && owner.scope == requested

def handover (owner : Owner) (successor : String) (expectedGeneration unsettled : Nat)
    (operatorAuthorized successorVerifiedUnattached : Bool) : Except Failure Owner :=
  if !operatorAuthorized || !successorVerifiedUnattached || successor == owner.session then
    .error .forbidden
  else if owner.scope.generation != expectedGeneration then .error .conflict
  else if owner.phase != .draining || unsettled != 0 then .error .busy
  else .ok { owner with
    session := successor
    phase := .active
    scope := { owner.scope with generation := owner.scope.generation + 1 } }

structure SessionPolicy where
  workflow : Nat
  role : Role
  backend : Backend.Agent
  scope : Scope
  revision : Nat
  deriving BEq

def reuseSession (existing requested : SessionPolicy) (remaining required : Nat)
    (independentFirstReview : Bool) : Bool :=
  existing == requested && required ≤ remaining && !independentFirstReview

structure Inbound where
  scope : Scope
  id : Nat
  sender : Nat
  recipient : Nat
  run : Nat

def replyRecipient (actor : Actor) (inbound : Inbound) : Except Failure Nat :=
  if actor.scope == inbound.scope &&
      actor.authority == .member inbound.recipient inbound.run then .ok inbound.sender
  else .error .forbidden

inductive Inspection where
  | nonActionable
  | actionable (eventId : Nat) (requestToken : String)

def eventInspection (associationVerified : Bool) (eventId : Option Nat)
    (currentRequestToken : Option String) : Except Failure Inspection :=
  if !associationVerified then .error .integrityError
  else match eventId, currentRequestToken with
    | some event, some token => .ok (.actionable event token)
    | _, _ => .ok .nonActionable

def permissionResponse (permit : Bool) (inspected current : Inspection) : Bool :=
  permit && match inspected, current with
    | .actionable event token, .actionable currentEvent currentToken =>
      event == currentEvent && token == currentToken
    | _, _ => false

structure CaptureCursor where
  reader : Actor
  run : Nat
  stream : String
  generation : Nat
  position : Nat

structure CaptureStream where
  run : Nat
  stream : String
  generation : Nat
  oldest : Nat
  next : Nat
  geometry : Nat × Nat
  redraw : Bool
  chunks : List (Nat × String)

structure CapturePage where
  reset : Bool
  geometry : Nat × Nat
  evidenceIds : List String
  cursor : CaptureCursor

def capturePage (reader : Actor) (cursor : CaptureCursor) (stream : CaptureStream) :
    Except Failure CapturePage :=
  if cursor.reader != reader || cursor.run != stream.run then .error .staleCursor
  else
    let reset := cursor.stream != stream.stream || cursor.generation != stream.generation ||
      stream.redraw || cursor.position < stream.oldest || cursor.position > stream.next
    let start := if reset then stream.oldest else cursor.position
    let chunks := stream.chunks.filter (fun (index, _) => start ≤ index && index < stream.next)
    .ok ⟨reset, stream.geometry, chunks.map Prod.snd,
      ⟨reader, stream.run, stream.stream, stream.generation, stream.next⟩⟩

attribute [spec_entry] authenticate validateEnvelope write write_replay retireNamespace
  readEvidence exportEvidence collectOrphan publishEvidence changeCapability resumeCursor
  compileStartup selectBackend ready claim settle settlePrefix unknown_claim_stays_held wake
  submitWake paused_wake_refused stallDue commandOutcome snapshotResult queryPage reviewScope
  reuseCheck createEntry recoverProjection projection_external_edit transition
  resumeEvents ownerPermit handover reuseSession replyRecipient eventInspection permissionResponse
  capturePage

#print axioms write_replay
#print axioms unknown_claim_stays_held
#print axioms paused_wake_refused
#print axioms projection_external_edit

end AgentEfficiency
