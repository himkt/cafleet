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
  let branch := recoveredBegin true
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
  let before ← prefixState "expired FIFO head" atDeadline 4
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
  let before ← prefixState "expired FIFO head" atDeadline 4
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
    afterQuery := .ok (observed 16 row),
    beforeSettlement := .ok (observed 16 row), activeWriter := false, attemptLeasedOrAvailable := false,
    commit := .ok (), settledReply := .ok (17, 1), afterCommit := .ok (observed 18 settled),
    retire := .ok (19, 1), afterRetire := .ok (observed 20 settled) }
  let callWithReference (db : Storage.Rows) (facts : Cli.Control.ReconciliationEvidence)
      (reference : String) :=
    (Cli.Control.reconcileInput { reconcile := [(1, facts)] } row "not-submitted"
      reference updatedAt).run.run { storage := db, runtime := [⟨run, [], [], [], [row]⟩] }
  let call db facts := callWithReference db facts "reviewed native pane"
  let (finished, durable) := call storage evidence
  match finished with
  | .ok result => expect "live receipt reconciliation" result settled
  | .error failure => throw <| IO.userError s!"live receipt reconciliation: {failure.diagnostics}"
  expect "successful reconciliation persists the exact settlement" (durable.runtime.flatMap (·.inputs)) [settled]
  let (repeated, durable) := (Cli.Control.reconcileInput {} settled "not-submitted"
    "second review" "2026-02-03T01:02:02+00:00").run.run
    { storage, runtime := [⟨run, [], [], [], [settled]⟩] }
  match repeated with
  | .ok result => expect "same-disposition reconciliation returns the existing settlement" result settled
  | .error failure => throw <| IO.userError s!"same-disposition reconciliation: {failure.diagnostics}"
  expect "same-disposition reconciliation preserves the row without any host effect"
    (durable.runtime.flatMap (·.inputs), durable.effects.length) ([settled], 0)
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
  let changed := { row with
    receipt := { row.receipt with state := .settledSubmitted }
    evidenceRef := some "concurrent" }
  let health := "synchronize input owner"
  let query := "query runner receipt"
  let reconcile := "reconcile runner receipt"
  let controlEffects := fun (transition : Cli.Transition) =>
    transition.effects.filterMap fun
      | .request operation _ =>
        if [health, query, reconcile, "retire runner receipt"].contains operation then some operation else none
      | _ => none
  for (label, facts, exchanges, reason) in [
      ("before health", { evidence with afterLock := .ok (observed 12 changed) }, [], "settlement CAS failed"),
      ("before query", { evidence with beforeQuery := .ok (observed 14 changed) }, [health],
        "settlement CAS failed"),
      ("after query", { evidence with afterQuery := .ok (observed 16 changed) }, [health, query],
        "settlement CAS failed"),
      ("before settlement", { evidence with beforeSettlement := .ok (observed 16 changed) },
        [health, query, reconcile], "input state changed")] do
    let (result, durable) := call storage facts
    let .error failure := result | throw <| IO.userError s!"{label}: changed receipt was reconciled"
    expect s!"{label}: compare-and-set error" failure.diagnostics (Formatting.applicationError reason)
    expect s!"{label}: ordered exchanges stop at the changed receipt" (controlEffects durable) exchanges
    expect s!"{label}: no settlement of the changed receipt" (durable.runtime.flatMap (·.inputs)) [row]
  let accepted : Events.InputRow := { row with
    receipt := { row.receipt with state := .accepted, deferred := some (stamp, "composer_busy"), stopCause := none } }
  let eventContext : Events.Context := ⟨owner, owner.database, .live, ⟨1, 1, 1, true, true, true⟩,
    [accepted.receipt], .ok owner.database.canonicalPath, ⟨1, 1, 1⟩⟩
  let eventState : Events.State := ⟨run, [], [], [], [accepted]⟩
  let eventEvidence ← succeed "submitted delivery evidence" (Events.lifecycleEvidence run "runner-lifecycle" 1)
  let first : Events.Transition := ⟨owner.runId, 1, stamp, eventEvidence, .result accepted.receipt.id .submitted none⟩
  let (published, event, _) ← succeed "publish the accepted receipt's first result"
    (Events.persist eventState eventContext first)
  for (disposition, target) in [("not-submitted", Events.ReceiptState.settledNotSubmitted),
      ("abandoned-uncertain", .settledAbandoned)] do
    let reconciled : Events.InputRow := { accepted with
      receipt := { accepted.receipt with state := target }
      updatedAt
      evidenceRef := settled.evidenceRef }
    let facts := { evidence with
      afterLock := .ok (observed 12 accepted), beforeQuery := .ok (observed 14 accepted)
      afterQuery := .ok (observed 16 accepted), beforeSettlement := .ok (observed 16 accepted)
      afterCommit := .ok (observed 18 reconciled), afterRetire := .ok (observed 20 reconciled) }
    let attempt facts :=
      (Cli.Control.reconcileInput { reconcile := [(1, facts)] } accepted disposition
        "reviewed native pane" updatedAt).run.run { storage, runtime := [eventState] }
    let received : Cli.Control.ReconciliationEvidence := { facts with
      submittedResult := some (.ok (observed 17 accepted, eventContext, first)) }
    let (result, durable) := attempt received
    let .ok updated := result
      | throw <| IO.userError s!"{disposition}: valid first submitted result must unblock reconciliation"
    expect s!"{disposition}: reconciliation settles the original receipt after the writer publishes"
      (updated, durable.runtime.flatMap (·.inputs)) (reconciled, [reconciled])
    expect s!"{disposition}: reconciliation retains the exact submitted event and its inbox message"
      (durable.runtime.flatMap (·.events) |>.map (fun row => (row.id, row.original, row.payload)),
        durable.runtime.flatMap (·.messages) |>.map (fun message => (message.id, message.text)))
      ([(event.id, event.original, event.payload)], published.messages.map (fun message => (message.id, message.text)))
    for (label, pending, reason) in [
        ("missing first result", facts, "the first submitted delivery result must be committed before reconciliation"),
        ("first result arrives at expiry", { received with
          submittedResult := some (.ok (observed evidence.deadline accepted, eventContext, first)) },
          "operation exceeded its deadline"),
        ("acceptance changed while waiting", { received with
          submittedResult := some (.ok (observed 17 { accepted with updatedAt }, eventContext, first)) },
          "accepted input changed while waiting for its first result")] do
      let (result, durable) := attempt pending
      let .error failure := result | throw <| IO.userError s!"{disposition}: {label} settled the receipt"
      expect s!"{disposition}: {label} reports the failed guard" failure.diagnostics
        (Formatting.applicationError reason)
      expect s!"{disposition}: {label} preserves the accepted row with no retirement"
        (failure.exitCode, durable.runtime.flatMap (·.inputs), controlEffects durable)
        (1, [accepted], [health, query, reconcile])
    let persisted := { published with inputs := [reconciled] }
    let context := { eventContext with receipts := [reconciled.receipt] }
    let read ← succeed s!"{disposition}: read the first submitted event after reconciliation"
      (Events.validateRead persisted context event)
    expect s!"{disposition}: first submitted event remains in the original inbox"
      (read.notification, read.publishedDelivery) (.inbox 1, some ⟨.submitted, some .profile, none⟩)
    let stripped := { persisted with inputs := [{ reconciled with evidenceRef := none }] }
    let .error _ := Events.validateRead stripped context event
      | throw <| IO.userError s!"{disposition}: submitted event accepted a settlement without reconciliation evidence"
  let cancelled : Events.InputRow := { accepted with
    receipt := { accepted.receipt with state := .settledNotSubmitted, method := none }
    updatedAt
    evidenceRef := some "operator confirmed the queued input was unwritten" }
  let cancellation := { first with body := .result cancelled.receipt.id .zeroBytes none }
  let cancellationContext := { eventContext with receipts := [cancelled.receipt] }
  let delivery : Events.Delivery := ⟨.notSubmitted, none, some "method_unrecorded"⟩
  let payload ← succeed "encode retained zero-byte cancellation event"
    (Events.eventPayload run cancellation 1 none (some delivery) cancellationContext.defaultDatabasePath)
  let retained : Events.Row := ⟨1, cancellation, none, .archived .duplicateDelivery, payload, some delivery⟩
  let cancellationState := { eventState with events := [retained], inputs := [cancelled] }
  let _ ← succeed "retained manual cancellation has durable reconciliation evidence"
    (Events.validateRead cancellationState cancellationContext retained)
  for reference in [none, some " \t"] do
    let damaged := { cancellationState with inputs := [{ cancelled with evidenceRef := reference }] }
    let .error cause := Events.validateRead damaged cancellationContext retained
      | throw <| IO.userError "retained manual cancellation accepted missing or blank reconciliation evidence"
    require "manual cancellation error names the invalid evidence field" (cause.contains "evidence_ref")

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

