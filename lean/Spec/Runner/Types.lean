import Spec.Guide
import Spec.Input
import Spec.Lifecycle
import Spec.Queue
import Spec.Terminal
import Spec.Detector.Registry
import Spec.Drain
import Spec.DirectorStatus
import Spec.Events

namespace Runner

private instance [DecidableEq ε] [DecidableEq α] : DecidableEq (Except ε α)
  | .ok a, .ok b => decidable_of_iff (a = b) ⟨congrArg Except.ok, Except.ok.inj⟩
  | .error a, .error b => decidable_of_iff (a = b) ⟨congrArg Except.error, Except.error.inj⟩
  | .ok _, .error _ => isFalse (by intro same; cases same)
  | .error _, .ok _ => isFalse (by intro same; cases same)

inductive Role where
  | member | director
  deriving DecidableEq, Repr

structure Scenario where
  role : Role
  backend : Detector.Backend
  owner : Lifecycle.Ownership
  recipient : Int
  invocation : Nat
  rows : Nat
  cols : Nat
  deriving DecidableEq, Repr

structure RecipientKey where
  database : Lifecycle.DatabaseIdentity
  recipient : Int
  deriving DecidableEq, Repr

structure OperationKey where
  database : Lifecycle.DatabaseIdentity
  run : Nat
  key : String
  deriving DecidableEq, Repr

structure ReceiptMetadata where
  method : Option Events.DeliveryMethod := none
  reason : Option String := none
  deferred : Option (String × String) := none
  stopCause : Option Events.StopCause := none
  deriving DecidableEq, Repr

def ReceiptMetadata.select (metadata : ReceiptMetadata) (method : Events.DeliveryMethod)
    (reason : Option String) : ReceiptMetadata :=
  { metadata with method := some method, reason }

def ReceiptMetadata.clearSelection (metadata : ReceiptMetadata) : ReceiptMetadata :=
  { metadata with method := none, reason := none }

def ReceiptMetadata.enqueue (metadata : ReceiptMetadata) (stamp reason : String) : ReceiptMetadata :=
  { metadata.clearSelection with deferred := metadata.deferred.or (some (stamp, reason)) }

def ReceiptMetadata.cancel (metadata : ReceiptMetadata) (reason : String) : ReceiptMetadata :=
  { metadata.clearSelection with reason := some reason, stopCause := none }

structure Receipt where
  key : OperationKey
  identity : Input.Identity
  row : Input.Row
  metadata : ReceiptMetadata := {}
  deriving DecidableEq, Repr

def Receipt.eventReceipt (receipt : Receipt) : Option Events.Receipt := do
  let state ← match receipt.row with
    | .absent => none
    | .ready => some .ready
    | .inProgress => some .inProgress
    | .uncertain => some .uncertain
    | .accepted => some .accepted
    | .settled .submitted => some .settledSubmitted
    | .settled .notSubmitted => some .settledNotSubmitted
    | .settled .abandonedUncertain => some .settledAbandoned
  return ⟨receipt.identity.inputId, receipt.key.run, state, receipt.metadata.deferred,
    receipt.metadata.method, receipt.metadata.reason, receipt.metadata.stopCause⟩

namespace Housekeeping

inductive ReadFailure where
  | busy | locked | deadline
  | fatal (cause : String)
  deriving DecidableEq, Repr

structure Target where
  owner : Lifecycle.Ownership
  running : Bool
  runFingerprint : String
  nativeVersion : Option String
  memberFleet : Option Int
  ordinaryMember : Bool
  placement : Option Storage.Placement
  lockValid : Except ReadFailure Unit
  deriving DecidableEq, Repr

structure Sweep where
  receipts : List (Nat × Except ReadFailure Receipt)
  target : Target
  committed : Except ReadFailure Unit
  deriving DecidableEq, Repr

