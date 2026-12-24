import Spec.Runner.Types

namespace Runner

structure Deadlines where
  regular : Option Nat := none
  occupied : Option (MessagePart × Nat) := none
  deriving DecidableEq, Repr

structure Due where
  regular : Bool
  occupied : Bool
  deriving DecidableEq, Repr

def schedule (saved : Deadlines) (slot : Option MessagePart) (now : Nat) (service : Bool) :
    Due × Deadlines :=
  if !service then (⟨false, false⟩, saved)
  else
    let regular := saved.regular.all (· ≤ now)
    let occupied := slot.any fun part =>
      saved.occupied.all fun (previous, deadline) => part ≠ previous || deadline ≤ now
    let nextRegular := if regular then some (now + 250) else saved.regular
    let nextOccupied := slot.bind fun part =>
      if occupied then some (part, now + 50) else saved.occupied
    (⟨regular, occupied⟩, ⟨nextRegular, nextOccupied⟩)

def attemptDeadline (started : Nat) (clientExpires : Option Nat) : Nat :=
  clientExpires.elim (started + 5000) (min (started + 5000))

def literalCutoff (deadline : Nat) : Nat := deadline - 250

def submitHasMargin (now deadline : Nat) : Bool := now + 2250 ≤ deadline

def verificationCutoff (submittedAt deadline : Nat) : Nat := min (submittedAt + 2000) deadline

inductive ComposerComparison where
  | incomplete | complete | retained | suggestion | bare | unreadable
  deriving DecidableEq, Repr

structure Verification where
  cutoff : Nat
  submittedSeq : Nat
  firstBare : Option Nat := none
  deriving DecidableEq, Repr

inductive SubmitOutcome where
  | wait (verification : Verification) | accepted | submitUnconfirmed
  deriving DecidableEq, Repr

def verifySubmit (verification : Verification) (acquiredAt evaluatedAt outputSeq : Nat)
    (comparison : ComposerComparison) : SubmitOutcome :=
  if verification.cutoff ≤ evaluatedAt then .submitUnconfirmed
  else if acquiredAt > evaluatedAt || outputSeq ≤ verification.submittedSeq then .wait verification
  else match comparison with
    | .suggestion => .accepted
    | .bare =>
      match verification.firstBare with
      | some first => if first + 50 ≤ acquiredAt then .accepted else .wait verification
      | none => .wait { verification with firstBare := some acquiredAt }
    | _ => .wait { verification with firstBare := none }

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