private def queueSweep (state : State) (stamp : String) (active : Bool)
    (committed : Except Housekeeping.ReadFailure Unit := .ok ()) : Housekeeping.Evidence :=
  let placement : Storage.Placement :=
    ⟨state.scenario.recipient, "$1", "server", "tmux", "codex", stamp, 0, .right,
      some ⟨"@2", "cafleet-1-0", "%2"⟩⟩
  let target : Housekeeping.Target :=
    ⟨state.scenario.owner, true, "runner-fingerprint", some "0.177.3", some 1, true, some placement, .ok ()⟩
  let observed := if active then target else { target with memberFleet := none, placement := none }
  let receipts := state.input.receipts.filterMap fun receipt =>
    if state.input.fifo.contains receipt.key then some (receipt.identity.inputId, .ok receipt) else none
  ⟨target, .ok [], .ok ⟨receipts, observed, committed⟩, false, false, false⟩

private def confirmUnwrittenCancellation (label : String) (before : State) (turn : Turn)
    (head : Receipt) (source : Input.Source) (reason : String) : IO Unit := do
  let metadata := { head.metadata with method := none, reason := some reason, stopCause := none }
  let terminal := Input.Row.settled .notSubmitted
  let canceled := { head with row := terminal, metadata }
  let retained := before.input.receipts.map fun receipt => if receipt.key == head.key then canceled else receipt
  let settle := Request.receipt (.deferred head.identity (.settle source) metadata 1000)
  let (stored, effects) ← evaluate label before (respond before turn settle (.storage .committed))
  expect s!"{label}: durable settlement keeps the head until it is confirmed"
    (stored.input.receipts, stored.input.fifo, requests effects, publications effects)
    (retained, before.input.fifo, [settle], [])
  let read := Request.receipt (.read head.identity 1000)
  let next := quietTurn stored (turn.now + 1) turn.wallStamp
  let (confirmed, effects) ← evaluate s!"{label}: exact terminal reread" stored
    (respond stored next read (.receipt (some (head.identity, terminal)) metadata))
  expect s!"{label}: publish the exact notSubmitted result and release only the canceled head"
    (confirmed.input.receipts, confirmed.input.fifo, requests effects, publications effects)
    (retained, before.input.fifo.filter (· != head.key), [read],
      [.inputResult head.key terminal (some reason) metadata])

