import Spec.Runner.Crash

namespace Runner.NotificationTrace

private def owner := Crash.scenario.owner
private def completedAt := Crash.lastAccount.completedAt
def retryAt := "2026-02-03T01:02:13+00:00"
def follower : Storage.MessageRow :=
  { Crash.message with id := 2, createdAt := completedAt, statusTimestamp := completedAt, text := "later" }

private def reply (index : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, index⟩, request, response⟩

private def opening : Turn :=
  { Crash.openAttempt with
    inserts := [Crash.message, follower]
    replies := [
      reply 0 (.reserve owner Crash.initialReservation) (.storage .committed),
      reply 1 (.ptyWrite Crash.firstWrite) (.write (.accepted Crash.firstWrite.bytes.length)),
      reply 2 (.account Crash.lastAccount 0) (.accounting (.failure .commit .busy false (.succeeded true)))] }

private def repaint (now readBefore : Nat) (frame : List UInt8) : Turn :=
  { now, owner := .verified owner, wallStamp := retryAt, ptyReads := [frame]
    paneLocked := true, drainedAt := some (readBefore + frame.length),
    drainAcquiredAt := some now, drain := some (DrainInput.quiescent now) }

private def pendingDraft : Turn := repaint 50 Crash.emptyFrame.length Crash.notificationShown

private def retry : Turn :=
  { now := 250, owner := .verified owner, wallStamp := retryAt
    replies := [reply 3 (.account Crash.lastAccount 0) (.accounting (.committed true))] }

def enterWrite : WriteRequest :=
  ⟨Crash.firstWrite.target, .submit, Crash.firstWrite.attempt, 0, [13]⟩

private def submit : Turn :=
  { repaint 300 (Crash.emptyFrame.length + Crash.notificationShown.length) Crash.notificationShown with
    replies := [reply 4 (.ptyWrite enterWrite) (.write (.accepted 1))] }

private def retained : Turn :=
  repaint 350 (Crash.emptyFrame.length + 2 * Crash.notificationShown.length) Crash.notificationShown

private def followerReservation : Queue.Reservation := ⟨follower.recipient, follower.id, retryAt⟩

def followerWrite : WriteRequest :=
  ⟨.message ⟨Crash.key, follower.id⟩, .literal, 6, 0,
    "\x1b[200~[cafleet #2 from #3] resume your work if something was running | fetch\x1b[201~".toUTF8.data.toList⟩

private def clearance : Turn :=
  { repaint 400 (Crash.emptyFrame.length + 3 * Crash.notificationShown.length) Crash.emptyFrame with
    headAssociation := some (.ordinary owner.database follower.id)
    preReserveAssociation := some (.ordinary owner.database follower.id)
    replies := [reply 5 (.reserve owner followerReservation) (.storage .committed),
      reply 6 (.ptyWrite followerWrite) .outstanding] }

private def accountRequest := Request.account Crash.lastAccount 0

private def pendingEffects : List Effect := Crash.takeoverEffects ++
  [.request ⟨1, 2⟩ accountRequest, .forwardedOutput Crash.notificationShown]

private def commitEffects : List Effect := [.request ⟨1, 3⟩ accountRequest]

private def submitEffects : List Effect :=
  [.forwardedOutput Crash.notificationShown, .request ⟨1, 4⟩ (.ptyWrite enterWrite),
    .forwardedOutput Crash.notificationShown]

private def clearEffects : List Effect := [.forwardedOutput Crash.emptyFrame,
  .request ⟨1, 5⟩ (.reserve owner followerReservation), .request ⟨1, 6⟩ (.ptyWrite followerWrite)]

def pendingTurns := [opening, pendingDraft]
def commitTurns := pendingTurns ++ [retry]
def submitTurns := commitTurns ++ [submit, retained]
def clearTurns := submitTurns ++ [clearance]

private def occupiedByHead (state : State) (submitted : Bool) : Bool :=
  state.occupied.any fun slot =>
    WriteTarget.message slot.target == Crash.firstWrite.target && slot.submittedAt.isSome == submitted

private def stagedDraftMatches (state : State) : Bool :=
  state.enter.any fun authority => authority.compare state (inspectEditor state) == .complete

private def sentRow : Storage.MessageRow :=
  { Crash.message with status := "sent", statusTimestamp := completedAt }

private def literalRecord : WriteRecord :=
  ⟨⟨1, 1⟩, Crash.firstWrite, .accepted Crash.firstWrite.bytes.length⟩

private def enterRecord : WriteRecord := ⟨⟨1, 4⟩, enterWrite, .accepted 1⟩

private def outcomes (pending accounted submitted cleared : State) : Prop :=
  pending.queued =
    [{ Crash.message with previewReservedAt := some Crash.initialReservation.reservedAt }, follower] ∧
  pending.pending = some Crash.lastAccount ∧ occupiedByHead pending false = true ∧
  stagedDraftMatches pending = true ∧ pending.writes = [literalRecord] ∧
  accounted.queued = [sentRow, follower] ∧ accounted.pending = none ∧
  occupiedByHead accounted false = true ∧ stagedDraftMatches accounted = true ∧
  accounted.writes = pending.writes ∧
  submitted.queued = accounted.queued ∧ occupiedByHead submitted true = true ∧
  submitted.writes = [literalRecord, enterRecord] ∧
  cleared.queued = [sentRow, { follower with previewReservedAt := some retryAt }] ∧
  cleared.occupied = none ∧ cleared.writes = submitted.writes ∧
  cleared.awaiting = [(⟨1, 6⟩, .ptyWrite followerWrite)]

private instance (pending accounted submitted cleared : State) :
    Decidable (outcomes pending accounted submitted cleared) := by
  unfold outcomes
  infer_instance

def Accepted : Prop :=
  ∃ pending accounted submitted cleared,
    Reachable pendingTurns pendingEffects pending ∧
    Reachable commitTurns (pendingEffects ++ commitEffects) accounted ∧
    Reachable submitTurns ((pendingEffects ++ commitEffects) ++ submitEffects) submitted ∧
    Reachable clearTurns (((pendingEffects ++ commitEffects) ++ submitEffects) ++ clearEffects) cleared ∧
    outcomes pending accounted submitted cleared

private def advance (label : String) (prior : Reachable turns effects state)
    (following : List Turn) (expected : List Effect) :
    Except String { next : State // Reachable (turns ++ following) (effects ++ expected) next } :=
  match result : run state following with
  | .error cause => .error s!"{label}: {cause}"
  | .ok (next, emitted) =>
    if same : emitted = expected then
      .ok ⟨next, prior.extend_trace (by simpa only [Trace, same] using result)⟩
    else .error s!"{label}: effects differ from the required trace"

private def certificate : Except String (PLift Accepted) := do
  match created : create Crash.scenario with
  | .error cause => throw cause
  | .ok start =>
    let reached : Reachable [] [] start := .initial created
    let pending ← advance "pending draft" reached pendingTurns pendingEffects
    let accounted ← advance "accounting retry" pending.property [retry] commitEffects
    let submitted ← advance "automatic submission" accounted.property [submit, retained] submitEffects
    let cleared ← advance "fresh clearance" submitted.property [clearance] clearEffects
    if accepted : outcomes pending.val accounted.val submitted.val cleared.val then
      return ⟨⟨pending.val, accounted.val, submitted.val, cleared.val,
        pending.property, accounted.property, submitted.property, cleared.property, accepted⟩⟩
    else throw "notification trace state differs at an accounting or editor boundary"

def check : Except String Unit := certificate.map fun _ => ()

theorem accounting_before_submission (checked : check = .ok ()) : Accepted := by
  unfold check at checked
  cases result : certificate with
  | error cause => simp [result, Except.map] at checked
  | ok value => exact value.down

attribute [spec_entry] Accepted check accounting_before_submission

end Runner.NotificationTrace

attribute [guide_entry] Runner.NotificationTrace.accounting_before_submission