structure Evidence where
  expected : Target
  blocker : Except ReadFailure (List Receipt)
  sweep : Except ReadFailure Sweep
  interaction : Bool := false
  belowMinimum : Bool := false
  headTooSmall : Bool := false
  deriving DecidableEq, Repr

inductive Action where
  | readBlocker (run : Nat) (budgetMs : Nat)
  | readSweep (ids : List Nat) (budgetMs : Nat)
  | stalled (inputId since now : Nat) (blocked : Bool)
  | finalize (key : OperationKey) (identity : Input.Identity) (source : Input.Source)
      (reason : String)
  | retryFinalization (key : OperationKey)
  deriving DecidableEq, Repr

end Housekeeping

structure MessagePart where
  recipient : RecipientKey
  message : Int
  part : Nat
  deriving DecidableEq, Repr

inductive WriteTarget where
  | message (part : MessagePart)
  | ordinary (key : OperationKey) (inputId : Nat)
  | permission (owner : Lifecycle.Ownership) (event : Nat)
  | human
  deriving DecidableEq, Repr

inductive WriteStage where
  | literal | submit | closePaste | answer (stage : Nat) | forward
  deriving DecidableEq, Repr

structure WriteRequest where
  target : WriteTarget
  stage : WriteStage
  attempt : Nat
  offset : Nat
  bytes : List UInt8
  deriving DecidableEq, Repr

inductive WriteResult where
  | noIO | accepted (bytes : Nat) | possibleIO | failed
  deriving DecidableEq, Repr

structure Accounting where
  owner : Lifecycle.Ownership
  reservation : Queue.Reservation
  completedAt : String
  deriving DecidableEq, Repr

inductive TransactionResult where
  | committed | rolledBack | contention | lostReply (committed : Bool) | failed
  deriving DecidableEq, Repr

inductive AccountingPhase where
  | begin | verify | update | commit
  deriving DecidableEq, Repr

inductive AccountingCode where
  | busy | locked | other
  deriving DecidableEq, Repr

inductive AccountingRollback where
  | notAttempted | succeeded (autocommit : Bool) | failed (autocommit : Bool)
  deriving DecidableEq, Repr

inductive AccountingObservation where
  | committed (autocommit : Bool)
  | failure (phase : AccountingPhase) (code : AccountingCode) (autocommit : Bool)
      (rollback : AccountingRollback)
  | unconfirmed (committed : Bool)
  deriving DecidableEq, Repr

inductive AccountingFailure where
  | permanent | ambiguousCommit | rollbackFailure
  deriving DecidableEq, Repr

inductive AccountingDecision where
  | committed | committedWithoutReply | retry
  | fenced (discard : Bool) (reason : AccountingFailure)
  deriving DecidableEq, Repr

def AccountingObservation.classify : AccountingObservation → AccountingDecision
  | .committed true => .committed
  | .committed false => .fenced true .ambiguousCommit
  | .unconfirmed true => .committedWithoutReply
  | .unconfirmed false => .fenced false .ambiguousCommit
  | .failure phase code autocommit rollback =>
    let idle := match rollback with
      | .notAttempted => autocommit
      | .succeeded idle | .failed idle => idle
    let clean := match autocommit, rollback with
      | true, .notAttempted => phase != .commit
      | false, .succeeded true => true
      | _, _ => false
    if (code == .busy || code == .locked) && clean then .retry
    else
      let reason := match rollback with
        | .failed _ | .succeeded false => .rollbackFailure
        | _ => if phase == .commit then .ambiguousCommit else .permanent
      .fenced (!idle) reason

inductive OwnerObservation where
  | verified (owner : Lifecycle.Ownership)
  | unverified
  | lost
  deriving DecidableEq, Repr

structure Submission where
  operationKey : String
  kind : Input.Kind
  literal : String
  expires : Nat
  deriving DecidableEq, Repr

structure NativeCapability where
  nativeVersion : Option String
  deriving DecidableEq, Repr

