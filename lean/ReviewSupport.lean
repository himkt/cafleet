import Spec.Runner.WriteBoundary.Runner

namespace ReviewSupport

def expectDecision [BEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual == expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

def expectExact [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

def expectSuccess [DecidableEq α] [Repr α] [Repr ε] (label : String)
    (actual : Except ε α) (expected : α) : IO Unit := do
  match actual with
  | .ok result => expectExact label result expected
  | .error cause => throw <| IO.userError s!"{label}: expected {repr expected}, got error {repr cause}"

def succeed (label : String) (result : Except String α) : IO α :=
  match result with
  | .ok value => pure value
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

def require (label : String) (condition : Bool) : IO Unit :=
  expectExact label condition true

def fixtureItem (items : List α) (index : Nat) : IO α :=
  match items[index]? with
  | some item => pure item
  | none => throw <| IO.userError s!"review fixture is missing item {index}"

open Runner Runner.WriteBoundary in
def recordedWriteReceipt (before : State) (turn : Runner.Turn)
    (binding : Binding) : IO WriteBoundary.Receipt := do
  let [issue] := issued before turn
    | throw <| IO.userError "Runner.WriteBoundary: expected one notification write"
  let some proof := issue.state.drainProof
    | throw <| IO.userError "Runner.WriteBoundary: missing the notification drain evidence"
  let state := issue.state
  let owner := state.scenario.owner
  let activity : Activity := ⟨state.outer.editorGeneration, proof.humanGeneration, proof.pointerGeneration,
    state.outer.submitGeneration, proof.resizeSeq⟩
  let anchor : Anchor := ⟨binding, activity, true, 0, turn.now + 200⟩
  let transaction : Transaction := ⟨.immediate, 0, turn.now, owner.database, .verified owner, binding,
    state.queued, false, false⟩
  let clocks : Readiness := ⟨proof.instanceId, proof.turn, turn.now, turn.now, turn.now, .wouldBlock, .wouldBlock⟩
  return ⟨issue.id, issue.write, anchor, ⟨some transaction, activity, 0, clocks, false, false⟩⟩

end ReviewSupport