private def checkQueuedPlainLimit : IO Unit := do
  let fixture := Runner.VerifiedSubmit.scenarioCase .prompt .accepted
  let opening ← fixtureItem fixture.turns 0
  let frame ← fixtureItem opening.ptyReads 0
  let stamp := opening.wallStamp
  let original ← fixtureItem opening.submissions 0
  let oversized := { original with literal := String.ofList (List.replicate 1025 'a') }
  let target : OperationKey := ⟨fixture.scenario.owner.database, fixture.scenario.owner.runId, oversized.operationKey⟩
  let digest ← succeed "oversized prompt has an exact durable identity"
    (payloadDigest target.run oversized.kind oversized.literal)
  let identity : Input.Identity :=
    ⟨target.run, target.key, 1, .prompt, digest, 0, 2, fixture.scenario.owner.epoch⟩
  let metadata : ReceiptMetadata := { deferred := some (stamp, "composer_geometry_unavailable") }
  let first := { quietTurn fixture.start 0 stamp with submissions := [oversized] }
  let (queued, effects) ← evaluate "queue an oversized prompt before an editor is available" fixture.start
    (respond fixture.start first (.receipt (.insert identity .deferred metadata)) (.storage .committed))
  expect "oversized prompt is initially durable and ready without a native write"
    (queued.input.receipts, queued.input.fifo, writes effects)
    ([⟨target, identity, .ready, metadata⟩], [target], [])
  let followerTurn ← fixtureItem commonQueue.turns 1
  let followerReply ← fixtureItem followerTurn.replies 0
  let next := { quietTurn queued 1 stamp with submissions := followerTurn.submissions }
  let (both, effects) ← evaluate "queue a follower before opening the editor" queued
    (respond queued next followerReply.request followerReply.response)
  expect "follower is queued without writing" (rows both, writes effects) ([.ready, .ready], [])
  let opened := observedFrame both (quietTurn both 2 stamp) 2 (frame ++ "\x1b[?2004l".toUTF8.data.toList)
  let (staged, effects) ← evaluate "show a clear composer without safe paste framing" both opened
  expect "visible plain composer has no bracketed paste and preparation emits no write"
    ((Terminal.snapshot staged.terminal).bracketedPaste, requests effects) (false, [])
  let receipt ← fixtureItem both.input.receipts 0
  confirmUnwrittenCancellation "queued plain_limit_exceeded" staged (quietTurn staged 3 stamp)
    receipt .ready "plain_limit_exceeded"

private def checkLostReadySweepCancellation : IO Unit := do
  let first ← fixtureItem commonQueue.turns 0
  let (pending, _) ← evaluate "committed deferred insertion loses its reply" initial
    (withResponse first (.storage (.lostReply true)))
  let receipt ← fixtureItem pending.input.receipts 0
  let entry ← fixtureItem pending.input.entries 0
  expect "lost committed insertion leaves the ready FIFO head awaiting confirmation"
    (receipt.row, pending.input.fifo, entry.awaitingRead) (.ready, [receipt.key], true)
  let stamp := first.wallStamp
  let invalid := { quietTurn pending 1000 stamp with housekeeping := some (queueSweep pending stamp false) }
  confirmUnwrittenCancellation "committed inactive-target sweep of a lost ready handoff"
    pending invalid receipt .ready "target_inactive"