inductive ReceiptRequest where
  | insert (identity : Input.Identity) (path : Input.Path) (metadata : ReceiptMetadata := {})
  | lookupAdmission (key : OperationKey)
  | deferred (identity : Input.Identity) (change : Input.Change) (metadata : ReceiptMetadata := {})
      (waitMs : Nat := 0)
  | read (identity : Input.Identity) (waitMs : Nat := 0)
  | record (identity : Input.Identity) (result : Input.Row) (metadata : ReceiptMetadata := {})
      (waitMs : Nat := 0) (expected : Option (Input.Row × String) := none)
  deriving DecidableEq, Repr

inductive Request where
  | reserve (owner : Lifecycle.Ownership) (reservation : Queue.Reservation)
  | release (owner : Lifecycle.Ownership) (reservation : Queue.Reservation)
  | uncertain (owner : Lifecycle.Ownership) (reservation : Queue.Reservation) (attemptedAt : String)
  | account (pending : Accounting) (waitMs : Nat)
  | ptyWrite (write : WriteRequest)
  | receipt (request : ReceiptRequest)
  deriving DecidableEq, Repr

structure RequestId where
  invocation : Nat
  occurrence : Nat
  deriving DecidableEq, Repr

inductive Response where
  | storage (result : TransactionResult)
  | accounting (observed : AccountingObservation)
  | write (result : WriteResult)
  | receipt (observed : Option (Input.Identity × Input.Row)) (metadata : ReceiptMetadata := {})
  | noResponse | outstanding | processLost
  deriving DecidableEq, Repr

def Response.accountingDecision : Response → AccountingDecision
  | .accounting observed => observed.classify
  | .noResponse | .processLost => .fenced false .ambiguousCommit
  | _ => .fenced false .permanent

structure Reply where
  id : RequestId
  request : Request
  response : Response
  deriving DecidableEq, Repr

structure DrainInput where
  config : Drain.Config
  request : Drain.Request
  rounds : List Drain.Round
  deriving DecidableEq, Repr

structure DirectorHost where
  platform : Lifecycle.HostPlatform
  uid : Nat
  bindingObservation : Option (Nat × DirectorStatus.BindingObservation) := none
  publication : Option DirectorStatus.Publication := none
  bind : Option DirectorStatus.BindObservation := none
  socketAtClose : Option DirectorStatus.Metadata := none
  accept : DirectorStatus.Accept := .idle
  clients : List (Nat × DirectorStatus.Io) := []

def DrainInput.quiescent (now : Nat) : DrainInput :=
  let capacity := Drain.quota
  let fact (endpoint : Drain.Endpoint) (reply : Drain.Reply) : Drain.Fact :=
    ⟨endpoint, now, now, reply⟩
  let facts := [fact (.humanRead capacity) (.read .wouldBlock),
    fact (.childRead capacity) (.read .wouldBlock), fact .displayFlush (.callback .complete),
    fact .health (.health (some ⟨false, 0, none, .composerEmpty, .notVisible⟩))]
  ⟨⟨capacity, capacity⟩,
    { startedAt := now, deadline := now + 200, mode := .retain, verifiedChatAt := none },
    [⟨now, facts, now⟩]⟩

inductive ReceiptControl where
  | query (key : OperationKey) (identity : Input.Identity) (deadline : Nat)
  | reconcile (key : OperationKey) (identity : Input.Identity) (expected : Input.Row)
      (disposition : Input.Disposition) (evidenceRef : String) (deadline : Nat)
  | retire (key : OperationKey) (identity : Input.Identity) (disposition : Input.Disposition) (deadline : Nat)
  deriving DecidableEq, Repr

def ReceiptControl.key : ReceiptControl → OperationKey
  | .query key .. | .reconcile key .. | .retire key .. => key

