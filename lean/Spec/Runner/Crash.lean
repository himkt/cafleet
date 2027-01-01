import Spec.Runner

namespace Runner.Crash

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨3, "birth"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "old"⟩

def scenario : Scenario := ⟨.member, .codex, owner, 2, 1, 8, 80⟩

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
  "[cafleet #1 from #3] resume your work if something was running | body: hi"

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

def crashEffects : List Effect := [
  .forwardedOutput emptyFrame,
  .request ⟨1, 0⟩ (.reserve owner initialReservation),
  .request ⟨1, 1⟩ (.ptyWrite firstWrite),
  .request ⟨1, 2⟩ (.account lastAccount 0),
  .forwardedOutput notificationShown, .request ⟨1, 3⟩ (.ptyWrite manual),
  .forwardedOutput emptyFrame]

end Runner.Crash