private def checkUnresolvedDeferredAdmission : IO Unit := do
  let first ← fixtureItem commonQueue.turns 0
  let submission ← fixtureItem first.submissions 0
  let reply ← fixtureItem first.replies 0
  let .receipt (.insert identity .deferred metadata) := reply.request
    | throw <| IO.userError "pending deferred admission requires the first deferred insertion"
  let second ← fixtureItem commonQueue.turns 1
  let follower ← fixtureItem second.submissions 0
  let key : OperationKey := ⟨initial.scenario.owner.database, identity.run, identity.key⟩
  let followerKey := { key with key := follower.operationKey }
  let submission := { submission with expires := 100 }
  let opening := { withResponse first .noResponse with submissions := [submission] }
  let (pending, effects) ← evaluate "deferred reservation returns no response" initial opening
  expect "the unresolved reservation makes one tentative insert"
    (requests effects, pending.input.receipts, writes effects) ([reply.request], [], [])
  expect "unresolved admission retains a slot without a FIFO entry"
    (pending.input.pendingAdmission.isSome, pending.input.fifo) (true, [])
  let retry := { quietTurn pending 1 first.wallStamp with submissions := [submission] }
  let (pending, effects) ← evaluate "retry the same key during unresolved admission" pending retry
  expect "same-key retry issues no second insert or PTY write"
    (requests effects, pending.input.pendingAdmission.isSome, pending.input.fifo) ([], true, [])
  let next := { quietTurn pending 2 first.wallStamp with submissions := [follower] }
  let (pending, effects) ← evaluate "offer a different key while admission remains unresolved" pending next
  expect "the follower is held behind the unresolved admission"
    (requests effects, publications effects, pending.input.fifo)
    ([], [.inputResult followerKey .absent (some "earlier_input") {}], [])
  let lookup := Request.receipt (.lookupAdmission key)
  let firstLookup := quietTurn pending 99 first.wallStamp
  let (unavailable, effects) ← evaluate "deferred admission lookup at 99 ms is unavailable" pending
    (respond pending firstLookup lookup .noResponse)
  expect "unavailable lookup issues exactly one read at 99 ms" (requests effects, publications effects) ([lookup], [])
  expect "unavailable lookup keeps the pending slot without enqueueing"
    (unavailable.input.pendingAdmission.isSome, unavailable.input.fifo, unavailable.input.receipts) (true, [], [])
  let editorTurn ← fixtureItem (recoveredBegin true).turns 2
  let frame ← fixtureItem editorTurn.ptyReads 0
  let changedGate := observedFrame unavailable (quietTurn unavailable 150 first.wallStamp) 150 frame
  let (reopened, effects) ← evaluate "an eligible composer wakes the pending admission early" unavailable
    (respond unavailable changedGate lookup (.receipt none))
  expect "a changed composer gate issues one early read and clears a confirmed absence"
    (requests effects, reopened.input.pendingAdmission.isNone, reopened.input.fifo) ([lookup], true, [])
  let mut waiting := unavailable
  for now in [100, 101, 198] do
    let turn := quietTurn waiting now first.wallStamp
    let (next, effects) ← evaluate s!"unchanged admission gate at {now} ms" waiting turn
    expect s!"admission issues no requests or publications at {now} ms" (requests effects, publications effects) ([], [])
    expect s!"admission remains pending at {now} ms"
      (next.input.pendingAdmission.isSome, next.input.fifo, next.input.receipts) (true, [], [])
    waiting := next
  let confirmed := { identity with inputId := 42 }
  let turn := quietTurn waiting 199 first.wallStamp
  let (retained, effects) ← evaluate "admission lookup discovers a durable ready row at the retry boundary" waiting
    (respond waiting turn lookup (.receipt (some (confirmed, .ready)) metadata))
  let receipt : Receipt := ⟨key, confirmed, .ready, metadata⟩
  expect "ready observation admits one FIFO entry with the allocated durable ID"
    (requests effects, retained.input.pendingAdmission.isNone, retained.input.fifo, retained.input.receipts)
    ([lookup], true, [key], [receipt])
  let retry := { quietTurn retained 200 first.wallStamp with submissions := [submission] }
  let (deduplicated, effects) ← evaluate "repeat the confirmed operation key" retained retry
  expect "confirmed retry returns the ready row without another reservation or enqueue"
    (requests effects, publications effects, deduplicated.input.fifo, deduplicated.input.receipts)
    ([], [.inputResult key .ready none metadata], [key], [receipt])
  let (absent, effects) ← evaluate "admission lookup confirms the reservation is absent" waiting
    (respond waiting turn lookup (.receipt none))
  expect "confirmed absence clears the pending slot without enqueuing"
    (requests effects, absent.input.pendingAdmission.isNone, absent.input.fifo) ([lookup], true, [])
  let next := { quietTurn absent 200 first.wallStamp with submissions := [{ submission with expires := 300 }] }
  let inserted := { identity with createdAt := 200 }
  let insert := Request.receipt (.insert inserted .deferred metadata)
  let (retried, effects) ← evaluate "confirmed absence permits a new attempt" absent
    (respond absent next insert (.storage .committed))
  expect "new reservation after confirmed absence adds one ready FIFO entry"
    (requests effects, retried.input.fifo, rows retried) ([insert], [key], [.ready])
  let mismatch := { confirmed with digest := "different-digest" }
  let (fenced, effects) ← evaluate "admission lookup observes a conflicting ready row" waiting
    (respond waiting turn lookup (.receipt (some (mismatch, .ready)) metadata))
  expect "conflicting ready result fences admission without accepting a row or writing"
    (requests effects, fenced.input.pendingAdmission.isNone, fenced.input.admissionFenced,
      fenced.input.receipts, fenced.input.fifo)
    ([lookup], true, true, [], [])
  let next := { quietTurn fenced 200 first.wallStamp with submissions := [follower] }
  let (held, effects) ← evaluate "offer a follower after a conflicting late row" fenced next
  expect "fenced admission prevents the next input from reserving or writing"
    (requests effects, held.input.fifo) ([], [])
  expect "fenced admission reports why the follower is held" (publications effects)
    [.inputResult followerKey .absent (some "deferred reservation lookup conflicts with the pending request") {}]

private def checkDeferredFirstTarget (inactive : Bool) : IO Unit := do
  let branch := recoveredBegin true
  let armed ← prefixState "deferred first-write target" branch 6
  let receipt ← fixtureItem armed.input.receipts 0
  let template ← fixtureItem branch.turns 6
  let first ← fixtureItem template.replies 0
  let .ptyWrite write := first.request
    | throw <| IO.userError "deferred target fixture requires the first literal write"
  let stamp := template.wallStamp
  if inactive then
    let turn := { quietTurn armed 6 stamp with housekeeping := some (queueSweep armed stamp false) }
    let (staged, effects) ← evaluate "inactive target before the deferred first byte" armed turn
    expect "inactive target stages cancellation without writing or publishing"
      (staged.input.receipts, staged.input.fifo, requests effects, publications effects)
      (armed.input.receipts, armed.input.fifo, [], [])
    confirmUnwrittenCancellation "cancel an unwritten deferred head with inactive target"
      staged (quietTurn staged 7 stamp) receipt .inProgress "target_inactive"
  else
    let (held, effects) ← evaluate "deferred first byte lacks a fresh target check" armed (quietTurn armed 6 stamp)
    expect "missing fresh target preserves the ready-to-write receipt and emits no request"
      (held.input.receipts, held.input.fifo, requests effects) (armed.input.receipts, armed.input.fifo, [])
    let checked := { quietTurn held 7 stamp with housekeeping := some (queueSweep held stamp true) }
    let (zero, effects) ← evaluate "fresh target permits a known zero-byte first write" held
      (respond held checked first.request (.write (.accepted 0)))
    expect "the checked zero-byte write keeps the same receipt and FIFO"
      (zero.input.receipts, zero.input.fifo, writes effects) (held.input.receipts, held.input.fifo, [write.bytes])
    let unavailable := { quietTurn zero 8 stamp with
      housekeeping := some (queueSweep zero stamp true (.error .deadline)) }
    let (waiting, effects) ← evaluate "deferred first-byte retry lacks a committed check" zero unavailable
    expect "uncommitted retry check preserves the unwritten receipt without a native request"
      (waiting.input.receipts, waiting.input.fifo, requests effects) (zero.input.receipts, zero.input.fifo, [])
    let retry := { quietTurn waiting 9 stamp with housekeeping := some (queueSweep waiting stamp true) }
    let (_, effects) ← evaluate "a fresh committed check allows the deferred retry" waiting
      (respond waiting retry first.request (.write (.accepted write.bytes.length)))
    expect "newly checked retry writes exactly the original literal" (requests effects) [first.request]

