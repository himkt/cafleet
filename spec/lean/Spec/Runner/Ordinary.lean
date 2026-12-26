import Spec.Runner.Write
import Spec.Wire

namespace Runner

namespace Housekeeping

@[spec_entry] def validateTarget (expected observed : Target) : Except ReadFailure (Option String) := do
  unless observed.owner == expected.owner && observed.running &&
      observed.owner.kind == .runner do
    throw (.fatal "input coordinator no longer owns a running run")
  if observed.runFingerprint != expected.runFingerprint ||
      observed.nativeVersion != expected.nativeVersion then return some "target_changed"
  if observed.memberFleet.isNone || observed.memberFleet != expected.memberFleet then
    return some "target_inactive"
  if !observed.ordinaryMember || observed.placement != expected.placement then
    return some "target_changed"
  observed.lockValid
  return none

@[spec_entry] def recheckTarget (owner : Lifecycle.Ownership) (evidence : Option Evidence) :
    Except ReadFailure (Option String) := do
  let some observed := evidence | throw .deadline
  unless observed.expected.owner == owner do
    throw (.fatal "input target check does not match the runner")
  let sweep ← observed.sweep
  sweep.committed
  validateTarget observed.expected sweep.target

end Housekeeping

def inputKind : Input.Kind → String
  | .prompt => "prompt"
  | .exec => "exec"

def payloadDigest (run : Nat) (kind : Input.Kind) (literal : String) : Except String String :=
  Wire.canonicalDigest (.obj [
    ("kind", .str (inputKind kind)), ("literal", .str literal), ("run_id", .num ⟨Int.ofNat run, 0⟩)])

inductive Intake where
  | bound (receipt : Receipt) (same : Bool)
  | capacity
  | new (identity : Input.Identity)
  deriving DecidableEq, Repr

def preflight (key : OperationKey) (submitting : Submission) (target epoch inputId : Nat)
    (createdAt : Int) (receipts : List Receipt) : Except String Intake := do
  let digest ← payloadDigest key.run submitting.kind submitting.literal
  if let some stored := receipts.find? (·.key == key) then
    return .bound stored (stored.identity.kind == submitting.kind && stored.identity.digest == digest)
  if (receipts.filter (fun entry => match entry.row with
      | .settled _ => false
      | _ => true)).length ≥ 4096 then
    return .capacity
  return .new ⟨key.run, key.key, inputId, submitting.kind, digest, createdAt, target, epoch⟩

def initialReceipt (path : Input.Path) : Input.Row :=
  match path with
  | .immediate => .inProgress
  | .deferred => .ready

def TransactionResult.didCommit : TransactionResult → Bool
  | .committed | .lostReply true => true
  | _ => false

def insertion (key : OperationKey) (identity : Input.Identity) (path : Input.Path)
    (outcome : TransactionResult) (metadata : ReceiptMetadata := {}) : Option Receipt :=
  if outcome.didCommit then some ⟨key, identity, initialReceipt path, metadata⟩ else none

structure Deferred where
  receipt : Receipt
  change : Input.Change
  deadline : Nat
  deriving DecidableEq, Repr

def Deferred.apply (pending : Deferred) (outcome : TransactionResult)
    (metadata : ReceiptMetadata := pending.receipt.metadata) : Except String Deferred := do
  if pending.receipt.row ≠ pending.change.source then throw "deferred input source changed"
  if outcome.didCommit then
    return { pending with receipt := { pending.receipt with row := pending.change.destination, metadata } }
  return pending

inductive Recovery where
  | wait | fence | retry (pending : Deferred) | expire (pending : Deferred)
  | suspend (pending : Deferred) | confirmBegin | confirmRestore | publish
  deriving DecidableEq, Repr

def Deferred.recover (pending : Deferred) (reading : Response) (now : Nat)
    (authorized eligible : Bool) : Recovery :=
  match reading with
  | .receipt (some (identity, row)) metadata =>
    if identity ≠ pending.receipt.identity || row ≠ pending.receipt.row || metadata ≠ pending.receipt.metadata ||
        (row ≠ pending.change.source && row ≠ pending.change.destination) then .fence
    else if !authorized then .wait
    else match pending.change with
      | .settle _ => if row == pending.change.destination then .publish else .retry pending
      | .beginAttempt =>
        if pending.deadline ≤ now then
          let source := if row == .ready then Input.Source.ready else .inProgress
          .expire { pending with change := .settle source }
        else if row == pending.change.source then
          if eligible then .retry pending else .wait
        else if eligible then .confirmBegin else .suspend { pending with change := .restore }
      | .restore =>
        if pending.deadline ≤ now then
          let source := if row == .ready then Input.Source.ready else .inProgress
          .expire { pending with change := .settle source }
        else if row == pending.change.source then .retry pending
        else .confirmRestore
  | .receipt none _ | .processLost => .fence
  | _ => .wait

def ordinaryLiteral (backend : Detector.Backend) (snapshot : Terminal.Snapshot)
    (kind : Input.Kind) (body : String) : Literal :=
  let op := if kind == .exec then Detector.Operation.exec else .prompt
  let plan := Detector.submissionPlan backend .member op
  let literal := Literal.pin snapshot (plan.framing == .bracketedPaste) body
  { literal with bytes := plan.operationPrefix.toUTF8.data.toList ++ literal.bytes }

def submitRequest (active : ActiveWrite) (now : Nat) (comparison : ComposerComparison)
    (verified locked : Bool) (bytes : List UInt8) : Option WriteRequest :=
  if active.offset == active.literal.bytes.length && active.offset > 0 && locked &&
      now < active.deadline && (!verified || (comparison == .complete && submitHasMargin now active.deadline))
      && !bytes.isEmpty then
    some ⟨active.target, .submit, active.attempt, 0, bytes⟩
  else none

theorem rolled_back_insertion_unbound (key : OperationKey) (identity : Input.Identity)
    (path : Input.Path) : insertion key identity path .rolledBack = none := rfl

theorem lost_committed_insertion_binds (key : OperationKey) (identity : Input.Identity)
    (path : Input.Path) : insertion key identity path (.lostReply true) =
      some ⟨key, identity, initialReceipt path, {}⟩ := rfl

theorem submit_at_deadline (active : ActiveWrite) (comparison : ComposerComparison)
    (verified locked : Bool) (bytes : List UInt8) :
    submitRequest active active.deadline comparison verified locked bytes = none := by
  simp [submitRequest]

attribute [spec_entry] payloadDigest preflight insertion Deferred.apply Deferred.recover ordinaryLiteral
  submitRequest rolled_back_insertion_unbound lost_committed_insertion_binds submit_at_deadline

end Runner

attribute [guide_entry] Runner.preflight Runner.insertion Runner.Housekeeping.validateTarget
