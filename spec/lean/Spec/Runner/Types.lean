import Spec.Guide
import Spec.Input
import Spec.Lifecycle
import Spec.Queue
import Spec.Terminal
import Spec.Detector.Registry
import Spec.Drain
import Spec.DirectorStatus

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

structure Receipt where
  key : OperationKey
  identity : Input.Identity
  row : Input.Row
  deriving DecidableEq, Repr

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
  executableProfiles : List Input.Kind
  deriving DecidableEq, Repr

inductive ReceiptRequest where
  | insert (identity : Input.Identity) (path : Input.Path)
  | deferred (identity : Input.Identity) (change : Input.Change)
  | read (identity : Input.Identity)
  | record (identity : Input.Identity) (result : Input.Row)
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
  | write (result : WriteResult)
  | receipt (observed : Option (Input.Identity × Input.Row))
  | noResponse | outstanding | processLost
  deriving DecidableEq, Repr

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

inductive Effect where
  | request (id : RequestId) (request : Request)
  | forwardedOutput (bytes : List UInt8)
  | ownerFenced (owner : Lifecycle.Ownership)
  | inputResult (key : OperationKey) (row : Input.Row) (diagnostic : Option String)
  | housekeeping (action : Housekeeping.Action)
  | directorStatus (effect : DirectorStatus.Effect)
  | diagnostic (text : String)
  | exit (status : Int)
  deriving DecidableEq, Repr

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
  wallStamp : String
  paneLocked : Bool := false
  paneBusy : Bool := false
  drainedAt : Option Nat := none
  drainAcquiredAt : Option Nat := none
  drain : Option DrainInput := none
  resizePending : Bool := false
  resize : Option (Nat × Nat) := none
  planningPending : Bool := false
  reopen : Option Scenario := none
  submissions : List Submission := []
  nativeCapability : Option NativeCapability := none
  housekeeping : Option Housekeeping.Evidence := none
  directorStatus : Option DirectorHost := none
  replies : List Reply := []

attribute [spec_entry] Scenario RecipientKey OperationKey MessagePart WriteRequest WriteResult
  Accounting Request RequestId Response Effect DrainInput DrainInput.quiescent DirectorHost NativeCapability Turn

end Runner