private def checkReceiptCapacity : IO Unit := do
  let first ← fixtureItem commonQueue.turns 0
  let original ← fixtureItem first.submissions 0
  let (initialQueue, _) ← evaluate "seed the ordinary receipt cache" initial first
  let head ← fixtureItem initialQueue.input.receipts 0
  let metadata : ReceiptMetadata := { deferred := some (first.wallStamp, "earlier_input") }
  let operation (id : Nat) := { original with operationKey := s!"capacity:{id}" }
  let insertion (id : Nat) (createdAt : Int) : Request :=
    let payload := operation id
    let identity := { head.identity with key := payload.operationKey, inputId := id, createdAt }
    .receipt (.insert identity .deferred metadata)
  let full ← (List.range' 2 4095).foldlM (fun state id => do
    let turn := { first with submissions := [operation id] }
    let (next, _) ← evaluate "fill the receipt cache through ordinary admission" state
      (respond state turn (insertion id 0) (.storage .committed))
    pure next) initialQueue
  expect "4096 unretired receipts fill the ordinary cache"
    (full.input.receipts.length, full.input.fifo.length) (4096, 4096)
  let next := quietTurn full 1 first.wallStamp
  let (duplicate, effects) ← evaluate "exact duplicate at ordinary receipt capacity" full
    { next with submissions := [original] }
  expect "duplicate returns the original ready receipt without allocating or writing"
    (duplicate.input.receipts, duplicate.input.fifo, requests effects, publications effects)
    (full.input.receipts, full.input.fifo, [], [.inputResult head.key .ready none head.metadata])
  let evidence := "verified zero-byte input"
  let settle := Request.receipt (.record head.identity (.settled .notSubmitted) head.metadata 5000
    (some (.ready, evidence)))
  let control := ReceiptControl.reconcile head.key head.identity .ready .notSubmitted evidence 5001
  let (freed, effects) ← evaluate "settlement frees one ordinary receipt slot" full
    (respond full { next with receiptControl := some control } settle (.storage .committed))
  expect "freed slot retains the settled receipt and removes only its FIFO position"
    (freed.input.receipts.head?, freed.input.fifo, requests effects, controlResults effects)
    (some { head with row := .settled .notSubmitted }, full.input.fifo.drop 1, [settle],
      [(head.key, .settled head.identity .notSubmitted)])
  let new := operation 4097
  let key := { head.key with key := new.operationKey }
  let insert := insertion 4097 1
  let (admitted, effects) ← evaluate "admit a fresh key after settlement frees a slot" freed
    (respond freed { quietTurn freed 1 first.wallStamp with submissions := [new] } insert (.storage .committed))
  expect "one new receipt is queued without reusing its identity or writing"
    (admitted.input.receipts.length, admitted.input.receipts.getLast?.map (·.identity.inputId),
      admitted.input.fifo, requests effects)
    (4097, some 4097, freed.input.fifo ++ [key], [insert])
  let (refused, effects) ← evaluate "ordinary receipt capacity refuses a new key explicitly" full
    { next with submissions := [new] }
  expect "capacity refusal leaves all receipts and FIFO positions intact"
    (refused.input.receipts, refused.input.fifo, refused.input.nextInputId, requests effects)
    (full.input.receipts, full.input.fifo, full.input.nextInputId, [])
  expect "capacity refusal publishes an explicit result without a durable receipt"
    (publications effects) [.inputResult key .absent (some "input receipt cache is at capacity") {}]

private def queryResult (label : String) (state : State) (receipt : Receipt) (now : Nat)
    (metadata : ReceiptMetadata) : IO ReceiptControlResult := do
  let control := ReceiptControl.query receipt.key receipt.identity (now + 5000)
  let read := Request.receipt (.read receipt.identity 5000)
  let turn := { quietTurn state now "2026-02-03T01:02:00+00:00" with receiptControl := some control }
  let (next, effects) ← evaluate label state
    (respond state turn read (.receipt (some (receipt.identity, receipt.row)) metadata))
  expect s!"{label}: read the selected receipt without sending input" (requests effects) [read]
  expect s!"{label}: query preserves the stored receipts" next.input.receipts state.input.receipts
  let [(key, result)] := controlResults effects
    | throw <| IO.userError s!"{label}: expected one receipt result, got {repr (controlResults effects)}"
  expect s!"{label}: result key" key receipt.key
  match result with
  | .rejected cause => expect s!"{label}: rejection diagnostic" (diagnostics effects) [cause]
  | _ => pure ()
  return result

