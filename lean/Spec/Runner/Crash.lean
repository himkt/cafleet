import Spec.Runner

namespace Runner.Crash

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨3, "birth"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "old"⟩

private def newOwner : Lifecycle.Ownership :=
  { owner with epoch := 5, process := ⟨4, "replacement"⟩, nonce := "new" }

def scenario : Scenario := ⟨.member, .codex, owner, 2, 1, 8, 80⟩
def replacement : Scenario := { scenario with owner := newOwner, invocation := 2 }

private def createdAt := "2026-02-03T01:02:05+00:00"
private def reservedAt := "2026-02-03T01:02:10+00:00"
def attemptedAt := "2026-02-03T01:02:11+00:00"
private def completedAt := "2026-02-03T01:02:12+00:00"
private def retiredAt := "2026-02-03T01:02:16+00:00"

def message : Storage.MessageRow := {
  id := 1, sender := 3, recipient := 2, createdAt, status := "queued", statusTimestamp := createdAt
  text := "hi" }

def initialReservation : Queue.Reservation := ⟨2, 1, reservedAt⟩
def lastAccount : Accounting := ⟨owner, initialReservation, completedAt⟩

private def literal :=
  "[cafleet #1 from #3] resume your work if something was running | fetch"

private def frame (text : String) (caret : Nat) : List UInt8 :=
  let border := String.ofList (List.replicate 80 '─')
  s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m {text}\r\n{border}\r\n  GPT-6\x1b[6;{caret + 3}H".toUTF8.data.toList

def emptyFrame := frame "\x1b[2mAsk Codex\x1b[0m" 0
def notificationShown := frame literal literal.length

def key : RecipientKey := ⟨owner.database, 2⟩
private def bytes (literal : String) : List UInt8 :=
  ("\x1b[200~" ++ literal ++ "\x1b[201~").toUTF8.data.toList

def firstWrite : WriteRequest := ⟨.message ⟨key, 1⟩, .literal, 1, 0, bytes literal⟩
private def manual : WriteRequest := ⟨.human, .forward, 3, 0, [13]⟩

private def pendingRow : Storage.MessageRow :=
  { message with previewReservedAt := some reservedAt }

def retiredRow (stamp : String) : Storage.MessageRow :=
  { message with status := "uncertain", statusTimestamp := stamp }

private def turn (now : Nat) (stamp : String) : Turn := { now, owner := .verified owner, wallStamp := stamp }
private def reply (occurrence : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, occurrence⟩, request, response⟩

def openAttempt : Turn :=
  { turn 0 reservedAt with
    ptyReads := [emptyFrame]
    inserts := [message]
    headAssociation := some (.ordinary owner.database message.id)
    preReserveAssociation := some (.ordinary owner.database message.id)
    paneLocked := true
    drainedAt := some emptyFrame.length
    previewWallStamps := some ⟨reservedAt, attemptedAt, completedAt⟩
    drainAcquiredAt := some 0
    drain := some (DrainInput.quiescent 0)
    replies := [reply 0 (.reserve owner initialReservation) (.storage .committed),
      reply 1 (.ptyWrite firstWrite) .outstanding] }

private def firstAccepted := WriteResult.accepted firstWrite.bytes.length

private def failAccount : Turn :=
  { turn 10 completedAt with replies := [reply 1 (.ptyWrite firstWrite) (.write firstAccepted),
    reply 2 (.account lastAccount 0) (.accounting (.failure .commit .busy false (.succeeded true)))] }

private def submit : Turn :=
  { turn 50 completedAt with
    ptyReads := [notificationShown]
    outerReads := [[13]]
    replies := [reply 3 (.ptyWrite manual) (.write (.accepted 1))] }

private def clear : Turn := { turn 100 completedAt with ptyReads := [emptyFrame] }

def beforeCrash : List Turn := [openAttempt, failAccount, submit, clear]

def shutdownTurn : Turn :=
  { turn 300 retiredAt with owner := .lost, priorOwner := .absent, shutdown := true }

def takeoverBeforeCrash : List Turn := [openAttempt]

private def handoff : Turn :=
  { turn 50 retiredAt with owner := .verified newOwner, priorOwner := .absent, reopen := some replacement }

def unverifiedHandoff : Turn := { handoff with priorOwner := .unknown }

private def serviceReplacement : Turn :=
  { turn 100 retiredAt with
    owner := .verified newOwner
    ptyReads := [emptyFrame]
    paneLocked := true
    drainedAt := some emptyFrame.length
    drainAcquiredAt := some 100
    drain := some (DrainInput.quiescent 100) }

def takeoverTurns : List Turn := [handoff, serviceReplacement]

private def succeeded (result : Except String α) (valid : result.isOk = true) :
    { value : α // result = .ok value } :=
  match result with
  | .ok value => ⟨value, rfl⟩
  | .error _ => Bool.noConfusion valid

private def initialState : { state : State // create scenario = .ok state } :=
  succeeded (create scenario) (by decide)

private def execute (start : State) (turns : List Turn) :
    Except String { result : State × List Effect // Trace start turns result.2 result.1 } :=
  match checked : run start turns with
  | .ok result => .ok ⟨result, checked⟩
  | .error cause => .error cause

private def firstRecord : WriteRecord := ⟨⟨1, 1⟩, firstWrite, firstAccepted⟩
private def submitRecord : WriteRecord := ⟨⟨1, 3⟩, manual, .accepted 1⟩
def unknownRecord : WriteRecord := ⟨⟨1, 1⟩, firstWrite, .possibleIO⟩

def takeoverEffects : List Effect := [
  .forwardedOutput emptyFrame,
  .request ⟨1, 0⟩ (.reserve owner initialReservation),
  .request ⟨1, 1⟩ (.ptyWrite firstWrite)]

def crashEffects : List Effect := takeoverEffects ++ [
  .request ⟨1, 2⟩ (.account lastAccount 0),
  .forwardedOutput notificationShown, .request ⟨1, 3⟩ (.ptyWrite manual),
  .forwardedOutput emptyFrame]

def takeoverResumedEffects : List Effect := [.forwardedOutput emptyFrame]

def retirementOutcome (pending retired : State) : Prop :=
  pending.queued = [pendingRow] ∧ pending.pending = some lastAccount ∧
  pending.occupied.any (fun editor => editor.target == ⟨key, 1⟩ &&
    editor.submittedAt.isSome && editor.savedClear) = true ∧
  pending.writes = [firstRecord, submitRecord] ∧
  countAttempts (· == firstWrite.target) pending.writes = 1 ∧
  retired.queued = [retiredRow attemptedAt] ∧ retired.pending = none ∧
  retired.status = .completed 1 ∧ retired.writes = pending.writes

def takeoverOutcome (before after : State) : Prop :=
  before.queued = [pendingRow] ∧ before.awaiting = [(⟨1, 1⟩, .ptyWrite firstWrite)] ∧
  before.writes = [] ∧ after.queued = [retiredRow reservedAt] ∧ after.awaiting = [] ∧
  after.scenario = replacement ∧ after.status = .running ∧ after.occupied = none ∧
  after.writes = [unknownRecord] ∧ countAttempts (· == firstWrite.target) after.writes = 1

private instance (pending retired : State) : Decidable (retirementOutcome pending retired) := by
  unfold retirementOutcome
  infer_instance

private instance (before after : State) : Decidable (takeoverOutcome before after) := by
  unfold takeoverOutcome
  infer_instance

private structure RetirementCertificate where
  pending : State
  retired : State
  before : Reachable beforeCrash crashEffects pending
  after : Reachable (beforeCrash ++ [shutdownTurn]) (crashEffects ++ [.exit 1]) retired
  outcome : retirementOutcome pending retired

private def retirementCertificate : Except String RetirementCertificate := do
  let waiting ← execute initialState.val beforeCrash
  let crashed ← execute waiting.val.1 [shutdownTurn]
  let start : Reachable [] [] initialState.val := .initial initialState.property
  let entered := start.extend_trace waiting.property
  let suffix := entered.extend_trace crashed.property
  if beforeEffects : waiting.val.2 = crashEffects then
    if afterEffects : crashed.val.2 = [.exit 1] then
      if facts : retirementOutcome waiting.val.1 crashed.val.1 then
        let before : Reachable beforeCrash crashEffects waiting.val.1 := by
          simpa only [List.nil_append, beforeEffects] using entered
        let after : Reachable (beforeCrash ++ [shutdownTurn])
            (crashEffects ++ [.exit 1]) crashed.val.1 := by
          simpa only [List.nil_append, beforeEffects, afterEffects] using suffix
        return ⟨waiting.val.1, crashed.val.1, before, after, facts⟩
      else throw "notification pending or retired state differs"
    else throw "notification shutdown effects differ"
  else throw "notification request history differs"

private structure TakeoverCertificate where
  before : State
  after : State
  original : Reachable takeoverBeforeCrash takeoverEffects before
  resumed : Reachable (takeoverBeforeCrash ++ takeoverTurns) (takeoverEffects ++ takeoverResumedEffects) after
  denied : admissible before unverifiedHandoff = false
  outcome : takeoverOutcome before after

private def takeoverCertificate : Except String TakeoverCertificate := do
  let waiting ← execute initialState.val takeoverBeforeCrash
  let resumed ← execute waiting.val.1 takeoverTurns
  let start : Reachable [] [] initialState.val := .initial initialState.property
  let entered := start.extend_trace waiting.property
  let suffix := entered.extend_trace resumed.property
  if beforeEffects : waiting.val.2 = takeoverEffects then
    if afterEffects : resumed.val.2 = takeoverResumedEffects then
      if denied : admissible waiting.val.1 unverifiedHandoff = false then
        if facts : takeoverOutcome waiting.val.1 resumed.val.1 then
          let original : Reachable takeoverBeforeCrash takeoverEffects waiting.val.1 := by
            simpa only [List.nil_append, beforeEffects] using entered
          let resumedProof : Reachable (takeoverBeforeCrash ++ takeoverTurns)
              (takeoverEffects ++ takeoverResumedEffects) resumed.val.1 := by
            simpa only [List.nil_append, beforeEffects, afterEffects] using suffix
          return ⟨waiting.val.1, resumed.val.1, original, resumedProof, denied, facts⟩
        else throw "takeover state differs"
      else throw "takeover without verified prior-owner termination was admitted"
    else throw "replacement runner effects differ"
  else throw "original runner request history differs"

def checkRetirement : Except String Unit := retirementCertificate.map fun _ => ()
def checkTakeover : Except String Unit := takeoverCertificate.map fun _ => ()

private theorem checkedCertificate (result : Except String α)
    (checked : result.map (fun _ => ()) = .ok ()) : result.isOk = true := by
  cases result with
  | error cause => cases checked
  | ok value => rfl

theorem notification_crash_retirement (checked : checkRetirement = .ok ()) :
    ∃ pending retired,
      Reachable beforeCrash crashEffects pending ∧
      Reachable (beforeCrash ++ [shutdownTurn]) (crashEffects ++ [.exit 1]) retired ∧
      retirementOutcome pending retired :=
  let proof := (succeeded retirementCertificate (checkedCertificate retirementCertificate checked)).val
  ⟨proof.pending, proof.retired, proof.before, proof.after, proof.outcome⟩

theorem takeover_reserved_attempt (checked : checkTakeover = .ok ()) :
    ∃ before after,
      Reachable takeoverBeforeCrash takeoverEffects before ∧
      Reachable (takeoverBeforeCrash ++ takeoverTurns) (takeoverEffects ++ takeoverResumedEffects) after ∧
      admissible before unverifiedHandoff = false ∧ takeoverOutcome before after :=
  let proof := (succeeded takeoverCertificate (checkedCertificate takeoverCertificate checked)).val
  ⟨proof.before, proof.after, proof.original, proof.resumed, proof.denied, proof.outcome⟩

attribute [spec_entry] checkRetirement checkTakeover notification_crash_retirement takeover_reserved_attempt

#print axioms notification_crash_retirement
#print axioms takeover_reserved_attempt

end Runner.Crash

attribute [guide_entry] Runner.Crash.notification_crash_retirement
  Runner.Crash.takeover_reserved_attempt