inductive ReceiptControlResult where
  | rejected (cause : String)
  | missing
  | present (receipt : Receipt) (stage : Events.Stage) (outputSequence : Option Nat)
  | settled (identity : Input.Identity) (disposition : Input.Disposition)
  | retired (identity : Input.Identity)
  deriving DecidableEq, Repr

inductive Effect where
  | request (id : RequestId) (request : Request)
  | forwardedOutput (bytes : List UInt8)
  | ownerFenced (owner : Lifecycle.Ownership)
  | discardAccountingConnection
  | inputResult (key : OperationKey) (row : Input.Row) (diagnostic : Option String)
      (metadata : ReceiptMetadata := {})
  | receiptControlResult (key : OperationKey) (result : ReceiptControlResult)
  | housekeeping (action : Housekeeping.Action)
  | directorStatus (effect : DirectorStatus.Effect)
  | diagnostic (text : String)
  | exit (status : Int)
  deriving DecidableEq, Repr

structure PlanningClock where
  deadline : Nat
  fitSamples : List Nat

structure PreviewWallStamps where
  reservation : String
  attempt : String
  completion : String

structure BoundEvent where
  state : Events.State
  context : Events.Context
  row : Events.Row

structure HeadAssociation where
  database : Lifecycle.DatabaseIdentity
  messageId : Int
  result : Except String (Option BoundEvent)

@[spec_entry] def HeadAssociation.ordinary (database : Lifecycle.DatabaseIdentity)
    (messageId : Int) : HeadAssociation :=
  ⟨database, messageId, .ok none⟩

structure Turn where
  now : Nat
  service : Bool := true
  owner : OwnerObservation
  shutdown : Bool := false
  nativeExit : Option Lifecycle.NativeExit := none
  cleanupComplete : Bool := false
  priorOwner : Lifecycle.ProcessEvidence := .unknown
  ptyReads : List (List UInt8) := []
  outerReads : List (List UInt8) := []
  inserts : List Storage.MessageRow := []
  headAssociation : Option HeadAssociation := none
  wallStamp : String
  previewWallStamps : Option PreviewWallStamps := none
  paneLocked : Bool := false
  paneBusy : Bool := false
  drainedAt : Option Nat := none
  drainAcquiredAt : Option Nat := none
  observationGaps : Nat := 0
  submissionCommitAt : Option Nat := none
  drain : Option DrainInput := none
  resizePending : Bool := false
  resize : Option (Nat × Nat) := none
  planningPending : Bool := false
  planningClock : Option PlanningClock := none
  reopen : Option Scenario := none
  submissions : List Submission := []
  receiptControl : Option ReceiptControl := none
  nativeCapability : Option NativeCapability := none
  housekeeping : Option Housekeeping.Evidence := none
  directorStatus : Option DirectorHost := none
  replies : List Reply := []
  submittedResults : List Input.Identity := []

def Turn.previewReservationStamp (turn : Turn) : String :=
  (turn.previewWallStamps.map (·.reservation)).getD turn.wallStamp

def Turn.previewAttemptStamp (turn : Turn) : String :=
  (turn.previewWallStamps.map (·.attempt)).getD turn.wallStamp

def Turn.previewCompletionStamp (turn : Turn) : String :=
  (turn.previewWallStamps.map (·.completion)).getD turn.wallStamp

attribute [spec_entry] Scenario RecipientKey OperationKey MessagePart WriteRequest WriteResult
  ReceiptMetadata Receipt Receipt.eventReceipt ReceiptRequest Accounting Request RequestId Response Effect
  ReceiptControl ReceiptControlResult
  DrainInput DrainInput.quiescent DirectorHost NativeCapability PreviewWallStamps Turn
  Turn.previewReservationStamp Turn.previewAttemptStamp Turn.previewCompletionStamp
  AccountingObservation.classify Response.accountingDecision

end Runner

attribute [guide_entry] Runner.ReceiptControl Runner.ReceiptControlResult Runner.Receipt
