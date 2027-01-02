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
  | staleLastOrdinal (stored observed : Nat)
  | windowRead (cause : error)
  deriving DecidableEq, Repr

def fleetWindowName (fleetId : Int) (ordinal : Nat) : String :=
  s!"cafleet-{fleetId}-{ordinal}"

private def follows (previous : Option Nat) (ordinal : Nat) : Bool :=
  match previous with
  | none => ordinal == 0
  | some prior => prior < ordinal

def chooseSlot (fleetId : Int) (lastWindowOrdinal : Nat) (multiplexer : Multiplexer)
    (windows : List (Except error Window)) :
    Except (SlotError error) SlotChoice :=
  match windows with
  | [] => .error .missingDirector
  | _ :: _ => scan none none windows
where
  scan (previous : Option Nat) (choice : Option (Window × Side)) :
      List (Except error Window) → Except (SlotError error) SlotChoice
    | [] =>
        match choice with
        | some (window, side) => .ok (.existing window side)
        | none =>
          let observed := previous.getD 0
          if observed ≤ lastWindowOrdinal then
            let ordinal := lastWindowOrdinal + 1
            .ok (.newWindow ordinal (fleetWindowName fleetId ordinal) .left)
          else .error (.staleLastOrdinal lastWindowOrdinal observed)
    | .error cause :: _ => .error (.windowRead cause)
    | .ok window :: remaining =>
        if follows previous window.ordinal then
          let selected := choice.orElse fun _ => (chooseSide multiplexer window).map (window, ·)
          scan (some window.ordinal) selected remaining
        else
          .error (.invalidOrdinal previous window.ordinal)

private theorem scan_fresh
    (selected : chooseSlot.scan fleetId lastWindowOrdinal multiplexer previous choice windows =
      .ok (.newWindow ordinal name side)) :
    ordinal = lastWindowOrdinal + 1 ∧ previous.getD 0 < ordinal ∧
      ∀ window, Except.ok window ∈ windows → window.ordinal < ordinal := by
  induction windows generalizing previous choice with
  | nil =>
    cases choice with
    | some chosen => cases chosen; cases selected
    | none =>
      simp only [chooseSlot.scan] at selected
      split at selected
      · rename_i latest
        simp at selected
        obtain ⟨rfl, _, _⟩ := selected
        exact ⟨rfl, Nat.lt_succ_of_le latest, by simp⟩
      · cases selected
  | cons head tail ih =>
    cases head with
    | error cause => simp [chooseSlot.scan] at selected
    | ok current =>
      simp only [chooseSlot.scan] at selected
      split at selected
      · rename_i ordered
        obtain ⟨last, below, rest⟩ := ih selected
        have monotone : previous.getD 0 ≤ current.ordinal := by
          cases previous with
          | none => exact Nat.zero_le _
          | some prior => exact Nat.le_of_lt (by simpa [follows] using ordered)
        exact ⟨last, Nat.lt_of_le_of_lt monotone below, fun window present => by
          rcases List.mem_cons.mp present with same | later
          · cases Except.ok.inj same
            exact below
          · exact rest window later⟩
      · cases selected

theorem chooseSlot_fresh
    (selected : chooseSlot fleetId lastWindowOrdinal multiplexer windows =
      .ok (.newWindow ordinal name side)) :
    ordinal = lastWindowOrdinal + 1 ∧
      ∀ window, Except.ok window ∈ windows → window.ordinal < ordinal := by
  cases windows with
  | nil => cases selected
  | cons head tail =>
    obtain ⟨last, _, windows⟩ := scan_fresh selected
    exact ⟨last, windows⟩

attribute [spec_entry] fits admits canAdmit canAdmit_iff admission firstOverflow fullColumn
  editorRows slotRows composerFitsBudget eligibleSides chooseSide fleetWindowName chooseSlot chooseSlot_fresh

#print axioms canAdmit_iff
#print axioms admission
#print axioms firstOverflow
#print axioms fullColumn
#print axioms composerFitsBudget
#print axioms chooseSlot_fresh

end Layout
