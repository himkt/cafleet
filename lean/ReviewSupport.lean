import Spec.Cli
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

def expectFailure [DecidableEq ε] [Repr ε] (label : String)
    (actual : Except ε α) (expected : ε) : IO Unit := do
  match actual with
  | .error cause => expectExact label cause expected
  | .ok _ => throw <| IO.userError s!"{label}: expected error {repr expected}, got success"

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

def brokerMessage (id sender recipient : Nat) (body : String) (event : Option Nat) : String :=
  Lean.Json.compress (Lean.Json.mkObj [("message", Lean.Json.mkObj [
    ("message_id", Lean.toJson id), ("from_member_id", Lean.toJson sender),
    ("to_member_id", Lean.toJson recipient), ("created_at", .str "2026-02-03T01:02:00+00:00"),
    ("status_state", .str "sent"), ("status_timestamp", .str "2026-02-03T01:02:01+00:00"),
    ("text", .str body), ("event_id", event.map Lean.toJson |>.getD .null)])])

def cliRequests (result : Cli.Transition) : List (String × List String) :=
  result.effects.filterMap fun
    | .request operation arguments => some (operation, arguments)
    | _ => none

def cliCommits (result : Cli.Transition) : List String :=
  result.effects.filterMap fun
    | .commit operation => some operation
    | _ => none

def runnerRequests (effects : List Runner.Effect) : List (Runner.RequestId × Runner.Request) :=
  effects.filterMap fun
    | .request id request => some (id, request)
    | _ => none

def approvalScreen (bracketed : Bool) (draft : String := "") : List UInt8 :=
  let border := String.ofList (List.replicate 120 '─')
  ("\x1b[?1049h" ++ (if bracketed then "\x1b[?2004h" else "") ++
    "\x1b[2J\x1b[20;1H  Would you like to run the following command?\r\n" ++
    "  Environment: local\r\n  Reason: fixture\r\n  $ echo fixture\r\n\r\n\r\n" ++
    "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
    "  Press enter to confirm or esc to cancel" ++
    s!"\x1b[36;1H{border}\r\n\x1b[1m›\x1b[0m {draft}\r\n{border}\r\n  GPT-6\x1b[26;1H").toUTF8.data.toList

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
