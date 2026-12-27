import Spec.Detector.Registry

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

def editorRows : Nat := 14

def slotRows (multiplexer : Multiplexer) : Nat :=
  editorRows + (match multiplexer with | .tmux => 1 | .herdr => 2)

theorem composerFitsBudget (backend : Detector.Backend) :
    (Detector.geometry backend).minRows ≤ editorRows := by
  cases backend <;> decide

inductive Side where
  | left
  | right
  deriving DecidableEq, Repr

structure Window where
  ordinal : Nat
  windowId : String
  windowName : String
  height : Nat
  left : List String
  right : List String
  shared : Bool := false
  deriving DecidableEq, Repr

def Window.residents (window : Window) : Side → List String
  | .left => window.left
  | .right => window.right

def eligibleSides (window : Window) : List Side :=
  if window.shared then []
  else if window.ordinal == 0 then [.right]
  else match window.left, window.right with
    | [], [] => []
    | [_], [] => [.right, .left]
    | _, [] => [.left]
    | [], _ => [.right]
    | left, right => if left.length ≤ right.length then [.left, .right] else [.right, .left]

def chooseSide (multiplexer : Multiplexer) (window : Window) : Option Side :=
  (eligibleSides window).find? fun side =>
    canAdmit (window.ordinal > 0) window.height (window.residents side).length (slotRows multiplexer)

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
    (windows : List (Except error Window)) :
    Except (SlotError error) SlotChoice :=
  match windows with
  | [] => .error .missingDirector
  | _ :: _ => scan none none windows
where
  scan (previous : Option Nat) (choice : Option SlotChoice) :
      List (Except error Window) → Except (SlotError error) SlotChoice
    | [] =>
        let ordinal := lastWindowOrdinal + 1
        .ok (choice.getD (.newWindow ordinal (fleetWindowName fleetId ordinal) .left))
    | .error cause :: _ => .error (.windowRead cause)
    | .ok window :: remaining =>
        let ordered := match previous with
          | none => window.ordinal == 0
          | some ordinal => ordinal < window.ordinal
        if ordered then
          let selected := choice.orElse fun _ => (chooseSide multiplexer window).map (.existing window)
          scan (some window.ordinal) selected remaining
        else
          .error (.invalidOrdinal previous window.ordinal)

attribute [spec_entry] fits admits canAdmit canAdmit_iff admission firstOverflow fullColumn
  editorRows slotRows composerFitsBudget eligibleSides chooseSide fleetWindowName chooseSlot

#print axioms canAdmit_iff
#print axioms admission
#print axioms firstOverflow
#print axioms fullColumn
#print axioms composerFitsBudget

end Layout

attribute [guide_entry] Layout.fits Layout.admits Layout.slotRows
  Layout.eligibleSides Layout.canAdmit