private def checkFallbackSubmittedQuery : IO Unit := do
  let submitted ← prefixState "fallback Enter was accepted" fallbackExec 7
  let receipt ← fixtureItem submitted.input.receipts 0
  expect "fallback query fixture retains the selected in-progress receipt"
    (receipt.row, receipt.metadata) (.inProgress, fallbackMetadata)
  let queried ← queryResult "fallback after complete Enter" submitted receipt 1504 receipt.metadata
  let .present actual stage _ := queried
    | throw <| IO.userError s!"expected the in-progress fallback receipt, got {repr queried}"
  expect "query returns the same durable fallback receipt" actual receipt
  expect "accepted fallback Enter is observable before accepted bookkeeping" stage .submitted
  let record ← fixtureItem fallbackExec.turns 7
  let (failed, _) ← evaluate "accepted bookkeeping fails after complete Enter" submitted
    (withResponse record (.storage .failed))
  let afterFailure ← queryResult "fallback after a failed accepted record" failed receipt 1504 receipt.metadata
  let .present actual stage _ := afterFailure
    | throw <| IO.userError s!"expected the retained fallback receipt after bookkeeping failure, got {repr afterFailure}"
  expect "failed accepted bookkeeping preserves the same in-progress receipt" actual receipt
  expect "failed accepted bookkeeping preserves the submitted stage" stage .submitted

private def checkMalformedReceiptQuery : IO Unit := do
  let accepted ← prefixState "accepted fallback metadata" fallbackExec 8
  let receipt ← fixtureItem accepted.input.receipts 0
  let valid ← queryResult "exact fallback metadata" accepted receipt 1504 receipt.metadata
  let .present actual .submitted _ := valid
    | throw <| IO.userError s!"expected the valid accepted fallback receipt, got {repr valid}"
  expect "valid query returns the exact accepted receipt" actual receipt
  for (label, metadata) in [
      ("missing committed metadata", {}),
      ("wrong fallback reason", { receipt.metadata with reason := some "another_reason" }),
      ("profile with a fallback reason", { receipt.metadata with method := some .profile }),
      ("well-formed profile replaces retained fallback", { method := some .profile }),
      ("fabricated deferral on immediate fallback", { receipt.metadata with deferred := some ("stamp", "earlier_input") }),
      ("accepted row with a stop cause", { receipt.metadata with stopCause := some .writeFailed })] do
    let result ← queryResult label accepted receipt 1504 metadata
    let .rejected _ := result
      | throw <| IO.userError s!"{label}: expected durable receipt rejection, got {repr result}"
  let queued ← prefixState "retained deferral metadata" commonQueue 1
  let ready ← fixtureItem queued.input.receipts 0
  for (label, metadata) in [
      ("removed original deferral", { ready.metadata with deferred := none }),
      ("changed original deferral", { ready.metadata with deferred := some ("stamp", "earlier_input") })] do
    let result ← queryResult label queued ready 1 metadata
    let .rejected _ := result
      | throw <| IO.userError s!"{label}: expected durable receipt rejection, got {repr result}"

private def checkOtherRunUnresolved : IO Unit := do
  let old ← prefixState "old run has an uncertain receipt" fallbackInterrupted 5
  let previous ← fixtureItem old.input.receipts 0
  let owner := { old.scenario.owner with runId := 4, epoch := 5, process := ⟨8, "replacement"⟩ }
  let replacement := { old.scenario with owner, invocation := 2 }
  let witness := identityReuse .held
  let opening ← fixtureItem witness.turns 0
  let proposal ← fixtureItem witness.turns 2
  let submission ← fixtureItem proposal.submissions 0
  let reply ← fixtureItem proposal.replies 0
  let .receipt (.insert bound .immediate metadata) := reply.request
    | throw <| IO.userError "replacement fixture requires an immediate profile insertion"
  let frame ← fixtureItem opening.ptyReads 0
  let (reopened, _) ← evaluate "reopen with independently verified replacement" old {
    now := 599, wallStamp := opening.wallStamp, owner := .verified owner
    priorOwner := .absent, reopen := some replacement }
  expect "replacement preserves the old unresolved receipt" reopened.input.receipts [previous]
  let (openEditor, _) ← evaluate "show the replacement editor" reopened
    (observedFrame reopened (quietTurn reopened 600 opening.wallStamp) 600 frame)
  let digest ← succeed "replacement digest binds the new run" (payloadDigest owner.runId submission.kind submission.literal)
  let identity := { bound with run := owner.runId, epoch := owner.epoch, inputId := 2, createdAt := 601, digest }
  let insert := Request.receipt (.insert identity .immediate metadata)
  let turn := { quietTurn openEditor 601 opening.wallStamp with submissions := proposal.submissions }
  let (admitted, effects) ← evaluate "old-run uncertainty cannot block a new run" openEditor
    (respond openEditor turn insert (.storage .committed))
  let current ← fixtureItem admitted.input.receipts 1
  expect "replacement admits its own identity immediately" (current.identity, current.row, current.metadata)
    (identity, .inProgress, metadata)
  expect "old unresolved row stays durable while new admission does not queue or write"
    (admitted.input.receipts, admitted.input.fifo, requests effects, writes effects)
    ([previous, current], [], [insert], [])
  let queuedIdentity := { identity with createdAt := 600 }
  let deferral : ReceiptMetadata := { deferred := some (opening.wallStamp, "composer_geometry_unavailable") }
  let enqueue := Request.receipt (.insert queuedIdentity .deferred deferral)
  let unopened := { quietTurn reopened 600 opening.wallStamp with submissions := [submission] }
  let (queued, _) ← evaluate "replacement queues only because its editor is unavailable" reopened
    (respond reopened unopened enqueue (.storage .committed))
  let (eligible, _) ← evaluate "open the queued replacement editor" queued
    (observedFrame queued (quietTurn queued 601 opening.wallStamp) 601 frame)
  let selected := { deferral with method := some .profile }
  let begin := Request.receipt (.deferred queuedIdentity .beginAttempt selected)
  let (begun, effects) ← evaluate "old-run uncertainty cannot block queued dispatch" eligible
    (respond eligible (quietTurn eligible 602 opening.wallStamp) begin (.storage .committed))
  expect "replacement begins the queued attempt while preserving the old uncertain row"
    (requests effects, rows begun, begun.input.fifo)
    ([begin], [.uncertain, .inProgress], [current.key])

