import Init

namespace Layout

theorem admission (height count slot : Nat) (positive : 0 < count) :
    (count ≤ 8 ∧ height / count ≥ slot) ↔
    (count ≤ 8 ∧ count * slot ≤ height) :=
  and_congr_right fun _ => (Nat.le_div_iff_mul_le positive).trans (by rw [Nat.mul_comm])

#print axioms admission

end Layout
