import Spec.Guide

namespace Layout

def cap : Nat := 8

def fits (height count slot : Nat) : Prop :=
  count ≤ cap ∧ count * slot ≤ height

def admits (overflow : Bool) (height residents slot : Nat) : Prop :=
  (overflow = true ∧ residents = 0) ∨ fits height (residents + 1) slot

instance (overflow : Bool) (h n s : Nat) : Decidable (admits overflow h n s) := by
  unfold admits fits
  infer_instance

def canAdmit (overflow : Bool) (h n s : Nat) : Bool :=
  decide (admits overflow h n s)

theorem canAdmit_iff (overflow : Bool) (h n s : Nat) :
    canAdmit overflow h n s = true ↔ admits overflow h n s := by
  simp [canAdmit]

theorem admission (height count slot : Nat) (positive : 0 < count) :
    (count ≤ cap ∧ height / count ≥ slot) ↔ fits height count slot :=
  and_congr_right fun _ => (Nat.le_div_iff_mul_le positive).trans (by rw [Nat.mul_comm])

theorem firstOverflow (height slot : Nat) : admits true height 0 slot :=
  Or.inl ⟨rfl, rfl⟩

theorem fullColumn (overflow : Bool) (height slot : Nat) : ¬ admits overflow height 8 slot := by
  simp [admits, fits, cap]

inductive Multiplexer where
  | tmux
  | herdr
  deriving DecidableEq, Repr

def slotRows (multiplexer : Multiplexer) (minimumEditorRows : Option Nat) : Nat :=
  let chrome := match multiplexer with
    | .tmux => 1
    | .herdr => 2
  max 14 (minimumEditorRows.getD 14) + chrome

def largestSlot (multiplexer : Multiplexer) (creating : Option Nat)
    (residents : List (Option Nat)) : Nat :=
  residents.foldl (fun largest minimum => max largest (slotRows multiplexer minimum))
    (slotRows multiplexer creating)

inductive Side where
  | left
  | right
  deriving DecidableEq, Repr

def eligibleSides (ordinal : Nat) : List Side :=
  if ordinal = 0 then [.right] else [.left, .right]

structure Window where
  ordinal : Nat
  windowId : String
  windowName : String
  height : Nat
  left : List (Option Nat)
  right : List (Option Nat)
  deriving DecidableEq, Repr

def Window.residents (window : Window) : Side → List (Option Nat)
  | .left => window.left
  | .right => window.right

inductive SlotChoice where
  | existing (window : Window) (side : Side)
  | newWindow (ordinal : Nat) (windowName : String) (side : Side)
  deriving DecidableEq, Repr

inductive SlotError (error : Type) where
  | missingDirector
  | invalidOrdinal (expectedAfter : Option Nat) (observed : Nat)
  | windowRead (cause : error)
  deriving DecidableEq, Repr

def fleetWindowName (fleetId : Int) (ordinal : Nat) : String :=
  s!"cafleet-{fleetId}-{ordinal}"

def chooseSlot (fleetId : Int) (lastWindowOrdinal : Nat) (multiplexer : Multiplexer)
    (creating : Option Nat) (windows : List (Except error Window)) :
    Except (SlotError error) SlotChoice :=
  match windows with
  | [] => .error .missingDirector
  | _ :: _ => scan none windows
where
  scan (previous : Option Nat) :
      List (Except error Window) → Except (SlotError error) SlotChoice
    | [] =>
        let ordinal := lastWindowOrdinal + 1
        .ok (.newWindow ordinal (fleetWindowName fleetId ordinal) .left)
    | .error cause :: _ => .error (.windowRead cause)
    | .ok window :: remaining =>
        let ordered := match previous with
          | none => window.ordinal == 0
          | some ordinal => ordinal < window.ordinal
        if ordered then
          let side := (eligibleSides window.ordinal).find? fun side =>
            let residents := window.residents side
            canAdmit (window.ordinal > 0) window.height residents.length
              (largestSlot multiplexer creating residents)
          match side with
          | some side => .ok (.existing window side)
          | none => scan (some window.ordinal) remaining
        else
          .error (.invalidOrdinal previous window.ordinal)

attribute [spec_entry] fits admits canAdmit canAdmit_iff admission firstOverflow fullColumn
  slotRows largestSlot eligibleSides fleetWindowName chooseSlot

#print axioms canAdmit_iff
#print axioms admission
#print axioms firstOverflow
#print axioms fullColumn

end Layout

attribute [guide_entry] Layout.fits Layout.admits Layout.slotRows Layout.largestSlot
  Layout.eligibleSides Layout.canAdmit
