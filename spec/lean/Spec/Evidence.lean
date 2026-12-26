import Spec.Screens
import Spec.Vectors

namespace Evidence

abbrev Recordings := List (String × String)

def check (vectors : String) (screens : Recordings) : Except String (Nat × Nat) := do
  let feeds ← (checkVectors vectors).mapError ("vectors: " ++ ·)
  let recordings ← (checkScreens screens).mapError ("screens: " ++ ·)
  pure (feeds, recordings)

def Accepts (vectors : String) (screens : Recordings) (observed : Nat × Nat) : Prop :=
  checkVectors vectors = .ok observed.1 ∧ checkScreens screens = .ok observed.2

theorem check_iff_accepts (vectors : String) (screens : Recordings) (observed : Nat × Nat) :
    check vectors screens = .ok observed ↔ Accepts vectors screens observed := by
  obtain ⟨feeds, recordings⟩ := observed
  unfold check Accepts
  cases checkVectors vectors <;> cases checkScreens screens <;>
    simp [Except.mapError, Bind.bind, Except.bind, Pure.pure, Except.pure]

attribute [spec_entry] check Accepts check_iff_accepts

#print axioms check_iff_accepts

end Evidence

attribute [guide_entry] Evidence.check_iff_accepts