private def checkLostQueuedReceipt (label : String) (branch : Branch) (index : Nat) : IO Unit := do
  let before ← prefixState label branch index
  let turn ← fixtureItem branch.turns index
  let sent ← fixtureItem turn.replies 0
  let (identity, metadata) ← match sent.request with
    | .receipt (.insert identity .deferred metadata)
    | .receipt (.record identity .ready metadata _) => pure (identity, metadata)
    | _ => throw <| IO.userError s!"{label}: fixture requires a deferred insert or ready requeue"
  let (pending, effects) ← evaluate label before (withResponse turn (.storage (.lostReply true)))
  let receipt ← fixtureItem pending.input.receipts 0
  expect s!"{label}: durable row, identity and deferral survive the lost reply"
    (receipt.identity, receipt.row, receipt.metadata, requests effects) (identity, .ready, metadata, [sent.request])
  let read := Request.receipt (.read identity)
  let observed := Response.receipt (some (identity, .ready)) metadata
  let next := quietTurn pending (turn.now + 1) turn.wallStamp
  let stop := Input.Row.settled .notSubmitted
  let stopped := { metadata with method := none, reason := some "runner_stopped" }
  let settle := Request.receipt (.deferred identity (.settle .ready) stopped)
  let first := pending.occurrence
  let id (occurrence : Nat) : RequestId := ⟨pending.requestChannel, occurrence⟩
  let shutdown : Turn := {
    now := next.now, owner := next.owner, wallStamp := next.wallStamp
    shutdown := true, nativeExit := some (.code 0), cleanupComplete := true
    replies := [⟨id first, read, observed⟩, ⟨id (first + 1), settle, .storage .committed⟩] }
  let (closed, effects) ← evaluate s!"{label}: verified shutdown" pending shutdown
  expect s!"{label}: shutdown confirms and settles before exiting"
    (closed.status, closed.input.receipts, effects)
    (.completed 0, [{ receipt with row := stop, metadata := stopped }],
      [.request (id first) read, .request (id (first + 1)) settle,
        .inputResult receipt.key stop (some "runner_stopped") stopped, .exit 0])
  let (waiting, effects) ← evaluate s!"{label}: durable read temporarily unavailable" pending
    (respond pending next read .noResponse)
  let entry ← fixtureItem waiting.input.entries 0
  expect s!"{label}: unavailable read retains the FIFO head without confirming readiness or writing"
    (requests effects, waiting.input.fifo, waiting.input.receipts, entry.awaitingRead)
    ([read], [receipt.key], [receipt], true)
  let next := quietTurn waiting (next.now + 1) next.wallStamp
  let (recovered, effects) ← evaluate s!"{label}: normal recovery" waiting (respond waiting next read observed)
  let entry ← fixtureItem recovered.input.entries 0
  expect s!"{label}: the exact reread preserves the FIFO head and confirms readiness without writing"
    (requests effects, recovered.input.fifo, recovered.input.receipts, entry.awaitingRead)
    ([read], [receipt.key], [receipt], false)

private def checkSupersedingBeginReread (committed : Bool) : IO Unit := do
  let branch := recoveredBegin committed
  let before ← prefixState "deferred begin needs an exact reread" branch 5
  let old ← fixtureItem before.input.entries 0
  let template ← fixtureItem branch.turns 5
  let menuTurn ← fixtureItem fallbackBeforeEscape.turns 2
  let menu ← fixtureItem menuTurn.ptyReads 0
  let turn := { observedFrame before template 5 menu with drainedAt := none, replies := template.replies }
  let (next, effects) ← evaluate "exact deferred begin reread under a superseding menu" before turn
  let entry ← fixtureItem next.input.entries 0
  let expected := if committed then Input.Row.inProgress else .ready
  expect "reread preserves the same FIFO, payload, identity and durable row"
    (next.input.fifo, entry.payload, entry.identity, entry.current.row)
    (before.input.fifo, old.payload, old.identity, expected)
  expect "exact reread issues only its storage read and no PTY write"
    (requests effects) [.receipt (.read entry.identity)]
  if committed then
    let .pending .restore _ := entry.current.live
      | throw <| IO.userError s!"superseded committed begin must prepare a zero-byte restore (awaitingRead = {entry.awaitingRead})"
    expect "superseded committed begin consumes the exact acknowledgment" entry.awaitingRead false
  else
    let .queued := entry.current.live
      | throw <| IO.userError "superseded uncommitted begin must resume queued"
    expect "superseded uncommitted begin releases the old attempt budget" entry.deferredAttemptStarted false

