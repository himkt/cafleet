import Spec.Runner.Deferred
import Spec.Runner.Submission
import Spec.Cli.Control

open Runner
open Runner.DeferredWitness

private def succeed (label : String) (result : Except String α) : IO α :=
  match result with
  | .ok value => pure value
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

private def require (label : String) (condition : Bool) : IO Unit :=
  unless condition do throw <| IO.userError label

private def expect [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit :=
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def rows (state : State) : List Input.Row :=
  state.input.receipts.map (·.row)

private def headFenced (state : State) : Bool :=
  state.housekeeping.fenced || (state.input.entries.head?.any fun entry =>
    match entry.current.live with | .fenced => true | _ => false)

private def requests (effects : List Effect) : List Request :=
  effects.filterMap fun
    | .request _ request => some request
    | _ => none

private def writes (effects : List Effect) : List (List UInt8) :=
  (requests effects).filterMap fun
    | .ptyWrite write => some write.bytes
    | _ => none

private def publications (effects : List Effect) : List Effect :=
  effects.filter fun
    | .inputResult .. => true
    | _ => false

private def controlResults (effects : List Effect) : List (OperationKey × ReceiptControlResult) :=
  effects.filterMap fun
    | .receiptControlResult key result => some (key, result)
    | _ => none

private def diagnostics (effects : List Effect) : List String :=
  effects.filterMap fun
    | .diagnostic reason => some reason
    | _ => none

private def evaluate (label : String) (state : State) (turn : Turn) : IO (State × List Effect) :=
  match Runner.evaluate state turn with
  | .ok value => pure value
  | .error cause =>
    let effects := (Runner.service state turn).2
    throw <| IO.userError s!"{label} at {turn.now} ms: {cause}; emitted {repr (requests effects)}; diagnostics {repr (diagnostics effects)}"

private def prefixState (label : String) (branch : Branch) (length : Nat) : IO State := do
  (branch.turns.take length).foldlM (fun state turn => (·.1) <$> evaluate label state turn) initial

private def queuedFixture (branch : Branch) : Branch :=
  let turnWithMetadata (turn : Turn) : Turn := { turn with replies := turn.replies.map fun reply =>
    let request := match reply.request with
      | .receipt (.insert identity .deferred _) =>
        let reason := if identity.key == "prompt:head" then "composer_geometry_unavailable" else "earlier_input"
        .receipt (.insert identity .deferred { deferred := some (turn.wallStamp, reason) })
      | .receipt (.deferred identity .beginAttempt _ wait) =>
        let metadata : ReceiptMetadata := {
          method := some .profile
          deferred := some (turn.wallStamp, "composer_geometry_unavailable") }
        .receipt (.deferred identity .beginAttempt metadata wait)
      | other => other
    { reply with request } }
  { branch with turns := branch.turns.map turnWithMetadata }

private def withResponse (turn : Turn) (response : Response) : Turn :=
  { turn with replies := turn.replies.map fun reply => { reply with response } }

private def rejected (label : String) (state : State) (turn : Turn) : IO Unit :=
  match Runner.evaluate state turn with
  | .error cause => expect label cause "inadmissible runner turn"
  | .ok (_, effects) => throw <| IO.userError s!"{label}: runner accepted {repr effects}"

private def fixtureItem (items : List α) (index : Nat) : IO α :=
  match items[index]? with
  | some item => pure item
  | none => throw <| IO.userError s!"review fixture is missing item {index}"

private def fallbackMetadata : ReceiptMetadata :=
  { method := some .fallback, reason := some "submission_plan_unavailable" }

private def checkFallbackBudget : IO Unit := do
  let opening ← prefixState "fallback opening frame" fallbackExec 1
  let intake ← fixtureItem fallbackExec.turns 1
  let submission ← fixtureItem intake.submissions 0
  let reply ← fixtureItem intake.replies 0
  let .receipt (.insert identity ..) := reply.request
    | throw <| IO.userError "fallback fixture requires an insertion"
  for (label, remaining, queued) in [("below fallback margin", 1749, true), ("exact fallback margin", 1750, false)] do
    let observation : Delivery.Observation :=
      ⟨.codex, Terminal.snapshot opening.terminal, .clear, true, false, remaining⟩
    let selected ← succeed label (Delivery.select ⟨some "0.177.3", none, false⟩ observation .exec "true")
    if queued then
      expect label selected (.queued "delivery_budget_exhausted")
    else
      let .ready program := selected
        | throw <| IO.userError s!"{label}: exact margin did not select fallback: {repr selected}"
      expect label (program.stages.head?.map (·.bytes)) (some [27])
    let path := if queued then Input.Path.deferred else .immediate
    let metadata := if queued then
        { deferred := some (intake.wallStamp, "delivery_budget_exhausted") }
      else fallbackMetadata
    let attempted := { intake with
      submissions := [{ submission with expires := intake.now + remaining }]
      replies := [{ reply with request := .receipt (.insert identity path metadata) }] }
    let (next, emitted) ← succeed label (Runner.evaluate opening attempted)
    expect label (rows next) [if queued then .ready else .inProgress]
    expect label (writes emitted) []
    expect label (next.input.receipts.map (·.metadata)) [metadata]
    if !queued then
      let escape ← fixtureItem fallbackExec.turns 2
      let sameTick := { escape with
        now := intake.now
        drainAcquiredAt := some intake.now
        drain := some (DrainInput.quiescent intake.now) }
      let (_, effects) ← succeed label (Runner.evaluate next sameTick)
      expect "exact fallback margin: Escape is the first PTY write" (writes effects) [[27]]
      let deferred : ReceiptMetadata := { deferred := some (escape.wallStamp, "delivery_budget_exhausted") }
      let reply ← fixtureItem escape.replies 0
      let delayed := { escape with
        replies := [⟨reply.id, .receipt (.record identity .ready deferred), .storage .committed⟩] }
      let (requeued, effects) ← succeed "fallback margin spent before Escape" (Runner.evaluate next delayed)
      let receipt ← fixtureItem requeued.input.receipts 0
      expect "delayed fallback clears the unused selection on the same receipt"
        (receipt.identity, receipt.row, receipt.metadata) (identity, .ready, deferred)
      expect "delayed fallback issues no Escape" (writes effects) []

private def checkReceiptMetadata : IO Unit := do
  let opening ← prefixState "receipt metadata: fallback opening" fallbackExec 1
  let intake ← fixtureItem fallbackExec.turns 1
  let insertReply ← fixtureItem intake.replies 0
  let .receipt (.insert identity path _) := insertReply.request
    | throw <| IO.userError "receipt metadata fixture requires insertion"
  let changed := { fallbackMetadata with reason := none }
  rejected "dropping the fallback insertion reason changes the correlated request" opening
    { intake with replies := [{ insertReply with request := .receipt (.insert identity path changed) }] }
  let (bound, _) ← succeed "receipt metadata: commit the fallback selection" (Runner.evaluate opening intake)
  expect "the in-progress row carries the selected method and reason"
    (bound.input.receipts.map fun entry => (entry.row, entry.metadata)) [(.inProgress, fallbackMetadata)]
  let prior ← prefixState "receipt metadata: fallback after Enter" fallbackExec 7
  let record ← fixtureItem fallbackExec.turns 7
  let recordReply ← fixtureItem record.replies 0
  rejected "dropping the fallback completion reason changes the correlated request" prior
    { record with replies := [{ recordReply with request := .receipt (.record identity .accepted changed) }] }
  let (accepted, effects) ← succeed "receipt metadata: confirmed fallback result" (Runner.evaluate prior record)
  let row ← fixtureItem accepted.input.receipts 0
  expect "the terminal row retains method, fallback reason and absent immediate deferral" (row.row, row.metadata)
    (.accepted, fallbackMetadata)
  expect "the result publishes the same durable selection" (publications effects)
    [.inputResult row.key .accepted none fallbackMetadata]

private def checkSupersedingMenu : IO Unit := do
  let branch := identityReuse .held
  let before ← prefixState "superseding menu: reserved profile" branch 3
  let row ← fixtureItem before.input.receipts 0
  let writeTurn ← fixtureItem branch.turns 3
  let menu ← fixtureItem fallbackBeforeEscape.turns 2
  let writeReply ← fixtureItem writeTurn.replies 0
  let metadata : ReceiptMetadata := { deferred := some (menu.wallStamp, "interaction_open") }
  let requeue := Request.receipt (.record row.identity .ready metadata)
  let turn := { writeTurn with
    ptyReads := menu.ptyReads
    drainedAt := menu.drainedAt
    replies := [⟨writeReply.id, requeue, .storage .committed⟩] }
  let (next, effects) ← evaluate "superseding menu" before turn
  expect "superseding menu: requeue the same receipt" (requests effects) [requeue]
  expect "superseding menu: ready row" (rows next) [.ready]
  expect "superseding menu: preserve receipt identity" (next.input.receipts.map (·.identity)) [row.identity]
  expect "superseding menu: same FIFO head" next.input.fifo [row.key]
  expect "superseding menu: no PTY bytes" (writes effects) []
  expect "superseding menu: clear unused selection and store deferral metadata"
    (next.input.receipts.map (·.metadata)) [metadata]
  expect "superseding menu: publish the ready receipt"
    (publications effects) [.inputResult row.key .ready (some "interaction_open") metadata]

private def checkBeginRereads : IO Unit := do
  let branch := queuedFixture (recoveredBegin true)
  let before ← prefixState "committed begin awaiting reread" branch 5
  let turn ← fixtureItem branch.turns 5
  let row ← fixtureItem before.input.receipts 0
  let conflicting := { row.identity with digest := "different-digest" }
  for (name, response, fenced) in [
      ("unavailable", Response.noResponse, false),
      ("absent", .receipt none, true),
      ("unexpected source", .receipt (some (row.identity, .ready)) row.metadata, true),
      ("conflicting identity", .receipt (some (conflicting, .inProgress)) row.metadata, true)] do
    let (next, effects) ← succeed s!"{name} committed-begin reread" (Runner.evaluate before (withResponse turn response))
    expect s!"{name} committed-begin reread: fencing" (headFenced next) fenced
    expect s!"{name} committed-begin reread: no literal" (writes effects) []
    expect s!"{name} committed-begin reread: preserve the durable branch" (rows next) [.inProgress, .ready]

private def expiredHeadRequest (entry : InputService.Entry) : Request :=
  .receipt (.deferred entry.identity (.settle .ready)
    { entry.metadata with method := none, reason := some "delivery_budget_exhausted" } 1000)

private def checkFinalizationFailure : IO Unit := do
  let before ← prefixState "expired FIFO head" (queuedFixture atDeadline) 4
  let attempt ← fixtureItem atDeadline.turns 4
  let after ← fixtureItem atDeadline.turns 5
  let entry ← fixtureItem before.input.entries 0
  let operation := expiredHeadRequest entry
  let failure := { attempt with replies := [⟨⟨before.requestChannel, before.occurrence⟩, operation, .storage .failed⟩] }
  let (next, effects) ← succeed "permanent finalization failure" (Runner.evaluate before failure)
  expect "failed finalization still issued the bounded transaction" (requests effects) [operation]
  expect "permanent finalization failure fences immediately" (headFenced next) true
  expect "permanent finalization failure preserves both durable receipts" next.input.receipts before.input.receipts
  let (_, effects) ← succeed "turn after permanent failure" (Runner.evaluate next { after with replies := [] })
  expect "permanent finalization failure issues no following reread" (requests effects) []

private def checkFinalizationRetry : IO Unit := do
  let before ← prefixState "expired FIFO head" (queuedFixture atDeadline) 4
  let attempt ← fixtureItem atDeadline.turns 4
  let entry ← fixtureItem before.input.entries 0
  let request := expiredHeadRequest entry
  for (label, failure) in [("contention", TransactionResult.contention), ("rolled-back finalization", .rolledBack)] do
    let (next, _) ← evaluate label before { attempt with
      replies := [⟨⟨before.requestChannel, before.occurrence⟩, request, .storage failure⟩] }
    expect s!"{label}: preserve the durable receipts" next.input.receipts before.input.receipts
    expect s!"{label}: leave the runner unfenced" (headFenced next) false
    let blocked : Turn := { attempt with
      now := attempt.now + 99, replies := [], drainedAt := none, drainAcquiredAt := none, drain := none }
    let (waiting, early) ← evaluate label next blocked
    expect s!"{label}: finalization cannot retry at 99 ms" (requests early) []
    let (_, due) ← evaluate label waiting { blocked with
      now := attempt.now + 100
      replies := [⟨⟨waiting.requestChannel, waiting.occurrence⟩, request, .storage .committed⟩] }
    expect s!"{label}: retry at 100 ms with one second despite the blocked drain" (requests due) [request]
    expect s!"{label}: finalization retry sends no PTY bytes" (writes due) []

private def checkLostRecord (label : String) (branch : Branch) (expected : Input.Row) : IO Unit := do
  let before ← prefixState label branch (branch.turns.length - 1)
  let last ← fixtureItem branch.turns (branch.turns.length - 1)
  let outgoing ← fixtureItem last.replies 0
  let .receipt (.record identity _ metadata _) := outgoing.request
    | throw <| IO.userError s!"{label}: fixture requires an actual record request"
  let original ← fixtureItem before.input.receipts 0
  for (committed, durable, durableMetadata) in [(true, expected, metadata), (false, .inProgress, original.metadata)] do
    let (next, effects) ← succeed label (Runner.evaluate before (withResponse last (.storage (.lostReply committed))))
    expect s!"{label}: keep the actual durable branch" next.input.receipts
      [{ original with row := durable, metadata := durableMetadata }]
    expect s!"{label}: a lost commit acknowledgment cannot publish" (publications effects) []
    let read := Request.receipt (.read identity 1000)
    let reread (state : State) (now : Nat) (response : Response) : Turn :=
      { now, owner := last.owner, wallStamp := last.wallStamp
        replies := [⟨⟨state.requestChannel, state.occurrence⟩, read, response⟩] }
    let (pending, unavailable) ← succeed label (Runner.evaluate next (reread next (last.now + 1) .noResponse))
    expect s!"{label}: unavailable reread remains pending" (publications unavailable, headFenced pending) ([], false)
    let (resolved, confirmed) ← succeed label (Runner.evaluate pending
      (reread pending (last.now + 2) (.receipt (some (identity, durable)) durableMetadata)))
    let reason := if expected == .uncertain then some "interaction_open" else none
    expect s!"{label}: confirm only the committed selected outcome" (publications confirmed)
      (if committed then [.inputResult original.key durable reason durableMetadata] else [])
    expect s!"{label}: reread leaves the durable row unchanged" (rows resolved) [durable]
    expect s!"{label}: reread issues no write" (writes confirmed) []
    let later : Turn := { now := last.now + 3, owner := last.owner, wallStamp := last.wallStamp }
    let (_, repeated) ← succeed label (Runner.evaluate resolved later)
    expect s!"{label}: publish the selected outcome at most once" (publications repeated) []
    if committed then
      for response in [Response.receipt none, .receipt (some (identity, .inProgress)) durableMetadata] do
        let (fenced, effects) ← succeed label (Runner.evaluate next (reread next (last.now + 1) response))
        expect s!"{label}: a missing or conflicting record fences" (headFenced fenced) true
        expect s!"{label}: a missing or conflicting record cannot publish" (publications effects) []

private def fatalDrain (now : Nat) (reason : String) : DrainInput :=
  let quiet := DrainInput.quiescent now
  let facts : List Drain.Fact := [
    ⟨.humanRead Drain.quota, now, now, .read .wouldBlock⟩,
    ⟨.childRead Drain.quota, now, now, .read (.failure reason)⟩]
  { quiet with rounds := [⟨now, facts, now⟩] }

private def checkFatalDrain : IO Unit := do
  let branch := identityReuse .held
  let before ← prefixState "fatal drain: written literal" branch 4
  let original ← fixtureItem branch.turns 3
  let entry ← fixtureItem before.input.entries 0
  require "fatal drain fixture begins after a positive literal write" (before.writes.any fun record =>
    match record.result with | .accepted count => count > 0 | _ => false)
  let reason := "native child read failed"
  let metadata := { entry.metadata with stopCause := some Events.StopCause.writeFailed }
  for (label, now, wait, result, durable, publish) in [
      ("confirmed before deadline", 4, entry.deadline - 4, TransactionResult.committed, Input.Row.uncertain, true),
      ("failed at deadline", entry.deadline, 1000, .failed, .inProgress, false),
      ("lost acknowledgment at deadline", entry.deadline, 1000, .lostReply true, .uncertain, false)] do
    let request := Request.receipt (.record entry.identity .uncertain metadata wait)
    let turn := { original with
      now, drainedAt := none, drainAcquiredAt := none, drain := some (fatalDrain now reason),
      replies := [⟨⟨before.requestChannel, before.occurrence⟩, request, .storage result⟩] }
    let (_, transportEffects) := Runner.drainTransport before turn
    expect label (diagnostics transportEffects) [reason]
    let (next, effects) ← succeed label (Runner.evaluate before turn)
    expect s!"{label}: preserve the primary error" ((diagnostics effects).contains reason) true
    expect s!"{label}: no PTY bytes" (writes effects) []
    expect s!"{label}: one bounded uncertain-record request" (requests effects) [request]
    expect s!"{label}: preserve exact partial progress"
      (next.input.entries.head?.bind fun stopped => match stopped.current.live with
        | .stopped (.positive count) => some count
        | _ => none) (some "\x1b[200~changed\x1b[201~".utf8ByteSize)
    expect s!"{label}: commit controls the durable row" (rows next) [durable]
    expect s!"{label}: publish only after confirmation" (publications effects)
      (if publish then [.inputResult entry.key .uncertain (some "write_failed") metadata] else [])
    if result == .failed then
      require s!"{label}: failed bookkeeping adds its storage diagnostic"
        ((diagnostics effects).any (·.startsWith "immediate input failure bookkeeping:"))
      let after := { turn with now := now + 1, drain := some (fatalDrain (now + 1) reason), replies := [] }
      let (_, later) ← succeed label (Runner.evaluate next after)
      expect s!"{label}: failed bookkeeping is attempted once" (requests later) []

private def checkIntake : IO Unit := do
  let first ← fixtureItem commonQueue.turns 0
  let second ← fixtureItem commonQueue.turns 1
  let duplicated := { first with submissions := first.submissions ++ second.submissions }
  rejected "two simultaneous submissions exceed intake capacity" initial duplicated
  let branch := identityReuse .held
  let active ← prefixState "existing immediate attempt" branch 3
  let submitted ← fixtureItem branch.turns 2
  let next ← fixtureItem branch.turns 3
  rejected "same-key submission cannot displace the active attempt" active
    { next with submissions := submitted.submissions }
  rejected "active same-key submission cannot hide a second request" active
    { next with submissions := submitted.submissions ++ second.submissions }

private def checkCliReconciliation : IO Unit := do
  let stamp := "2026-02-03T01:02:00+00:00"
  let updatedAt := "2026-02-03T01:02:01+00:00"
  let owner := Runner.DeferredWitness.scenario.owner
  let run : Events.Run := ⟨owner, 2, 1, 1, "codex", some "0.177.3", .running, none, none⟩
  let row : Events.InputRow :=
    ⟨⟨1, owner.runId, .uncertain, none, some .profile, none, some .writeFailed⟩,
      "prompt:head", "prompt", "original-digest", stamp, stamp, none⟩
  let settled := { row with
    receipt := { row.receipt with state := .settledNotSubmitted }
    updatedAt := updatedAt
    evidenceRef := some "reviewed native pane" }
  let pane : Storage.Pane := ⟨"@2", "cafleet-1-0", "%2"⟩
  let placement : Storage.Placement := ⟨2, "$1", "server", "tmux", "codex", stamp, 0, .right, some pane⟩
  let members : List Storage.MemberRow := [⟨1, 1, "director", "", stamp, "active"⟩,
    ⟨2, 1, "member", "", stamp, "active"⟩]
  let storage : Storage.Rows := {
    fleets := [{ id := 1, name := "review", createdAt := stamp, director := some 1 }]
    members
    placements := [⟨2, "$1", "server", "tmux", "codex", stamp, 0, "right",
      some pane.windowId, some pane.windowName, some pane.paneId⟩] }
  let lockIdentity : Multiplexer.Lock.FileIdentity := ⟨7, 8, true, false⟩
  let observed (time : Nat) (receipt : Events.InputRow) : Cli.Control.ReconciliationSnapshot :=
    ⟨time, owner.database, run, placement, receipt, 9, lockIdentity, lockIdentity, owner.lock⟩
  let evidence : Cli.Control.ReconciliationEvidence := {
    now := 10, deadline := 5010, paneLocks := [(11, .held 9)], afterLock := .ok (observed 12 row),
    ownerSync := .ok (13, owner), beforeQuery := .ok (observed 14 row), query := .ok (15, 1),
    beforeSettlement := .ok (observed 16 row), activeWriter := false, attemptLeasedOrAvailable := false,
    commit := .ok (), settledReply := .ok (17, 1), afterCommit := .ok (observed 18 settled),
    retire := .ok (19, 1), afterRetire := .ok (observed 20 settled) }
  let call (db : Storage.Rows) (facts : Cli.Control.ReconciliationEvidence) :=
    (Cli.Control.reconcileInput { reconcile := [(1, facts)] } row "not-submitted"
      "reviewed native pane" updatedAt).run.run { storage := db, runtime := [⟨run, [], [], [], [row]⟩] }
  let (finished, durable) := call storage evidence
  match finished with
  | .ok result => expect "live receipt reconciliation" result settled
  | .error failure => throw <| IO.userError s!"live receipt reconciliation: {failure.diagnostics}"
  expect "successful reconciliation persists the exact settlement" (durable.runtime.flatMap (·.inputs)) [settled]
  let deregistered := { storage with members := members.take 1, placements := [] }
  for (label, db, facts, reason) in [
      ("deregistered target", deregistered, evidence,
        "receipt reconciliation requires the member's live runner; the input stays uncertain"),
      ("different immutable digest", storage,
        { evidence with beforeQuery := .ok (observed 14 { row with payloadDigest := "different-digest" }) },
        "receipt immutable input identity changed"),
      ("occupied writer", storage, { evidence with activeWriter := true },
        "reconciliation requires no active input writer"),
      ("original deadline", storage, { evidence with beforeSettlement := .ok (observed 5010 row) },
        "operation exceeded its deadline")] do
    let (result, durable) := call db facts
    let .error failure := result | throw <| IO.userError s!"{label}: unexpected reconciliation"
    expect label (failure.exitCode, failure.diagnostics) (1, Formatting.applicationError reason)
    expect s!"{label}: preserve the original row" (durable.runtime.flatMap (·.inputs)) [row]
    if label == "deregistered target" then
      expect "deregistered target issues no lock or control requests" durable.effects.length 0

private def observedFrame (state : State) (turn : Turn) (now : Nat) (frame : List UInt8) : Turn :=
  let (terminal, _) := Terminal.feed state.terminal ⟨frame.toArray⟩
  { turn with
    now, ptyReads := [frame], replies := []
    drainedAt := some (Terminal.snapshot terminal).screenSeq
    drainAcquiredAt := some now
    drain := some (DrainInput.quiescent now) }

private def quietTurn (state : State) (now : Nat) (stamp : String) : Turn :=
  { now, owner := .verified state.scenario.owner, wallStamp := stamp, paneLocked := true,
    drainedAt := some (Terminal.snapshot state.terminal).screenSeq,
    drainAcquiredAt := some now, drain := some (DrainInput.quiescent now) }

private def respond (state : State) (turn : Turn) (request : Request) (response : Response) : Turn :=
  { turn with replies := [⟨⟨state.requestChannel, state.occurrence⟩, request, response⟩] }

private def checkDeferredFallbackMetadata : IO Unit := do
  let opening ← fixtureItem fallbackExec.turns 0
  let capability ← fixtureItem fallbackExec.turns 1
  let empty ← fixtureItem opening.ptyReads 0
  let ready ← prefixState "fallback deferred by an intervening interaction" fallbackBeforeEscape 3
  let receipt ← fixtureItem ready.input.receipts 0
  let stamp := opening.wallStamp
  let beginTurn := { observedFrame ready (quietTurn ready 3 stamp) 3 empty with
    nativeCapability := capability.nativeCapability }
  let (pending, _) ← evaluate "return to the editor after the menu" ready beginTurn
  let metadata := { fallbackMetadata with deferred := some (stamp, "interaction_open") }
  let turn := { quietTurn pending 4 stamp with nativeCapability := capability.nativeCapability }
  let request := Request.receipt (.deferred receipt.identity .beginAttempt metadata)
  rejected "deferred begin must conserve the original deferral pair" pending
    (respond pending turn (.receipt (.deferred receipt.identity .beginAttempt fallbackMetadata)) (.storage .committed))
  let (begun, effects) ← evaluate "commit the deferred fallback selection" pending
    (respond pending turn request (.storage .committed))
  expect "fallback begin retains its original deferral and records the selected method"
    begun.input.receipts [{ receipt with row := .inProgress, metadata }]
  expect "the begin transaction gives no immediate PTY bytes" (writes effects) []

private def checkRunnerReconciliation : IO Unit := do
  let opened ← fixtureItem fallbackExec.turns 0
  let empty ← fixtureItem opened.ptyReads 0
  let proposed ← fixtureItem fallbackExec.turns 1
  let original ← fixtureItem proposed.submissions 0
  let later ← fixtureItem commonQueue.turns 1
  let following ← fixtureItem later.submissions 0
  let insertion ← fixtureItem later.replies 0
  let .receipt (.insert identity ..) := insertion.request
    | throw <| IO.userError "queued follower fixture requires an insertion"
  let stamp := later.wallStamp
  let active ← prefixState "reconciliation with an active fallback writer" fallbackExec 3
  let live ← fixtureItem active.input.receipts 0
  let activeControl := ReceiptControl.reconcile live.key live.identity .inProgress .notSubmitted
    "reviewed native pane" 5003
  let tryActive := { quietTurn active 3 stamp with receiptControl := some activeControl }
  let (stillActive, effects) ← evaluate "writer exclusion at the live runner" active tryActive
  expect "an active writer excludes reconciliation without touching storage"
    (stillActive.input.receipts, requests effects) ([live], [])
  let busy := "reconciliation requires no active input writer"
  expect "the live runner reports its active writer via the control result"
    (controlResults effects, diagnostics effects) ([(live.key, .rejected busy)], [busy])
  let uncertain ← prefixState "reconciliation: stopped fallback" fallbackInterrupted fallbackInterrupted.turns.length
  let target ← fixtureItem uncertain.input.receipts 0
  let follower := { identity with createdAt := 600 }
  let followerKey : OperationKey := ⟨target.key.database, follower.run, follower.key⟩
  let queuedMetadata : ReceiptMetadata := { deferred := some (stamp, "earlier_input") }
  let queue := observedFrame uncertain (quietTurn uncertain 600 stamp) 600 empty
  let (queued, effects) ← evaluate "an unresolved receipt queues a follower" uncertain
    (respond uncertain { queue with submissions := [following] }
      (.receipt (.insert follower .deferred queuedMetadata)) (.storage .committed))
  expect "the uncertain receipt and its ready follower remain durable" (rows queued) [.uncertain, .ready]
  expect "an unresolved receipt prevents follower I/O" (writes effects) []
  let (blocked, effects) ← evaluate "the ready follower waits behind uncertainty" queued (quietTurn queued 601 stamp)
  expect "the unresolved head issues no begin or write" (requests effects) []
  let settlement := Input.Row.settled .notSubmitted
  let settle := Request.receipt (.record target.identity settlement target.metadata 4998
    (some (.uncertain, "reviewed native pane")))
  let settleControl := ReceiptControl.reconcile target.key target.identity .uncertain .notSubmitted
    "reviewed native pane" 5600
  let settleTurn := { quietTurn blocked 602 stamp with receiptControl := some settleControl }
  rejected "a nonservice turn cannot consume a supplied receipt control" blocked
    { settleTurn with service := false }
  let (settled, effects) ← evaluate "settle the same durable receipt" blocked
    (respond blocked settleTurn settle (.storage .committed))
  expect "reconciliation has no native write" (writes effects) []
  expect "reconciliation acknowledges the matching settlement" (controlResults effects)
    [(target.key, .settled target.identity .notSubmitted)]
  expect "the reconciled row keeps its immutable identity and stop metadata" settled.input.receipts
    [{ target with row := settlement }, ⟨followerKey, follower, .ready, queuedMetadata⟩]
  let retireControl := ReceiptControl.retire target.key target.identity .notSubmitted 5600
  let retireTurn := { quietTurn settled 603 stamp with receiptControl := some retireControl }
  let retireRead := Request.receipt (.read target.identity 4997)
  let (retired, effects) ← evaluate "retire the reconciled receipt cache" settled
    (respond settled retireTurn retireRead (.receipt (some (target.identity, settlement)) target.metadata))
  expect "retirement preserves the durable settlement and publishes no delivery result"
    (retired.input.receipts, publications effects) (settled.input.receipts, [])
  expect "retirement acknowledges the same durable identity" (controlResults effects)
    [(target.key, .retired target.identity)]
  let query := { quietTurn retired 604 stamp with receiptControl := some (.query target.key target.identity 5600) }
  let (queried, effects) ← evaluate "query the durable receipt after retirement" retired
    (respond retired query (.receipt (.read target.identity 4996))
      (.receipt (some (target.identity, settlement)) target.metadata))
  expect "the retired receipt keeps its durable fields and loses its cached stage"
    (controlResults effects) [(target.key, .present { target with row := settlement } .unknown none)]
  let duplicate := { quietTurn queried 605 stamp with submissions := [original] }
  let (deduplicated, effects) ← evaluate "repeat the retired operation key" queried duplicate
  expect "duplicate after retirement neither writes nor changes the FIFO"
    (requests effects, deduplicated.input.fifo, deduplicated.input.receipts) ([], [followerKey], settled.input.receipts)
  expect "duplicate returns the same settled receipt" (publications effects)
    [.inputResult target.key settlement none target.metadata]
  let (pending, effects) ← evaluate "start the now-unblocked follower" deduplicated (quietTurn deduplicated 606 stamp)
  expect "the follower stages its begin before any native write" (writes effects) []
  let selected : ReceiptMetadata := { queuedMetadata with method := some .profile }
  let (begun, _) ← evaluate "commit the follower begin" pending
    (respond pending (quietTurn pending 607 stamp)
      (.receipt (.deferred follower .beginAttempt selected)) (.storage .committed))
  let (confirmed, _) ← evaluate "confirm the follower receipt" begun
    (respond begun (quietTurn begun 608 stamp) (.receipt (.read follower))
      (.receipt (some (follower, .inProgress)) selected))
  let literal := "\x1b[200~bravo\x1b[201~".toUTF8.data.toList
  let write : WriteRequest := ⟨.ordinary followerKey follower.inputId, .literal, begun.occurrence, 0, literal⟩
  let (resumed, effects) ← evaluate "write the follower after reconciliation and retirement" confirmed
    (respond confirmed (quietTurn confirmed 609 stamp) (.ptyWrite write) (.write (.accepted literal.length)))
  expect "only the unblocked follower writes" (writes effects) [literal]
  expect "follower service preserves the settled head" (resumed.input.receipts.head?.map (·.row)) (some settlement)

private def checkQueuedReconciliation : IO Unit := do
  let ready ← prefixState "reconciliation of a ready FIFO head" (queuedFixture commonQueue) 2
  let head ← fixtureItem ready.input.receipts 0
  let follower ← fixtureItem ready.input.receipts 1
  let stamp := "2026-02-03T01:02:00+00:00"
  let evidence := "no bytes observed"
  let control := ReceiptControl.reconcile head.key head.identity .ready .notSubmitted evidence 5002
  let operation := Request.receipt (.record head.identity (.settled .notSubmitted) head.metadata 5000
    (some (.ready, evidence)))
  let turn := { quietTurn ready 2 stamp with receiptControl := some control }
  let (settled, effects) ← evaluate "reconcile a ready receipt with writer exclusion" ready
    (respond ready turn operation (.storage .committed))
  expect "queued reconciliation removes only its own FIFO position" settled.input.fifo [follower.key]
  expect "queued reconciliation settles the original ready receipt" settled.input.receipts
    [{ head with row := .settled .notSubmitted }, follower]
  expect "queued reconciliation neither publishes a delivery result nor writes" (publications effects, writes effects) ([], [])

private def checkOrderlyShutdown : IO Unit := do
  let opening ← fixtureItem commonQueue.turns 0
  let queued ← prefixState "shutdown with an ordinary FIFO" (queuedFixture commonQueue) 2
  let head ← fixtureItem queued.input.receipts 0
  let follower ← fixtureItem queued.input.receipts 1
  let stopped := Input.Row.settled .notSubmitted
  let metadata (receipt : Receipt) :=
    { receipt.metadata with method := none, reason := some "runner_stopped" }
  let cancel (receipt : Receipt) : Request := .receipt (.deferred receipt.identity (.settle .ready) (metadata receipt))
  let result (receipt : Receipt) : Effect := .inputResult receipt.key stopped (some "runner_stopped") (metadata receipt)
  let reply (offset : Nat) (request : Request) (response : Response) : Reply :=
    ⟨⟨queued.requestChannel, queued.occurrence + offset⟩, request, response⟩
  let shutdown : Turn := {
    now := 2, owner := opening.owner, wallStamp := opening.wallStamp
    shutdown := true, nativeExit := some (.code 0), cleanupComplete := true }
  let headRead := Request.receipt (.read head.identity)
  let committedHead := reply 0 (cancel head) (.storage .committed)
  let lostHead := reply 0 (cancel head) (.storage (.lostReply true))
  let confirmedHead := reply 1 headRead (.receipt (some (head.identity, stopped)) (metadata head))
  for (label, replies, expectedRequests) in [
      ("confirmed orderly shutdown", [committedHead, reply 1 (cancel follower) (.storage .committed)],
        [cancel head, cancel follower]),
      ("lost acknowledgment followed by matching durable reread",
        [lostHead, confirmedHead, reply 2 (cancel follower) (.storage .committed)],
        [cancel head, headRead, cancel follower])] do
    let (finished, effects) ← evaluate label queued { shutdown with replies }
    expect label (finished.status, finished.input.fifo) (.completed 0, [])
    expect label finished.input.receipts
      [{ head with row := stopped, metadata := metadata head }, { follower with row := stopped, metadata := metadata follower }]
    expect label (requests effects, publications effects, writes effects)
      (expectedRequests, [result head, result follower], [])
    let some firstResult := effects.findIdx? (· == result head)
      | throw <| IO.userError s!"{label}: head result is missing"
    expect s!"{label}: publish only after the first transaction and any matching reread"
      (requests (effects.take firstResult)) (expectedRequests.take (expectedRequests.length - 1))
  let (unconfirmed, effects) ← evaluate "lost shutdown acknowledgment with unavailable reread" queued
    { shutdown with replies := [lostHead, reply 1 headRead .noResponse] }
  expect "an unavailable reread leaves no result or following transaction"
    (requests effects, publications effects, writes effects) ([cancel head, headRead], [], [])
  require "unconfirmed shutdown cannot report successful cleanup" (unconfirmed.status != .completed 0)
  let (lost, effects) ← evaluate "process lost at the first shutdown transaction" queued
    { shutdown with replies := [reply 0 (cancel head) .processLost] }
  expect "process loss forbids further settlement, publication, or native writes"
    (lost.status, requests effects, publications effects, writes effects) (.lost, [cancel head], [], [])
  expect "a process-lost response supplies no durable settlement evidence" lost.input.receipts queued.input.receipts
  let (unverified, effects) ← evaluate "ordinary shutdown with an unverified owner" queued
    { shutdown with owner := .unverified }
  expect "unverified ownership preserves the original receipts" unverified.input.receipts queued.input.receipts
  expect "unverified ownership grants no receipt transaction or PTY write"
    (requests effects, publications effects, writes effects) ([], [], [])
  require "unverified ownership cannot report successful cleanup" (unverified.status != .completed 0)
  let possible ← prefixState "shutdown after a positive fallback Escape" fallbackExec 3
  let receipt ← fixtureItem possible.input.receipts 0
  let uncertainMetadata := { receipt.metadata with stopCause := some Events.StopCause.runnerStopped }
  let record := Request.receipt (.record receipt.identity .uncertain uncertainMetadata)
  let (finished, effects) ← evaluate "shutdown after possible I/O" possible
    (respond possible shutdown record (.storage .committed))
  expect "shutdown preserves uncertainty after a possible effect" finished.input.receipts
    [{ receipt with row := .uncertain, metadata := uncertainMetadata }]
  expect "possible I/O shutdown records and publishes without a further PTY write"
    (requests effects, publications effects, writes effects)
    ([record], [.inputResult receipt.key .uncertain (some "runner_stopped") uncertainMetadata], [])

private def checkPendingBeginShutdown (committed : Bool) : IO Unit := do
  let branch := queuedFixture (recoveredBegin committed)
  let pending ← prefixState "shutdown with begin still awaiting reread" branch 5
  let entry ← fixtureItem pending.input.entries 0
  let head ← fixtureItem pending.input.receipts 0
  let follower ← fixtureItem pending.input.receipts 1
  let template ← fixtureItem branch.turns 5
  let now := 6
  let source := if committed then Input.Source.inProgress else .ready
  let .pending .beginAttempt deadline := entry.current.live
    | throw <| IO.userError "shutdown fixture requires a pending deferred begin"
  require "shutdown fixture is before the pending attempt deadline" (now < deadline)
  expect "shutdown fixture still requires a durable reread" entry.awaitingRead true
  expect "the deferred begin retained the actual durable branch" head.row source.row
  let metadata (receipt : Receipt) :=
    { receipt.metadata with method := none, reason := some "runner_stopped" }
  let headRead := Request.receipt (.read head.identity)
  let headSettle := Request.receipt (.deferred head.identity (.settle source) (metadata head))
  let tailSettle := Request.receipt (.deferred follower.identity (.settle .ready) (metadata follower))
  let reply (offset : Nat) (request : Request) (response : Response) : Reply :=
    ⟨⟨pending.requestChannel, pending.occurrence + offset⟩, request, response⟩
  let turn : Turn := {
    now, owner := template.owner, wallStamp := template.wallStamp
    shutdown := true, nativeExit := some (.code 0), cleanupComplete := true
    replies := [reply 0 headRead (.receipt (some (head.identity, source.row)) head.metadata),
      reply 1 headSettle (.storage .committed), reply 2 tailSettle (.storage .committed)] }
  let name := s!"shutdown from confirmed {repr source.row} begin"
  let (finished, effects) ← evaluate name pending turn
  let terminal := Input.Row.settled .notSubmitted
  let report (receipt : Receipt) : Effect := .inputResult receipt.key terminal (some "runner_stopped") (metadata receipt)
  expect name (finished.status, finished.input.fifo) (.completed 0, [])
  expect name (rows finished, writes effects) ([terminal, terminal], [])
  expect s!"{name}: reread before matching settlement, and publish before exit" effects
    [.request ⟨pending.requestChannel, pending.occurrence⟩ headRead,
      .request ⟨pending.requestChannel, pending.occurrence + 1⟩ headSettle, report head,
      .request ⟨pending.requestChannel, pending.occurrence + 2⟩ tailSettle, report follower, .exit 0]

private def approvalAndComposer (draft : String) : List UInt8 :=
  let border := String.ofList (List.replicate 120 '─')
  ("\x1b[?1049h\x1b[2J\x1b[20;1H  Would you like to run the following command?\r\n" ++
    "  Environment: local\r\n  Reason: fixture\r\n  $ echo fixture\r\n\r\n\r\n" ++
    "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
    "  Press enter to confirm or esc to cancel" ++
    s!"\x1b[36;1H{border}\r\n\x1b[1m›\x1b[0m {draft}\r\n{border}\r\n  GPT-6\x1b[26;1H").toUTF8.data.toList

private def checkMeasuredInteraction : IO Unit := do
  let fixture := Runner.VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← fixtureItem fixture.turns 0
  let inserted ← fixtureItem proposal.replies 0
  let .receipt (.insert identity ..) := inserted.request
    | throw <| IO.userError "verified submit fixture requires an insertion"
  let metadata : ReceiptMetadata := { method := some .profile }
  let proposal := { proposal with replies := [{ inserted with request := .receipt (.insert identity .immediate metadata) }] }
  let throughEnter := proposal :: (fixture.turns.drop 1).take 3
  let (submitted, effects) ← succeed "verified prompt through its first Enter" (Runner.run fixture.start throughEnter)
  expect "measured interaction fixture sends an Enter exactly once" (Runner.VerifiedSubmit.enterCount effects) 1
  let template ← fixtureItem fixture.turns 4
  let firstTick := submitted.clock + 20
  for (label, draft, age, confirms) in [
      ("candidate before debounce", "", 99, false),
      ("new measured interaction with a cleared editor", "", 100, true),
      ("new measured interaction with a retained literal", "echo test259", 100, false)] do
    let frame := approvalAndComposer draft
    let first := observedFrame submitted template firstTick frame
    let (candidate, before) ← succeed label (Runner.evaluate submitted first)
    expect s!"{label}: candidate cannot publish" (publications before) []
    let next := observedFrame candidate template (firstTick + age) frame
    let record := Request.receipt (.record identity .accepted metadata)
    let next := if confirms then { next with
      replies := [⟨⟨candidate.requestChannel, candidate.occurrence⟩, record, .storage .committed⟩] } else next
    let (after, emitted) ← succeed label (Runner.evaluate candidate next)
    expect label (rows after) [if confirms then .accepted else .inProgress]
    expect s!"{label}: no second Enter" (writes emitted) []
    expect s!"{label}: only confirmed storage publishes" (publications emitted).length
      (if confirms then 1 else 0)
    if confirms then
      let some (episode, rule) := Detector.measuredInteraction after.interactionEpisodes
        | throw <| IO.userError "the positive fixture must measure an interaction"
      expect "the measured replacement is the Codex approval rule" rule "codex-exec-approval"
      let suspended ← fixtureItem candidate.input.entries 0
      let some verification := suspended.verification
        | throw <| IO.userError "the measured replacement requires a pending submission verification"
      let context : InputService.Context := {
        scenario := after.scenario, snapshot := Terminal.snapshot after.terminal,
        occurrence := after.occurrence, editorEligible := fun _ => false,
        notificationOccupied := false, synchronized := true, manualPending := false, fenced := false,
        drainedChildOutput := true, measuredInteraction := some (episode, rule) }
      expect "the same fresh measured frame can confirm a newer interaction"
        (InputService.verifyMeasuredInteraction context suspended.payload verification none next.now next.now) true
      expect "an episode already open at submission cannot confirm"
        (InputService.verifyMeasuredInteraction context suspended.payload verification (some episode) next.now next.now) false

#eval checkFallbackBudget
#eval checkReceiptMetadata
#eval checkSupersedingMenu
#eval checkBeginRereads
#eval checkFinalizationFailure
#eval checkFinalizationRetry
#eval checkLostRecord "accepted record lost reply" (identityReuse .held) .accepted
#eval checkLostRecord "uncertain record lost reply" fallbackInterrupted .uncertain
#eval checkFatalDrain
#eval checkIntake
#eval checkCliReconciliation
#eval checkDeferredFallbackMetadata
#eval checkRunnerReconciliation
#eval checkQueuedReconciliation
#eval checkOrderlyShutdown
#eval checkPendingBeginShutdown false
#eval checkPendingBeginShutdown true
#eval checkMeasuredInteraction
