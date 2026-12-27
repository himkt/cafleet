import Spec.Runner

namespace Runner.Crash

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨3, "birth"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "old"⟩

private def newOwner : Lifecycle.Ownership :=
  { owner with epoch := 5, process := ⟨4, "replacement"⟩, nonce := "new" }

def scenario : Scenario := ⟨.member, .codex, owner, 2, 1, 5, 40⟩
def replacement : Scenario := { scenario with owner := newOwner, invocation := 2 }

private def createdAt := "2026-02-03T01:02:05+00:00"
private def reservedAt := "2026-02-03T01:02:10+00:00"
private def firstCompletion := "2026-02-03T01:02:12+00:00"
private def secondCompletion := "2026-02-03T01:02:15+00:00"
private def retiredAt := "2026-02-03T01:02:16+00:00"

def message : Storage.MessageRow := {
  id := 1, sender := 3, recipient := 2, createdAt, status := "queued", statusTimestamp := createdAt
  text := "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }

def initialReservation : Queue.Reservation := ⟨2, 1, 2, 0, reservedAt⟩
def finalReservation : Queue.Reservation := ⟨2, 1, 2, 1, reservedAt⟩
def firstAccount : Accounting := ⟨owner, initialReservation, firstCompletion⟩
def lastAccount : Accounting := ⟨owner, finalReservation, secondCompletion⟩

private def firstLiteral :=
  "[cafleet #1 from #3] resume your work if something was running | part: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa [1/2]"
private def secondLiteral :=
  "[cafleet #1 from #3] resume your work if something was running | part: aaaaaaa [2/2]"

private def frame (text : String) (caret : Nat) : List UInt8 :=
  s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[3;1H\x1b[1m›\x1b[0m {text}\r\n\r\n  GPT-6\x1b[3;{caret + 3}H".toUTF8.data.toList

private def emptyFrame := frame "\x1b[2mAsk Codex\x1b[0m" 0
private def notificationShown := frame "[cafleet #1 from #3]" 19

def key : RecipientKey := ⟨owner.database, 2⟩
private def bytes (literal : String) : List UInt8 :=
  ("\x1b[200~" ++ literal ++ "\x1b[201~").toUTF8.data.toList

def firstWrite : WriteRequest := ⟨.message ⟨key, 1, 1⟩, .literal, 1, 0, bytes firstLiteral⟩
def secondWrite : WriteRequest := ⟨.message ⟨key, 1, 2⟩, .literal, 4, 0, bytes secondLiteral⟩
private def manual (attempt : Nat) : WriteRequest := ⟨.human, .forward, attempt, 0, [13]⟩

private def pendingRow (written : Int) : Storage.MessageRow :=
  { message with previewTotal := 2, previewWritten := written, previewReservedAt := some reservedAt }

def retiredRow (stamp : String) : Storage.MessageRow :=
  { message with status := "uncertain", statusTimestamp := stamp }

private def turn (now : Nat) (stamp : String) : Turn := { now, owner := .verified owner, wallStamp := stamp }
private def reply (occurrence : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, occurrence⟩, request, response⟩

private def setupMultipart : Turn :=
  { turn 0 reservedAt with
    ptyReads := [emptyFrame]
    inserts := [message]
    headAssociation := some (.ordinary owner.database message.id)
    paneLocked := true
    drainedAt := some emptyFrame.length
    drainAcquiredAt := some 0
    drain := some (DrainInput.quiescent 0)
    replies := [reply 0 (.reserve owner initialReservation) (.storage .committed),
      reply 1 (.ptyWrite firstWrite) .outstanding] }
private def firstAccepted := WriteResult.accepted firstWrite.bytes.length
private def secondAccepted := WriteResult.accepted secondWrite.bytes.length

private def accountFirst : Turn :=
  { turn 10 firstCompletion with replies := [reply 1 (.ptyWrite firstWrite) (.write firstAccepted),
    reply 2 (.account firstAccount 0) (.accounting (.committed true))] }

private def submitFirst : Turn :=
  { turn 50 firstCompletion with
    ptyReads := [notificationShown]
    outerReads := [[13]]
    replies := [reply 3 (.ptyWrite (manual 3)) (.write (.accepted 1))] }

private def clearFirst : Turn :=
  { turn 100 secondCompletion with
    ptyReads := [emptyFrame]
    paneLocked := true
    drainedAt := some (emptyFrame.length + notificationShown.length + emptyFrame.length)
    drainAcquiredAt := some 100
    drain := some (DrainInput.quiescent 100)
    replies := [reply 4 (.ptyWrite secondWrite) (.write secondAccepted),
      reply 5 (.account lastAccount 0) (.accounting (.failure .commit .busy false (.succeeded true)))] }

private def submitSecond : Turn :=
  { turn 150 secondCompletion with
    ptyReads := [notificationShown]
    outerReads := [[13]]
    replies := [reply 6 (.ptyWrite (manual 6)) (.write (.accepted 1))] }

private def clearSecond : Turn := { turn 200 secondCompletion with ptyReads := [emptyFrame] }

private def retryAccounting : Turn :=
  { turn 250 secondCompletion with replies :=
    [reply 7 (.account lastAccount 0) (.accounting (.failure .begin .busy true .notAttempted))] }

def multipartBeforeCrash : List Turn :=
  [setupMultipart, accountFirst, submitFirst, clearFirst, submitSecond, clearSecond, retryAccounting]

def shutdownTurn : Turn :=
  { turn 300 retiredAt with owner := .lost, priorOwner := .absent, shutdown := true }

def takeoverBeforeCrash : List Turn := [setupMultipart]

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
private def secondRecord : WriteRecord := ⟨⟨1, 4⟩, secondWrite, secondAccepted⟩
private def firstSubmitRecord : WriteRecord := ⟨⟨1, 3⟩, manual 3, .accepted 1⟩
private def secondSubmitRecord : WriteRecord := ⟨⟨1, 6⟩, manual 6, .accepted 1⟩
def unknownRecord : WriteRecord := ⟨⟨1, 1⟩, firstWrite, .possibleIO⟩

private def matchingPart (index : Nat) (target : WriteTarget) : Bool :=
  target == .message ⟨key, 1, index⟩

def multipartEffects : List Effect := [
  .forwardedOutput emptyFrame,
  .request ⟨1, 0⟩ (.reserve owner initialReservation), .request ⟨1, 1⟩ (.ptyWrite firstWrite),
  .request ⟨1, 2⟩ (.account firstAccount 0),
  .forwardedOutput notificationShown, .request ⟨1, 3⟩ (.ptyWrite (manual 3)),
  .forwardedOutput emptyFrame, .request ⟨1, 4⟩ (.ptyWrite secondWrite),
  .request ⟨1, 5⟩ (.account lastAccount 0),
  .forwardedOutput notificationShown, .request ⟨1, 6⟩ (.ptyWrite (manual 6)),
  .forwardedOutput emptyFrame, .request ⟨1, 7⟩ (.account lastAccount 0)]

def takeoverEffects : List Effect := [
  .forwardedOutput emptyFrame,
  .request ⟨1, 0⟩ (.reserve owner initialReservation),
  .request ⟨1, 1⟩ (.ptyWrite firstWrite)]

def takeoverResumedEffects : List Effect := [.forwardedOutput emptyFrame]

def multipartOutcome (pending retired : State) : Prop :=
  pending.queued = [pendingRow 1] ∧ pending.pending = some lastAccount ∧
  pending.occupied.any (fun editor => editor.part == ⟨key, 1, 2⟩ &&
    editor.submittedAt.isSome && editor.savedClear) = true ∧
  pending.messages.any (fun step =>
    step.action == .account firstAccount (.accounting (.committed true))) = true ∧
  pending.writes = [firstRecord, firstSubmitRecord, secondRecord, secondSubmitRecord] ∧
  countAttempts (matchingPart 1) pending.writes = 1 ∧ countAttempts (matchingPart 2) pending.writes = 1 ∧
  retired.queued = [retiredRow secondCompletion] ∧ retired.pending = none ∧
  retired.status = .completed 1 ∧ retired.writes = pending.writes ∧
  Queue.rank [message.createdAt] 5 message.createdAt = 5

def takeoverOutcome (before after : State) : Prop :=
  before.queued = [pendingRow 0] ∧ before.awaiting = [(⟨1, 1⟩, .ptyWrite firstWrite)] ∧
  before.writes = [] ∧ after.queued = [retiredRow reservedAt] ∧ after.awaiting = [] ∧
  after.scenario = replacement ∧ after.status = .running ∧ after.occupied = none ∧
  after.writes = [unknownRecord] ∧ countAttempts (matchingPart 1) after.writes = 1 ∧
  countAttempts (matchingPart 2) after.writes = 0

private instance (pending retired : State) : Decidable (multipartOutcome pending retired) := by
  unfold multipartOutcome
  infer_instance

private instance (before after : State) : Decidable (takeoverOutcome before after) := by
  unfold takeoverOutcome
  infer_instance

private structure MultipartCertificate where
  pending : State
  retired : State
  before : Reachable multipartBeforeCrash multipartEffects pending
  after : Reachable (multipartBeforeCrash ++ [shutdownTurn]) (multipartEffects ++ [.exit 1]) retired
  outcome : multipartOutcome pending retired

private def multipartCertificate : Except String MultipartCertificate := do
  let multipart ← execute initialState.val multipartBeforeCrash
  let crashed ← execute multipart.val.1 [shutdownTurn]
  let start : Reachable [] [] initialState.val := .initial initialState.property
  let entered := start.extend_trace multipart.property
  let suffix := entered.extend_trace crashed.property
  if beforeEffects : multipart.val.2 = multipartEffects then
    if afterEffects : crashed.val.2 = [.exit 1] then
      if facts : multipartOutcome multipart.val.1 crashed.val.1 then
        let before : Reachable multipartBeforeCrash multipartEffects multipart.val.1 := by
          simpa only [List.nil_append, beforeEffects] using entered
        let after : Reachable (multipartBeforeCrash ++ [shutdownTurn])
            (multipartEffects ++ [.exit 1]) crashed.val.1 := by
          simpa only [List.nil_append, beforeEffects, afterEffects] using suffix
        return ⟨multipart.val.1, crashed.val.1, before, after, facts⟩
      else throw "multipart pending or retired state differs"
    else throw "multipart shutdown effects differ"
  else throw "multipart request history differs"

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

def checkMultipart : Except String Unit := multipartCertificate.map fun _ => ()
def checkTakeover : Except String Unit := takeoverCertificate.map fun _ => ()

private theorem checkedCertificate (result : Except String α)
    (checked : result.map (fun _ => ()) = .ok ()) : result.isOk = true := by
  cases result with
  | error cause => cases checked
  | ok value => rfl

theorem multipart_crash_retirement (checked : checkMultipart = .ok ()) :
    ∃ pending retired,
      Reachable multipartBeforeCrash multipartEffects pending ∧
      Reachable (multipartBeforeCrash ++ [shutdownTurn]) (multipartEffects ++ [.exit 1]) retired ∧
      multipartOutcome pending retired :=
  let proof := (succeeded multipartCertificate (checkedCertificate multipartCertificate checked)).val
  ⟨proof.pending, proof.retired, proof.before, proof.after, proof.outcome⟩

theorem takeover_zero_recorded_parts (checked : checkTakeover = .ok ()) :
    ∃ before after,
      Reachable takeoverBeforeCrash takeoverEffects before ∧
      Reachable (takeoverBeforeCrash ++ takeoverTurns) (takeoverEffects ++ takeoverResumedEffects) after ∧
      admissible before unverifiedHandoff = false ∧ takeoverOutcome before after :=
  let proof := (succeeded takeoverCertificate (checkedCertificate takeoverCertificate checked)).val
  ⟨proof.before, proof.after, proof.original, proof.resumed, proof.denied, proof.outcome⟩

attribute [spec_entry] checkMultipart checkTakeover multipart_crash_retirement takeover_zero_recorded_parts

#print axioms multipart_crash_retirement
#print axioms takeover_zero_recorded_parts

end Runner.Crash

attribute [guide_entry] Runner.Crash.multipart_crash_retirement
  Runner.Crash.takeover_zero_recorded_parts
