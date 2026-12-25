import Spec.Runner.InputService

namespace Runner.InputService

theorem preflight_new_absent {state : State} {key : OperationKey} {submission : Submission}
    {target epoch id : Nat} {created : Int} {identity : Input.Identity}
    (fresh : preflight key submission target epoch id created state.receipts = .ok (.new identity)) :
    state.entry key = none := by
  cases found : state.entry key with
  | none => rfl
  | some entry =>
    have lookup : state.receipts.find? (·.key == key) = some entry.receipt := by
      unfold State.receipts
      rw [List.find?_map]
      exact congrArg (Option.map Entry.receipt) found
    unfold preflight at fresh
    cases digest : payloadDigest key.run submission.kind submission.literal <;>
      simp [digest, lookup, Bind.bind, Except.bind, Pure.pure, Except.pure] at fresh

theorem entry_absent {state : State} {key : OperationKey} (absent : state.entry key = none) :
    ∀ entry ∈ state.entries, entry.key ≠ key := by
  simpa [State.entry, List.find?_eq_none] using absent

theorem find_replace_other (entries : List Entry) (replacement : Entry) (key : OperationKey)
    (different : replacement.key ≠ key) :
    (entries.map (fun stored => if stored.key == replacement.key then replacement else stored)).find?
      (fun entry => entry.key == key) = entries.find? (fun entry => entry.key == key) := by
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    simp only [List.map_cons, List.find?_cons, ih]
    by_cases same : head.key = replacement.key
    · have miss : (replacement.key == key) = false := by simpa using different
      simp [same, miss]
    · simp [same]

theorem find_replace_present (entries : List Entry) (replacement : Entry) (old : Entry)
    (present : entries.find? (fun entry => entry.key == replacement.key) = some old) :
    (entries.map (fun stored => if stored.key == replacement.key then replacement else stored)).find?
      (fun entry => entry.key == replacement.key) = some replacement := by
  induction entries with
  | nil => cases present
  | cons head tail ih =>
    by_cases same : head.key = replacement.key
    · simp [same]
    · simp [same] at present
      have miss : (head.key == replacement.key) = false := by simpa using same
      simp only [List.map_cons, List.find?_cons, ih present]
      simp [miss]

theorem find_append_other (entries : List Entry) (fresh : Entry) (key : OperationKey)
    (different : fresh.key ≠ key) :
    (entries ++ [fresh]).find? (fun entry => entry.key == key) =
      entries.find? (fun entry => entry.key == key) := by
  simp [List.find?_append, different]

theorem find_append_absent (entries : List Entry) (fresh : Entry)
    (absent : entries.find? (fun entry => entry.key == fresh.key) = none) :
    (entries ++ [fresh]).find? (fun entry => entry.key == fresh.key) = some fresh := by
  simp [List.find?_append, absent]

attribute [spec_entry] preflight_new_absent entry_absent find_replace_other find_replace_present
  find_append_other find_append_absent

end Runner.InputService