private def checkRestoredBudget : IO Unit := do
  let branch := recoveredBegin true
  let armed ← prefixState "confirmed deferred begin before the first write" branch 6
  let original ← fixtureItem armed.input.entries 0
  let menuTurn ← fixtureItem fallbackBeforeEscape.turns 2
  let menu ← fixtureItem menuTurn.ptyReads 0
  let stamp := menuTurn.wallStamp
  let blocked := observedFrame armed (quietTurn armed 6 stamp) 6 menu
  let (restoring, effects) ← evaluate "superseding menu after begin confirmation" armed blocked
  expect "pre-write restore preparation sends no input" (requests effects) []
  let metadata := { original.metadata with method := none, reason := none }
  let restore := Request.receipt (.deferred original.identity .restore metadata)
  let (committed, _) ← evaluate "commit the restoration of the same row" restoring
    (respond restoring (quietTurn restoring 7 stamp) restore (.storage .committed))
  let read := Request.receipt (.read original.identity)
  let (ready, _) ← evaluate "confirm the exact restored ready row" committed
    (respond committed (quietTurn committed 8 stamp) read (.receipt (some (original.identity, .ready)) metadata))
  let afterDeadline := original.deadline + 1
  let (waiting, effects) ← evaluate "restored payload waits past the abandoned deadline" ready
    (quietTurn ready afterDeadline stamp)
  let retained ← fixtureItem waiting.input.entries 0
  let .queued := retained.current.live
    | throw <| IO.userError s!"restored input must still be queued after its abandoned deadline (reason = {repr retained.finishReason})"
  expect "waiting preserves ready metadata, payload and FIFO without issuing storage or PTY requests"
    (waiting.input.fifo, retained.payload, retained.current.row, retained.metadata, requests effects)
    (ready.input.fifo, original.payload, .ready, metadata, [])
  expect "confirmed restore resets the elapsed attempt budget" retained.deferredAttemptStarted false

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
  let turn := { quietTurn confirmed 609 stamp with housekeeping := some (queueSweep confirmed stamp true) }
  let (resumed, effects) ← evaluate "write the follower after reconciliation and retirement" confirmed
    (respond confirmed turn (.ptyWrite write) (.write (.accepted literal.length)))
  expect "only the unblocked follower writes" (writes effects) [literal]
  expect "follower service preserves the settled head" (resumed.input.receipts.head?.map (·.row)) (some settlement)

private def checkQueuedReconciliation : IO Unit := do
  let ready ← prefixState "reconciliation of a ready FIFO head" commonQueue 2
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
  let stopped := Input.Row.settled .notSubmitted
  let metadata := { follower.metadata with method := none, reason := some "runner_stopped" }
  let cancel : Request := .receipt (.deferred follower.identity (.settle .ready) metadata)
  let shutdown : Turn := {
    now := 3, owner := turn.owner, wallStamp := stamp
    shutdown := true, nativeExit := some (.code 0), cleanupComplete := true }
  let (finished, effects) ← evaluate "shutdown after explicit queue cancellation" settled
    (respond settled shutdown cancel (.storage .committed))
  expect "shutdown publishes only the automatically stopped follower" (publications effects)
    [.inputResult follower.key stopped (some "runner_stopped") metadata]
  expect "shutdown retains explicit cancellation metadata" finished.input.receipts
    [{ head with row := stopped }, { follower with row := stopped, metadata := metadata }]

private def checkOrderlyShutdown : IO Unit := do
  let opening ← fixtureItem commonQueue.turns 0
  let queued ← prefixState "shutdown with an ordinary FIFO" commonQueue 2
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
  let branch := recoveredBegin committed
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

private def checkVerifiedCommitCutoff : IO Unit := do
  let fixture := Runner.VerifiedSubmit.scenarioCase .prompt .accepted
  let index := fixture.turns.length - 2
  let (pending, _) ← succeed "verified submission awaits its corroborating evaluation"
    (Runner.run fixture.start (fixture.turns.take index))
  let corroborating ← fixtureItem fixture.turns index
  let entry ← fixtureItem pending.input.entries 0
  let some verification := entry.verification
    | throw <| IO.userError "verified submission requires a cutoff"
  for (label, commitAt, accepts) in [
      ("acceptance before cutoff", verification.cutoff - 1, true),
      ("commit exactly at cutoff", verification.cutoff, false)] do
    let turn := { corroborating with
      submissionCommitAt := some commitAt
      replies := if accepts then corroborating.replies else [] }
    let (after, emitted) ← evaluate label pending turn
    let records := (requests emitted).filter fun
      | .receipt (.record _ .accepted _) => true
      | _ => false
    expect s!"{label}: durable receipt" (rows after) [if accepts then .accepted else .inProgress]
    expect s!"{label}: acceptance storage requests" records.length (if accepts then 1 else 0)
    expect s!"{label}: acceptance reports" (publications emitted).length (if accepts then 1 else 0)
    expect s!"{label}: native input is already submitted" (writes emitted) []

#eval checkVerifiedCommitCutoff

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
#eval checkFallbackSubmittedQuery
#eval checkMalformedReceiptQuery
#eval checkOtherRunUnresolved
#eval checkLostQueuedReceipt "lost deferred insertion" commonQueue 0
#eval checkLostQueuedReceipt "lost zero-byte requeue" fallbackBeforeEscape 2
#eval checkSupersedingBeginReread false
#eval checkSupersedingBeginReread true
#eval checkRestoredBudget
#eval checkQueuedPlainLimit
#eval checkLostReadySweepCancellation
#eval checkUnresolvedDeferredAdmission
#eval checkDeferredFirstTarget false
#eval checkDeferredFirstTarget true
#eval checkReceiptCapacity
