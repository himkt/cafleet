import Spec.Runner.Types
import Spec.Detector.Submission

namespace Runner

structure Deadlines where
  regular : Option Nat := none
  occupied : Option (MessageTarget × Nat) := none
  deriving DecidableEq, Repr

structure Due where
  regular : Bool
  occupied : Bool
  deriving DecidableEq, Repr

def schedule (saved : Deadlines) (slot : Option MessageTarget) (now : Nat) (service : Bool) :
    Due × Deadlines :=
  if !service then (⟨false, false⟩, saved)
  else
    let regular := saved.regular.all (· ≤ now)
    let occupied := slot.any fun target =>
      saved.occupied.all fun (previous, deadline) => target ≠ previous || deadline ≤ now
    let nextRegular := if regular then some (now + 250) else saved.regular
    let nextOccupied := slot.bind fun target =>
      if occupied then some (target, now + 50) else saved.occupied
    (⟨regular, occupied⟩, ⟨nextRegular, nextOccupied⟩)

def attemptDeadline (started : Nat) (clientExpires : Option Nat) : Nat :=
  clientExpires.elim (started + 5000) (min (started + 5000))

def literalCutoff (deadline : Nat) : Nat := deadline - 250

def submitHasMargin (now deadline : Nat) : Bool := now + 2250 ≤ deadline

def verificationCutoff (submittedAt deadline : Nat) : Nat := min (submittedAt + 2000) deadline

inductive ComposerComparison where
  | incomplete | complete | retained | suggestion | bare | unreadable
  deriving DecidableEq, Repr

structure BareEditor where
  resizeSeq : Nat
  observationGaps : Nat
  rows : Nat
  cols : Nat
  paintedCols : Nat
  layout : String
  top : Nat
  bottom : Nat
  deriving DecidableEq, Repr

structure Verification where
  cutoff : Nat
  submittedSeq : Nat
  firstBare : Option Nat := none
  bareEditor : Option BareEditor := none
  deriving DecidableEq, Repr

def Verification.clearBare (verification : Verification) : Verification :=
  { verification with firstBare := none, bareEditor := none }

inductive SubmitOutcome where
  | wait (verification : Verification) | accepted | submitUnconfirmed
  deriving DecidableEq, Repr

def verifySubmit (verification : Verification) (acquiredAt evaluatedAt outputSeq : Nat)
    (comparison : ComposerComparison) (editor : Option BareEditor := none) : SubmitOutcome :=
  if verification.cutoff ≤ evaluatedAt then .submitUnconfirmed
  else if acquiredAt > evaluatedAt || outputSeq ≤ verification.submittedSeq then .wait verification.clearBare
  else match comparison with
    | .suggestion => .accepted
    | .bare =>
      let first := if editor == verification.bareEditor then verification.firstBare else none
      let evidence := Detector.corroborateBare first evaluatedAt
      if evidence.accepted then .accepted
      else .wait { verification with firstBare := evidence.clearedAt, bareEditor := editor }
    | _ => .wait verification.clearBare

theorem verify_at_cutoff (verification : Verification) (acquiredAt outputSeq : Nat)
    (comparison : ComposerComparison) :
    verifySubmit verification acquiredAt verification.cutoff outputSeq comparison = .submitUnconfirmed := by
  simp [verifySubmit]

theorem submit_margin_boundary (now : Nat) :
    submitHasMargin now (now + 2250) = true ∧ submitHasMargin now (now + 2249) = false := by
  simp [submitHasMargin]

attribute [spec_entry] schedule attemptDeadline literalCutoff submitHasMargin verificationCutoff
  verifySubmit verify_at_cutoff submit_margin_boundary

end Runner

attribute [guide_entry] Runner.verifySubmit Runner.schedule
