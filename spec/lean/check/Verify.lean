import Spec

open Lean

private def checkAxioms (name : Name) : CoreM Unit := do
  for dependency in ← collectAxioms name do
    unless [`propext, `Classical.choice, `Quot.sound].contains dependency do
      throwError "{name} depends on forbidden axiom {dependency}"

private def checkTheorem (name : Name) (statement : Syntax) : Elab.Term.TermElabM Unit := do
  let some declaration := (← getEnv).find? name
    | throwError "missing required theorem {name}"
  unless declaration.isTheorem do
    throwError "expected a theorem at {name}"
  let expected ← Elab.Term.elabTermEnsuringType statement (some (mkSort .zero))
  Elab.Term.synthesizeSyntheticMVarsNoPostponing
  let expected ← instantiateMVars expected
  if expected.hasMVar || expected.hasFVar then
    throwError "expected a closed proposition for {name}: {expected}"
  unless ← Meta.withTransparency .all (Meta.isDefEq declaration.type expected) do
    throwError "{name} has a different type\nexpected: {expected}\nactual: {declaration.type}"
  unless (← labelled `spec_entry).contains name do
    throwError "{name} is missing the spec_entry label"

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runtime.rejectsChangedEffects (← `(
    ∀ {scenario : Runtime.Scenario} {state : Runtime.State} {turns : List Runtime.Turn}
      {observed altered : Runtime.Observation},
      Runtime.Accepts scenario state turns observed →
      altered.effects ≠ observed.effects → ¬ Runtime.Accepts scenario state turns altered))
  checkTheorem `Runtime.noTurnsAfterCompletion (← `(
    ∀ (scenario : Runtime.Scenario) (state : Runtime.State) (result : Runtime.Completion),
      state.phase = .done result → ∀ (turn : Runtime.Turn) (after : Runtime.State)
        (effects : List Runtime.Effect), Runtime.step scenario state turn ≠ .ok (after, effects)))
  checkTheorem `Runner.Checked.run_checked (← `(
    ∀ {initial final : Runner.Checked.State} {turns : List Runner.Checked.Turn}
      {effects : List Runner.Effect} {steps : List Runner.Planning.StepView},
      Runner.Checked.run initial turns = .ok (final, effects, steps) →
      Runner.Planning.run initial.planning (turns.map Prod.fst) = .ok (final.planning, effects, steps) ∧
      Runner.WriteBoundary.replay initial.planning.runner initial.ledger turns =
        .ok ⟨final.planning.runner, effects, final.ledger⟩))
  checkTheorem `Runner.WriteBoundary.checkTurn_validated (← `(
    ∀ {ledger : Runner.WriteBoundary.Ledger} {before : Runner.State} {turn : Runner.Turn}
      {receipts : List Runner.WriteBoundary.Receipt} {checked : Runner.WriteBoundary.CheckedTurn},
      Runner.WriteBoundary.checkTurn ledger before turn receipts = .ok checked →
      Runner.step before turn checked.effects checked.state ∧
        (Runner.WriteBoundary.issued before turn).map Runner.WriteBoundary.Issue.effect =
          checked.effects.filter Runner.WriteBoundary.notificationEffect ∧
        Runner.WriteBoundary.ValidatedIssues turn (Runner.WriteBoundary.issued before turn) receipts))

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Layout.admission (← `(
    ∀ (height count slot : Nat), 0 < count →
      ((count ≤ 8 ∧ height / count ≥ slot) ↔ (count ≤ 8 ∧ count * slot ≤ height))))
  checkTheorem `Layout.canAdmit_iff (← `(
    ∀ (overflow : Bool) (height residents slot : Nat),
      Layout.canAdmit overflow height residents slot = true ↔
        Layout.admits overflow height residents slot))
  checkTheorem `Layout.firstOverflow (← `(
    ∀ (height slot : Nat), Layout.admits true height 0 slot))
  checkTheorem `Layout.fullColumn (← `(
    ∀ (overflow : Bool) (height slot : Nat), ¬ Layout.admits overflow height 8 slot))

open Messaging in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Messaging.reservation_unique (← `(
    ∀ {db recipient id reservation live history},
      Reachable recipient history db live → Reserved db id reservation → Only db id))
  checkTheorem `Messaging.reserved_progress (← `(
    ∀ {db recipient id reservation live history},
      Reachable recipient history db live → Reserved db id reservation →
        Reservation.written reservation < Reservation.total reservation))
  checkTheorem `Messaging.reserved_head (← `(
    ∀ {db recipient id reservation live history},
      Reachable recipient history db live → Reserved db id reservation → Select db (some id)))
  checkTheorem `Messaging.selection_unique (← `(
    ∀ {db} {first second : Option Nat}, Select db first → Select db second → first = second))
  checkTheorem `Messaging.insert_preserves_head (← `(
    ∀ {db recipient id freshId reservation live history},
      Reachable recipient history db live → Reserved db id reservation →
        db freshId = none → ∀ (rank : Int), Select (put db freshId ⟨rank, .queued, none⟩) (some id)))
  checkTheorem `Messaging.terminal_excluded (← `(
    ∀ {db id} {row : Row}, db id = some row → row.status ≠ .queued → ¬ Select db (some id)))
  checkTheorem `Messaging.at_most_one_attempt (← `(
    ∀ {db recipient live history},
      Reachable recipient history db live → ∀ (id part : Nat), attempts id part history ≤ 1))
  checkTheorem `Messaging.sent_delivered (← `(
    ∀ {db recipient id createdAt live history reservation},
      Reachable recipient history db live → db id = some ⟨createdAt, .sent, reservation⟩ →
        reservation = none ∧ SentEvidence history id))
  checkTheorem `Messaging.multipart_crash_retirement (← `(
    let initialPlan : Plan := ⟨2, 3, 1, ⟨2, 0, 10⟩⟩
    let finalPlan : Plan := ⟨2, 3, 1, ⟨2, 1, 10⟩⟩
    let reservedRows := put (fun _ => none) 1 ⟨5, .queued, some finalPlan.reservation⟩
    ∃ history db, Reachable 2 history reservedRows (.pending finalPlan 15) ∧
      Reachable 2 (.retire .confirmed :: .crash :: .contention :: history) db .down ∧
      db 1 = some ⟨5, .uncertain, none⟩ ∧ Event.account initialPlan .confirmed ∈ history ∧
      Delivered history 1 2 ∧ attempts 1 1 history = 1 ∧ attempts 1 2 history = 1))

open Input in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Input.atMostOneAttempt (← `(
    ∀ {identity target events}, Trace identity (initial identity) events target → attempts events ≤ 1))
  checkTheorem `Input.settledContinuation (← `(
    ∀ {identity} {source target : State} {events disposition} {history : List Event},
      Trace identity (initial identity) history source → source.row = .settled disposition →
      Trace identity source events target →
      target.row = .settled disposition ∧ target.live.permit = false ∧
        ∀ event ∈ events, event.grantsOrWrites = false))
  checkTheorem `Input.lostImmediateAck (← `(
    ∀ (identity : Identity),
      let events : List Event := [.lostInsert .immediate true, .existing identity .inProgress]
      Trace identity (initial identity) events (owned identity .inProgress .empty) ∧
        attempts events = 0))
  checkTheorem `Input.lostBeginBeforeExpiry (← `(
    ∀ (identity : Identity),
      Trace identity (initial identity)
        ([.enqueue, .retain .beginAttempt, .lostAck .beginAttempt, .unavailable] ++
          [.confirmBegin, .firstBytes 1])
        (owned identity .inProgress (.writing 5 1))))
  checkTheorem `Input.lostBeginAtExpiry (← `(
    ∀ (identity : Identity),
      Trace identity (initial identity)
        ([.enqueue, .retain .beginAttempt, .lostAck .beginAttempt, .unavailable] ++
          [.expire, .lostAck (.settle .inProgress), .publish])
        (owned identity (.settled .notSubmitted) .cached)))
  checkTheorem `Input.lostSourceBeforeExpiry (← `(
    ∀ (identity : Identity),
      Trace identity (initial identity)
        ([.enqueue, .retain .beginAttempt, .lostSource .beginAttempt, .unavailable] ++
          [.commit .beginAttempt, .confirmBegin, .firstBytes 1])
        (owned identity .inProgress (.writing 5 1))))
  checkTheorem `Input.lostSourceAtExpiry (← `(
    ∀ (identity : Identity),
      Trace identity (initial identity)
        ([.enqueue, .retain .beginAttempt, .lostSource .beginAttempt, .unavailable] ++
          [.expire, .commit (.settle .ready), .publish])
        (owned identity (.settled .notSubmitted) .cached)))
  checkTheorem `Input.zeroByteRetry (← `(
    ∀ (identity : Identity),
      let events : List Event :=
        [.enqueue, .retain .beginAttempt, .commit .beginAttempt, .confirmBegin, .zeroWrite,
         .retain .restore, .lostAck .restore, .confirmRestore, .retain .beginAttempt,
         .rollback .beginAttempt, .commit .beginAttempt, .confirmBegin,
         .firstBytes 2, .suffix 1, .accepted]
      Trace identity (initial identity) events (owned identity .accepted (.stopped (.positive 3))) ∧
        attempts events = 1))
  checkTheorem `Input.interruptedWrite (← `(
    ∀ (identity : Identity),
      let stopped := owned identity .inProgress (.stopped (.positive 1))
      Trace identity (initial identity)
        [.immediateInsert, .firstBytes 1, .interrupt, .bookkeepingFailed] stopped ∧
      Trace identity stopped [.reconcile .abandonedUncertain, .retire, .reconcile .abandonedUncertain]
        (owned identity (.settled .abandonedUncertain) .empty) ∧
      Trace identity stopped [.crash, .existing identity .inProgress] ⟨.inProgress, .empty, none⟩))

private def expectDecision [BEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual == expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def expectExact [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def expectSuccess [DecidableEq α] [Repr α] [Repr ε] (label : String)
    (actual : Except ε α) (expected : α) : IO Unit := do
  match actual with
  | .ok result => expectExact label result expected
  | .error cause => throw <| IO.userError s!"{label}: expected {repr expected}, got error {repr cause}"

private def checkLayout : IO Unit := do
  for (label, actual, expected) in [
      ("eighth pane", Layout.canAdmit false 135 7 15, true),
      ("ninth pane", Layout.canAdmit false 135 8 15, false),
      ("first pane in a short overflow column", Layout.canAdmit true 10 0 16, true),
      ("first pane in a short regular column", Layout.canAdmit false 10 0 16, false)] do
    expectDecision s!"Layout.canAdmit: {label}" actual expected
  expectDecision "Layout.slotRows: tmux editor floor and pane chrome"
    (Layout.slotRows .tmux (some 10)) 15
  expectDecision "Layout.slotRows: herdr editor floor and pane chrome"
    (Layout.slotRows .herdr none) 16
  let director : Layout.Window := ⟨0, "director-id", "director", 30, [], [some 14]⟩
  let overflow : Layout.Window := ⟨2, "overflow-id", "overflow", 10, [], []⟩
  let windows : List (Except String Layout.Window) := [.ok director, .ok overflow]
  expectSuccess "Layout.chooseSlot: first member in an empty overflow column"
    (Layout.chooseSlot 5 4 .tmux (some 20) windows) (.existing overflow .left)
  expectSuccess "Layout.chooseSlot: next ordinal when the director column is too short"
    (Layout.chooseSlot 5 4 .tmux (some 20) [.ok director] :
      Except (Layout.SlotError String) Layout.SlotChoice)
    (.newWindow 5 "cafleet-5-5" .left)

#eval checkLayout

private def checkInputAttempts : IO Unit := do
  expectDecision "Input.attempts: zero-byte write before possible unrecorded I/O"
    (Input.attempts [.immediateInsert, .zeroWrite, .unknownWrite, .bookkeepingFailed]) 1
  expectDecision "Input.attempts: suffix of an existing positive attempt"
    (Input.attempts [.immediateInsert, .firstBytes 2, .suffix 1, .accepted]) 1
  expectDecision "Input.attempts: known zero-byte write"
    (Input.attempts [.immediateInsert, .zeroWrite, .stopImmediate]) 0

#eval checkInputAttempts

private def deferredHead (now : Nat) : Input.Check :=
  ⟨⟨1, "operation", 2, .prompt, "digest", 3, 4, 5⟩,
    now, true, true, true, true, true, true, true⟩

example :
    let check := deferredHead 4
    let identity := check.observed
    Input.Step identity (Input.owned identity .ready .queued) (.retain .beginAttempt)
      (Input.owned identity .ready (.pending .beginAttempt 5)) := by
  exact .beginAttempt rfl ⟨⟨rfl, rfl⟩, by decide, rfl, rfl⟩

example : ¬ (deferredHead 5).writable (deferredHead 5).observed 5 := by
  simp [Input.Check.writable, deferredHead]

example : ¬ ({ deferredHead 4 with eligible := false } : Input.Check).writable
    (deferredHead 4).observed 5 := by
  simp [Input.Check.writable, deferredHead]

open Terminal in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Terminal.validCell_iff (← `(
    ∀ (rows cols row col : Nat), validCell rows cols row col = true ↔ row < rows ∧ col < cols))
  checkTheorem `Terminal.cell_at_pending_wrap (← `(
    ∀ (frame : Snapshot) (row : Nat), cell frame row frame.cols = none))
  checkTheorem `Terminal.pendingWrap_at_last_column (← `(
    ∀ (cols width : Nat), 0 < width → pendingWrap cols cols width = true))
  checkTheorem `Terminal.no_wrap_when_glyph_fits (← `(
    ∀ (cols col width : Nat), col + width ≤ cols → pendingWrap cols col width = false))
  checkTheorem `Terminal.feedFinal_eq (← `(
    ∀ (state : State) (bytes : ByteArray), feedFinal state bytes = (feed state bytes).1))

open Cli in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Cli.database_leaf_precedence (← `(
    ∀ (root group : Option String) (leaf : String),
      DatabaseOptions.select ⟨root, group, some leaf⟩ = some leaf))
  checkTheorem `Cli.database_group_precedence (← `(
    ∀ (root : Option String) (group : String),
      DatabaseOptions.select ⟨root, some group, none⟩ = some group))
  checkTheorem `Cli.database_root_precedence (← `(
    ∀ (root : Option String), DatabaseOptions.select ⟨root, none, none⟩ = root))
  checkTheorem `Cli.database_duplicate_rejected (← `(
    ∀ (original : DatabaseOptions) (level : Cli.Level) (first second : String) (updated : DatabaseOptions),
      original.add level first = some updated → updated.add level second = none))

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Cli.Doctor.sampleFresh_inclusive (← `(
    ∀ (now : Int) (stamp : String), Storage.parseAgeTimestamp stamp = .ok (now - 5000000000) →
      Cli.Doctor.sampleFresh now stamp = .ok true))

open Config in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Config.remaining_at_deadline (← `(
    ∀ (deadline : Nat), remaining deadline deadline = .error "operation exceeded its deadline"))
  checkTheorem `Config.boundedWait_le_limit (← `(
    ∀ (deadline now limit budget : Nat), boundedWait deadline now limit = .ok budget → budget ≤ limit))
  checkTheorem `Config.explicit_database_skips_home (← `(
    ∀ (environment : Config.Environment) (version url : String),
      selectDatabase environment version (some url) = .ok ⟨url, true⟩))

open Lifecycle in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Lifecycle.missingLockPreservesUnverifiedOwner (← `(
    ∀ (evidence : RecoveryEvidence), evidence.databaseRunAndPlacementMatch = true →
      (evidence.status.terminal && evidence.cleanupComplete) = false →
      evidence.ownerVerifiedTerminated = false → recoveryAction evidence = .ok .liveOrUnreachable))
  checkTheorem `Lifecycle.startRequiresPublishedPlacement (← `(
    ∀ (phase : CreationPhase) (now deadline epoch : Nat),
      advanceCreation phase .startFrame now deadline epoch = .ok .startSent → phase = .published))

open Evidence.Screens in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Evidence.Screens.pendingWrapCoordinate (← `(
    ∀ {cols : Nat}, within 0 cols (toJson cols) = .ok cols))
  checkTheorem `Evidence.Screens.pendingWrapNotCell (← `(
    ∀ (col cols : Nat), col = cols → ¬ col < cols))

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Evidence.check_iff_accepts (← `(
    ∀ (vectors : String) (screens : List (String × String)) (observed : Nat × Nat),
      Evidence.check vectors screens = .ok observed ↔ Evidence.Accepts vectors screens observed))

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Conformance.runner_iff (← `(
    ∀ (invocation : Runner.Scenario) (start : Runner.Checked.State) (turns : List Runner.Checked.Turn)
      (observed : Runner.Observation),
      Conformance.Accepts (.runner invocation) (.runner start) (turns.map Conformance.Turn.runner)
        (.runner observed) ↔ Runner.Checked.Accepts invocation start turns observed))
  checkTheorem `Conformance.runner_check_iff (← `(
    ∀ (invocation : Runner.Scenario) (start : Runner.Checked.State) (turns : List Runner.Checked.Turn)
      (observed : Runner.Observation),
      Runner.Checked.Reachable start →
      (Runner.Checked.check invocation start turns observed = .ok () ↔
        Conformance.Accepts (.runner invocation) (.runner start) (turns.map Conformance.Turn.runner)
          (.runner observed))))
  checkTheorem `Conformance.runner_history (← `(
    ∀ {invocation : Runner.Scenario} {start : Runner.Checked.State} {turns : List Runner.Checked.Turn}
      {observed : Runner.Observation},
      Conformance.Accepts (.runner invocation) (.runner start) (turns.map Conformance.Turn.runner)
        (.runner observed) →
      ∃ final, Runner.Trace start.planning.runner (turns.map Prod.fst) observed.effects final ∧
        (∃ prior effects, Runner.Reachable prior effects final) ∧
        observed.visible = final.visible ∧ observed.status = final.status))
  checkTheorem `Conformance.runner_rejects_changed_effects (← `(
    ∀ {invocation : Runner.Scenario} {start : Runner.Checked.State} {turns : List Runner.Checked.Turn}
      {observed altered : Runner.Observation},
      Conformance.Accepts (.runner invocation) (.runner start) (turns.map Conformance.Turn.runner)
        (.runner observed) → altered.effects ≠ observed.effects →
      ¬ Conformance.Accepts (.runner invocation) (.runner start) (turns.map Conformance.Turn.runner)
        (.runner altered)))
  checkTheorem `Runner.step_exists (← `(
    ∀ (state : Runner.State) (turn : Runner.Turn),
      Runner.Admissible state turn → ∃ next effects, Runner.step state turn effects next))
  checkTheorem `Runner.shutdownOrdinary_occurrence (← `(
    ∀ (state : Runner.State) (turn : Runner.Turn),
      state.occurrence ≤ (Runner.shutdownOrdinary state turn).occurrence))
  checkTheorem `Runner.pending_accounting_due (← `(
    ∀ (state : Runner.State) (turn : Runner.Turn) (due : Runner.Due) (pending : Runner.Accounting),
      state.pending = some pending → due.regular = true → turn.owner = .verified state.scenario.owner →
      pending.owner = state.scenario.owner → state.fenced = false → state.status = .running →
      turn.shutdown = false →
      ∃ next rest,
        Runner.servicePending state turn due = (next, .request state.nextId (.account pending 0) :: rest)))
  checkTheorem `Runner.pending_accounting_evaluate (← `(
    ∀ {effects : List Runner.Effect} {next : Runner.State}
      (state : Runner.State) (turn : Runner.Turn) (pending : Runner.Accounting),
      state.pending = some pending → (Runner.entryDue state turn).regular = true →
      turn.owner = .verified state.scenario.owner → pending.owner = state.scenario.owner →
      state.fenced = false → state.status = .running → turn.shutdown = false →
      (Runner.prepareTransport state turn).1.processLost = false →
      (Runner.prepareInbox (Runner.prepareTransport state turn).1 turn).state.processLost = false →
      Runner.step state turn effects next →
      ∃ id, Runner.Effect.request id (.account pending 0) ∈ effects))
  checkTheorem `Runner.pending_accounting_exact (← `(
    ∀ {effects : List Runner.Effect} {next : Runner.State}
      (state : Runner.State) (turn : Runner.Turn) (pending : Runner.Accounting),
      state.pending = some pending → (Runner.entryDue state turn).regular = true →
      turn.owner = .verified state.scenario.owner → pending.owner = state.scenario.owner →
      state.fenced = false → state.status = .running → turn.shutdown = false →
      (Runner.prepareTransport state turn).1.processLost = false →
      (Runner.prepareInbox (Runner.prepareTransport state turn).1 turn).state.processLost = false →
      Runner.step state turn effects next →
      ∃ id, effects.filter (fun effect => match effect with
        | .request _ (.account _ 0) => true
        | _ => false) = [.request id (.account pending 0)]))
  checkTheorem `Runner.Witness.pendingAccounting_start (← `(
    ∀ (role : Runner.Role), Runner.Reachable [] [] (Runner.Witness.pendingAccounting role).start))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.verify_at_cutoff (← `(
    ∀ (verification : Verification) (acquiredAt outputSeq : Nat) (comparison : ComposerComparison),
      verifySubmit verification acquiredAt verification.cutoff outputSeq comparison = .submitUnconfirmed))
  checkTheorem `Runner.submit_margin_boundary (← `(
    ∀ (now : Nat),
      submitHasMargin now (now + 2250) = true ∧ submitHasMargin now (now + 2249) = false))

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Detector.submit_at_reserve (← `(
    ∀ (now : Nat), Detector.maySubmit now (now + 2250) true = true))
  checkTheorem `Detector.submit_below_reserve (← `(
    ∀ (now expiry : Nat), expiry < now + 2250 → Detector.maySubmit now expiry true = false))

open Permission in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Permission.atMostOneAttempt (← `(
    ∀ {source : State} {actions effects} {target : State},
      Trace source actions effects target → attemptCount source.consumed effects ≤ 1))
  checkTheorem `Permission.afterProgress (← `(
    ∀ {source : State} {actions effects} {target : State},
      Trace source actions effects target → source.consumed = true →
      target.consumed = true ∧ attemptCount source.consumed effects = 0))
  checkTheorem `Permission.replay_trace (← `(
    ∀ (source : State) (actions : List Action),
      Trace source actions (replay source actions).2 (replay source actions).1))
  checkTheorem `Permission.trace_replay (← `(
    ∀ {source : State} {actions effects} {target : State},
      Trace source actions effects target → replay source actions = (target, effects)))
  checkTheorem `Permission.secondAnswerRefused (← `(
    ∀ (state : State) (response : Response) (live : Observation) (now deadline : Nat),
      now < deadline → fixedResponse state response = true →
      response.interaction = state.association.interaction → state.consumed = true →
      let outcome := step state (.respond response live now deadline)
      outcome.1.attempt = state.attempt ∧ outcome.2 =
        [.reply .rejected .zeroBytes (some live.outputSeq) (some "an answer was already sent for this episode")]))
  checkTheorem `Permission.staleTokenRefused (← `(
    ∀ {binding : Issued} (state : State) (response : Response) (live : Observation) (now deadline : Nat),
      now < deadline → fixedResponse state response = true → state.consumed = false →
      response.owner = state.association.owner → live.blocker = none →
      (observe state live).issued = some binding → response.token ≠ binding.token →
      let outcome := step state (.respond response live now deadline)
      outcome.1.attempt = state.attempt ∧
        outcome.2 = [.error "permission response token identity changed"]))
  checkTheorem `Permission.unrelatedResultIgnored (← `(
    ∀ {attempt : Attempt} (state : State) (request : WriteRequest) (result : Result),
      state.attempt = some attempt → attempt.pending ≠ some request →
      step state (.complete request result) = (state, [.error "permission syscall request mismatch"])))
  checkTheorem `Permission.pairedFocusGate (← `(
    let allowed := (replay (initial Check.association) Check.matchingFocus).2
    let rejected := (replay (initial Check.association) Check.mismatchedFocus).2
    Check.requestBytes allowed = [[104], [13]] ∧ Check.replies allowed = [(.accepted, .submitted, none)] ∧
    Check.requestBytes rejected = [[104]] ∧
      Check.replies rejected = [(.uncertain, .«partial», some "write_failed")]))
  checkTheorem `Permission.pairedZeroRetry (← `(
    let allowed := (replay (initial Check.association) Check.freshRetry).2
    let rejected := (replay (initial Check.association) Check.invalidatedRetry).2
    Check.requestBytes allowed = [[121], [13], [13]] ∧
    Check.replies allowed = [(.accepted, .submitted, none)] ∧ Check.requestBytes rejected = [[121], [13]] ∧
    Check.replies rejected = [(.uncertain, .«partial», some "manual_input")] ∧
    allowed.flatten.flatMap Effect.acceptedBytes = [121, 13] ∧
    rejected.flatten.flatMap Effect.acceptedBytes = [121] ∧
    attemptCount false allowed = 1 ∧ attemptCount false rejected = 1))
  checkTheorem `Permission.unknownWriteCounts (← `(
    let effects := (replay (initial Check.association) Check.unknownThenRepeat).2
    Check.requestBytes effects = [[121]] ∧ attemptCount false effects = 1 ∧ Check.replies effects =
      [(.uncertain, .unknown, some "write_failed"),
       (.rejected, .zeroBytes, some "an answer was already sent for this episode")]))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.rolled_back_insertion_unbound (← `(
    ∀ (key : OperationKey) (identity : Input.Identity) (path : Input.Path),
      insertion key identity path .rolledBack = none))
  checkTheorem `Runner.lost_committed_insertion_binds (← `(
    ∀ (key : OperationKey) (identity : Input.Identity) (path : Input.Path),
      insertion key identity path (.lostReply true) = some ⟨key, identity, initialReceipt path, {}⟩))
  checkTheorem `Runner.submit_at_deadline (← `(
    ∀ (active : ActiveWrite) (comparison : ComposerComparison) (locked : Bool) (bytes : List UInt8),
      submitRequest active active.deadline comparison locked bytes = none))
  checkTheorem `Runner.InputService.service_no_account (← `(
    ∀ {state : InputService.State} {context : InputService.Context} {turn : Turn}
      {next : InputService.State} {effects : List Effect} {writes : List WriteRecord},
      InputService.service state context turn = .ok (next, effects, writes) →
      ∀ (id : RequestId) (pending : Accounting) (waitMs : Nat),
        Effect.request id (.account pending waitMs) ∉ effects))
  checkTheorem `Runner.InputService.service_write_requests (← `(
    ∀ {state : InputService.State} {context : InputService.Context} {turn : Turn}
      {next : InputService.State} {effects : List Effect} {writes : List WriteRecord},
      InputService.service state context turn = .ok (next, effects, writes) →
      effects.filterMap (fun effect => match effect with
        | .request id (.ptyWrite write) => some (id, write)
        | _ => none) = writes.map (fun record => (record.requestId, record.request))))
  checkTheorem `Runner.InputService.service_write_authorized (← `(
    ∀ {state : InputService.State} {context : InputService.Context} {turn : Turn}
      {next : InputService.State} {effects : List Effect} {writes : List WriteRecord}
      {write : WriteRequest} {id : RequestId},
      InputService.service state context turn = .ok (next, effects, writes) →
      Effect.request id (.ptyWrite write) ∈ effects → state.authorizes write))
  checkTheorem `Runner.InputService.service_unbound_no_write (← `(
    ∀ {state : InputService.State} {context : InputService.Context} {turn : Turn}
      {next : InputService.State} {effects : List Effect} {writes : List WriteRecord}
      {key : OperationKey} {write : WriteRequest} {inputId : Nat} {id : RequestId},
      InputService.service state context turn = .ok (next, effects, writes) →
      state.entry key = none → write.target = .ordinary key inputId →
      Effect.request id (.ptyWrite write) ∉ effects))
  checkTheorem `Runner.InputService.service_settled_no_write (← `(
    ∀ {state : InputService.State} {context : InputService.Context} {turn : Turn}
      {next : InputService.State} {effects : List Effect} {writes : List WriteRecord}
      {key : OperationKey} {disposition : Input.Disposition} {write : WriteRequest} {inputId : Nat}
      {id : RequestId},
      InputService.service state context turn = .ok (next, effects, writes) →
      (∀ entry ∈ state.entries, entry.key = key → entry.current.row = .settled disposition) →
      write.target = .ordinary key inputId → Effect.request id (.ptyWrite write) ∉ effects))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Multipart.accepted (← `(
    ∀ (admitted : Bool),
      (let fixture := Multipart.scenarioCase admitted
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      let fixture := Multipart.scenarioCase admitted
      Accepts fixture.scenario fixture.start fixture.turns fixture.observation))
  checkTheorem `Runner.Multipart.successor (← `(
    ∀ (admitted : Bool) (next : State) (emitted : List Effect),
      (let fixture := Multipart.scenarioCase admitted
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      Trace (Multipart.scenarioCase admitted).start (Multipart.scenarioCase admitted).turns emitted next →
      emitted = (Multipart.scenarioCase admitted).observation.effects ∧
      next.visible = (Multipart.scenarioCase admitted).observation.visible))

open Runner Runner.VerifiedSubmit in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.VerifiedSubmit.start_reachable (← `(
    ∀ (kind : Input.Kind) (branch : Branch), Reachable [] [] (scenarioCase kind branch).start))
  checkTheorem `Runner.VerifiedSubmit.checked_accepts (← `(
    ∀ (kind : Input.Kind) (branch : Branch),
      (let fixture := scenarioCase kind branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      let fixture := scenarioCase kind branch
      Accepts fixture.scenario fixture.start fixture.turns fixture.observation))
  checkTheorem `Runner.VerifiedSubmit.checked_has_successor (← `(
    ∀ (kind : Input.Kind) (branch : Branch),
      (let fixture := scenarioCase kind branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      let fixture := scenarioCase kind branch
      ∃ next, Trace fixture.start fixture.turns fixture.observation.effects next ∧
        next.visible = fixture.observation.visible ∧ next.status = fixture.observation.status))
  checkTheorem `Runner.VerifiedSubmit.checked_reachable (← `(
    ∀ (kind : Input.Kind) (branch : Branch),
      (let fixture := scenarioCase kind branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      let fixture := scenarioCase kind branch
      ∃ next, Reachable fixture.turns fixture.observation.effects next ∧
        next.visible = fixture.observation.visible ∧ next.status = fixture.observation.status))
  checkTheorem `Runner.VerifiedSubmit.checked_all_successors (← `(
    ∀ {effects : List Effect} {next : State} (kind : Input.Kind) (branch : Branch),
      (let fixture := scenarioCase kind branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      (let fixture := scenarioCase kind branch
       Trace fixture.start fixture.turns effects next) →
      let fixture := scenarioCase kind branch
      effects = fixture.observation.effects ∧
        next.visible = fixture.observation.visible ∧ next.status = fixture.observation.status))
  checkTheorem `Runner.VerifiedSubmit.checked_no_second_enter (← `(
    ∀ {effects : List Effect} {next : State} (kind : Input.Kind) (branch : Branch),
      (let fixture := scenarioCase kind branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      (let fixture := scenarioCase kind branch
       Trace fixture.start fixture.turns effects next) →
      enterCount effects =
        (if branch == .shortMargin || branch == .clientShortMargin || branch == .unlocked then 0 else 1) ∧
        enterCount effects ≤ 1))
  checkTheorem `Runner.VerifiedSubmit.expected_single_enter (← `(
    ∀ (kind : Input.Kind) (branch : Branch),
      enterCount (scenarioCase kind branch).observation.effects =
        (if branch == .shortMargin || branch == .clientShortMargin || branch == .unlocked then 0 else 1)))
  checkTheorem `Runner.VerifiedSubmit.complete_margin (← `(
    ∀ (active : ActiveWrite) (now : Nat) (keys : List UInt8),
      active.offset = active.literal.bytes.length → 0 < active.offset → keys.isEmpty = false →
      submitRequest { active with deadline := now + 2250 } now .complete true keys =
        some ⟨active.target, .submit, active.attempt, 0, keys⟩ ∧
      submitRequest { active with deadline := now + 2249 } now .complete true keys = none))
  checkTheorem `Runner.VerifiedSubmit.bare_corroboration (← `(
    ∀ (cutoff first submittedSeq outputSeq : Nat), first + 50 < cutoff → submittedSeq < outputSeq →
      let saved : Verification := { cutoff, submittedSeq, firstBare := some first }
      verifySubmit saved (first + 49) (first + 49) outputSeq .bare = .wait saved ∧
      verifySubmit saved (first + 50) (first + 50) outputSeq .bare = .accepted ∧
      verifySubmit saved (first + 49) (first + 49) outputSeq .retained =
        .wait { saved with firstBare := none }))
  checkTheorem `Runner.VerifiedSubmit.acquired_before_cutoff (← `(
    ∀ (verification : Verification) (acquiredAt outputSeq : Nat),
      acquiredAt < verification.cutoff → ∀ (comparison : ComposerComparison),
      verifySubmit verification acquiredAt verification.cutoff outputSeq comparison = .submitUnconfirmed))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Crash.multipart_crash_retirement (← `(
    Crash.checkMultipart = .ok () →
    let waitingRow : Storage.MessageRow := { Crash.message with
      previewTotal := 2
      previewWritten := 1
      previewReservedAt := some "2026-02-03T01:02:10+00:00" }
    let records : List WriteRecord := [
      ⟨⟨1, 1⟩, Crash.firstWrite, .accepted Crash.firstWrite.bytes.length⟩,
      ⟨⟨1, 3⟩, ⟨.human, .forward, 3, 0, [13]⟩, .accepted 1⟩,
      ⟨⟨1, 4⟩, Crash.secondWrite, .accepted Crash.secondWrite.bytes.length⟩,
      ⟨⟨1, 6⟩, ⟨.human, .forward, 6, 0, [13]⟩, .accepted 1⟩]
    ∃ pending retired,
      Reachable Crash.multipartBeforeCrash Crash.multipartEffects pending ∧
      Reachable (Crash.multipartBeforeCrash ++ [Crash.shutdownTurn]) (Crash.multipartEffects ++ [.exit 1]) retired ∧
      (pending.queued = [waitingRow] ∧ pending.pending = some Crash.lastAccount ∧
        pending.occupied.any (fun slot => slot.part == ⟨Crash.key, 1, 2⟩ &&
          slot.submittedAt.isSome && slot.savedClear) = true ∧
        pending.messages.any (fun microstep => microstep.action ==
          .account Crash.firstAccount (.accounting (.committed true))) = true ∧
        pending.writes = records ∧
        countAttempts (fun target => target == .message ⟨Crash.key, 1, 1⟩) pending.writes = 1 ∧
        countAttempts (fun target => target == .message ⟨Crash.key, 1, 2⟩) pending.writes = 1 ∧
        retired.queued = [{ Crash.message with
          status := "uncertain"
          statusTimestamp := "2026-02-03T01:02:15+00:00" }] ∧ retired.pending = none ∧
        retired.status = .completed 1 ∧ retired.writes = pending.writes ∧
        Queue.rank [Crash.message.createdAt] 5 Crash.message.createdAt = 5)))
  checkTheorem `Runner.Crash.takeover_zero_recorded_parts (← `(
    Crash.checkTakeover = .ok () →
    let reservedAt := "2026-02-03T01:02:10+00:00"
    let waitingRow : Storage.MessageRow := { Crash.message with
      previewTotal := 2
      previewWritten := 0
      previewReservedAt := some reservedAt }
    ∃ before after,
      Reachable Crash.takeoverBeforeCrash Crash.takeoverEffects before ∧
      Reachable (Crash.takeoverBeforeCrash ++ Crash.takeoverTurns)
        (Crash.takeoverEffects ++ Crash.takeoverResumedEffects) after ∧
      admissible before Crash.unverifiedHandoff = false ∧
      (before.queued = [waitingRow] ∧ before.awaiting = [(⟨1, 1⟩, .ptyWrite Crash.firstWrite)] ∧
        before.writes = [] ∧ after.queued =
          [{ Crash.message with status := "uncertain", statusTimestamp := reservedAt }] ∧ after.awaiting = [] ∧
        after.scenario = Crash.replacement ∧ after.status = .running ∧ after.occupied = none ∧
        after.writes = [⟨⟨1, 1⟩, Crash.firstWrite, .possibleIO⟩] ∧
        countAttempts (fun target => target == .message ⟨Crash.key, 1, 1⟩) after.writes = 1 ∧
        countAttempts (fun target => target == .message ⟨Crash.key, 1, 2⟩) after.writes = 0)))

deriving instance DecidableEq, Repr for Messaging.Reservation, Messaging.Status, Messaging.Row,
  Messaging.Plan, Messaging.Live, Messaging.Ack, Messaging.Failure, Messaging.Event

open Runner in
private def checkMultipartProjection : IO Unit := do
  let .ok start := create Crash.scenario
    | throw <| IO.userError "Runner.Crash: cannot create the multipart runner"
  let (pending, _) ← match Runner.run start Crash.multipartBeforeCrash with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Crash: multipart prefix: {cause}"
  let (retired, _) ← match Runner.run pending [Crash.shutdownTurn] with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Crash: multipart retirement: {cause}"
  let owner := Crash.scenario.owner
  let projection : MessageProjection := {
    key := Crash.key
    creationTimestamps := ["2026-02-03T01:02:05+00:00"]
    ownerGenerations := [1, 2, 3].map (fun epoch => { owner with epoch }) ++ [owner]
    creationShift := 5
    reservationTime := Queue.rank ["2026-02-03T01:02:10+00:00"] 10
    completionTime := fun stamp =>
      12 + 3 * Queue.rank ["2026-02-03T01:02:12+00:00", "2026-02-03T01:02:15+00:00"] 0 stamp }
  let first : Messaging.Plan := ⟨2, 3, 1, ⟨2, 0, 10⟩⟩
  let second : Messaging.Plan := ⟨2, 3, 1, ⟨2, 1, 10⟩⟩
  let before := projection.view pending
  let after := projection.view retired
  expectExact "Runner.Crash projection: pending row retains its reservation and creation rank"
    (before.rows 1) (some ⟨5, .queued, some ⟨2, 1, 10⟩⟩)
  expectExact "Runner.Crash projection: retired row preserves its creation rank"
    (after.rows 1) (some ⟨5, .uncertain, none⟩)
  expectExact "Runner.Crash projection: live state moves from pending part two to down"
    (before.live, after.live) (.pending second 15, .down)
  let completions := pending.messages.filterMap fun entry =>
    match entry.action with
    | .complete _ => some (projection.microstepView entry true).live
    | _ => none
  expectExact "Runner.Crash projection: part completions preserve distinct times"
    completions [.pending first 12, .pending second 15]
  let events : List Messaging.Event :=
    [.contention, .contention, .complete 1 2, .write 1 2, .account first .confirmed,
      .complete 1 1, .write 1 1, .reserve first .confirmed, .insert 1 5 .confirmed]
  expectExact "Runner.Crash projection: exact pending message events" (projection.events pending) events
  expectExact "Runner.Crash projection: retirement follows both part attempts"
    (projection.events retired) (.retire .confirmed :: events)
  for state in [pending, retired] do
    let observed := projection.events state
    expectExact "Runner.Crash projection: one attempt for each part"
      (Messaging.attempts 1 1 observed, Messaging.attempts 1 2 observed) (1, 1)

private def checkCrashTimes : IO Unit := do
  expectSuccess "Runner.Crash: multipart retirement certificate" Runner.Crash.checkMultipart ()
  expectSuccess "Runner.Crash: zero-recorded-part takeover certificate" Runner.Crash.checkTakeover ()
  checkMultipartProjection
  let first := Runner.Crash.firstAccount
  let last := Runner.Crash.lastAccount
  expectDecision "Runner.Crash: fixed creation time" Runner.Crash.message.createdAt "2026-02-03T01:02:05+00:00"
  expectDecision "Runner.Crash: shared reservation time"
    (first.reservation.reservedAt, last.reservation.reservedAt)
    ("2026-02-03T01:02:10+00:00", "2026-02-03T01:02:10+00:00")
  expectDecision "Runner.Crash: independent completion times"
    (first.completedAt, last.completedAt) ("2026-02-03T01:02:12+00:00", "2026-02-03T01:02:15+00:00")
  let requests (effects : List Runner.Effect) := effects.filterMap fun
    | .request id request => some (id, request)
    | _ => none
  let reserve := Runner.Request.reserve Runner.Crash.scenario.owner Runner.Crash.initialReservation
  let firstWrite := Runner.Request.ptyWrite Runner.Crash.firstWrite
  let secondWrite := Runner.Request.ptyWrite Runner.Crash.secondWrite
  let manual (occurrence : Nat) : Runner.Request := .ptyWrite ⟨.human, .forward, occurrence, 0, [13]⟩
  expectExact "Runner.Crash: reserve, literal, accounting, and manual Enter request order"
    (requests Runner.Crash.multipartEffects)
    [(⟨1, 0⟩, reserve), (⟨1, 1⟩, firstWrite), (⟨1, 2⟩, .account first 0),
     (⟨1, 3⟩, manual 3), (⟨1, 4⟩, secondWrite), (⟨1, 5⟩, .account last 0),
     (⟨1, 6⟩, manual 6), (⟨1, 7⟩, .account last 0)]
  expectExact "Runner.Crash: only reserve and the unresolved write precede takeover"
    (requests Runner.Crash.takeoverEffects) [(⟨1, 0⟩, reserve), (⟨1, 1⟩, firstWrite)]
  expectExact "Runner.Crash: replacement does not issue another write or accounting request"
    (requests Runner.Crash.takeoverResumedEffects) []
  let .ok start := Runner.create Runner.Crash.scenario
    | throw <| IO.userError "Runner.Crash: multipart scenario did not initialize"
  let .ok (before, _) := Runner.run start Runner.Crash.multipartBeforeCrash
    | throw <| IO.userError "Runner.Crash: multipart replay did not reach pending accounting"
  let reopen : Runner.Turn := {
    now := 300, service := false, owner := .verified Runner.Crash.replacement.owner,
    priorOwner := .absent, reopen := some Runner.Crash.replacement, wallStamp := "2026-02-03T01:02:16+00:00" }
  let .ok (after, effects) := Runner.run before [reopen]
    | throw <| IO.userError "Runner.Crash: replacement did not accept the service-disabled reopen"
  expectDecision "Runner.Crash: takeover retires the partly written head at the durable reservation time"
    after.queued [Runner.Crash.retiredRow "2026-02-03T01:02:10+00:00"]
  expectExact "Runner.Crash: takeover preserves write history and clears volatile accounting"
    (after.writes, after.pending.isNone, after.attemptEvidence.isNone) (before.writes, true, true)
  expectExact "Runner.Crash: service-disabled reopen issues no further effects" effects []

#eval checkCrashTimes

open Runner in
private def checkAccountingTransport : IO Unit := do
  let .ok initial := create Crash.scenario
    | throw <| IO.userError "Runner.evaluate: cannot create the accounting transport scenario"
  let (pending, _) ← match Runner.run initial (Crash.multipartBeforeCrash.take 4) with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.run: accounting transport prefix: {cause}"
  let some manualTurn := Crash.multipartBeforeCrash[4]?
    | throw <| IO.userError "Runner.evaluate: missing manual Enter turn"
  let manual : WriteRequest := ⟨.human, .forward, 6, 0, [13]⟩
  let manualId : RequestId := ⟨1, 6⟩
  let accountingId : RequestId := ⟨1, 7⟩
  let accounting := Request.account Crash.lastAccount 0
  let reserved : Storage.MessageRow := { Crash.message with
    previewTotal := 2
    previewWritten := 1
    previewReservedAt := some "2026-02-03T01:02:10+00:00" }
  let sent : Storage.MessageRow := { Crash.message with
    status := "sent"
    statusTimestamp := "2026-02-03T01:02:15+00:00" }
  let pendingPhase := MessagePhase.pending Crash.lastAccount
  let contention := Response.accounting (.failure .begin .busy true .notAttempted)
  for (writeResult, outcome, afterAccount, durableRow) in [
      (WriteResult.possibleIO, Response.accounting (.committed true), MessagePhase.idle, sent),
      (.failed, contention, pendingPhase, reserved),
      (.possibleIO, .accounting (.unconfirmed true), .fenced, sent)] do
    let label := s!"Runner.evaluate: transport {repr writeResult}, accounting {repr outcome}"
    let failing := { manualTurn with now := 250, replies :=
      [⟨manualId, .ptyWrite manual, .write writeResult⟩, ⟨accountingId, accounting, outcome⟩] }
    let (next, effects) ← match evaluate pending failing with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"{label}: {cause}"
    let ordered := effects.filter fun
      | .request .. | .exit _ => true
      | _ => false
    expectExact s!"{label}: exact PTY request and zero-wait accounting precede exit"
      ordered [.request manualId (.ptyWrite manual), .request accountingId accounting, .exit 1]
    let journal := (next.messages.drop pending.messages.length).map fun entry =>
      (entry.beforePhase, entry.action, entry.afterPhase)
    expectDecision s!"{label}: accounting is journaled before transport crash"
      journal [(pendingPhase, .account Crash.lastAccount outcome, afterAccount),
        (afterAccount, .crash, .down)]
    expectExact s!"{label}: write history records the correlated transport outcome"
      (next.writes.drop pending.writes.length) [⟨manualId, manual, writeResult⟩]
    expectExact s!"{label}: exit and durable row" (next.status, next.queued) (.completed 1, [durableRow])
    if outcome == contention then
      let carried : WriteRequest := ⟨.human, .forward, next.occurrence, 0, [13]⟩
      let reopening : Turn := {
        now := 500
        wallStamp := failing.wallStamp
        owner := .verified next.scenario.owner
        replies := [⟨next.nextId, .ptyWrite carried, .write (.accepted 1)⟩]
        reopen := some { next.scenario with invocation := next.scenario.invocation + 1 } }
      expectDecision "Runner.evaluate: the completed same-owner reopen has a due inbox"
        (entryDue next reopening).regular true
      let (reopened, reopeningEffects) ← match evaluate next reopening with
        | .ok result => pure result
        | .error cause => throw <| IO.userError s!"Runner.evaluate: completed same-owner reopen: {cause}"
      let accountingRequests := reopeningEffects.filter fun
        | .request _ (.account _ _) => true
        | _ => false
      expectExact "Runner.evaluate: completed same-owner reopen issues no old accounting request"
        accountingRequests []
      expectExact "Runner.evaluate: carried human input succeeds during reopen"
        (reopened.writes.drop next.writes.length) [⟨next.nextId, carried, .accepted 1⟩]
      expectDecision "Runner.evaluate: reopen journals retirement followed by restart"
        ((reopened.messages.drop next.messages.length).map (·.action)) [.retire, .restart]
      let retired := { sent with status := "uncertain" }
      expectExact "Runner.evaluate: reopen retires the durable row and starts running"
        (reopened.status, reopened.pending.isNone, reopened.queued) (.running, true, [retired])

#eval checkAccountingTransport

open Runner Runner.DeferredWitness in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.DeferredWitness.initial_reachable (← `(
    Reachable [] [] DeferredWitness.initial))
  checkTheorem `Runner.DeferredWitness.successor_outcomes (← `(
    ∀ {start : State} {branch : Branch},
      DeferredWitness.check start branch = .ok () →
      (∃ final effects, Observes start branch.turns branch.expected effects final) ∧
      ∀ final effects, Trace start branch.turns effects final →
        Observes start branch.turns branch.expected effects final))
  checkTheorem `Runner.DeferredWitness.reachable_outcomes (← `(
    ∀ {inherited : List Turn} {before : List Effect} {start : State} {branch : Branch},
      Reachable inherited before start → DeferredWitness.check start branch = .ok () →
      ∃ final effects, Reachable (inherited ++ branch.turns) (before ++ effects) final ∧
        Observes start branch.turns branch.expected effects final))

open Runner.Housekeeping in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Housekeeping.cancellation_fragment (← `(
    ∀ {owner : Lifecycle.Ownership} {now : Nat} {reason : String}
      {entry : Runner.InputService.Entry} {plan : Cancellation entry},
      cancelEntry entry owner now reason = .ok plan →
      plan.next.key = entry.key ∧ plan.next.identity = entry.identity ∧
      plan.next.history = entry.history ++ [.retain (.settle plan.source)] ∧
      Input.Trace entry.identity entry.current [.retain (.settle plan.source)] plan.next.current))
  checkTheorem `Runner.Housekeeping.service_before_due (← `(
    ∀ (state : State) (input : Runner.InputService.State) (now : Nat) (evidence : Evidence),
      now < state.nextDue → service state input now evidence = ⟨state, input, [], none⟩))
  checkTheorem `Runner.Housekeeping.bookkeeping_at_deadline (← `(
    ∀ (deadline : Nat), bookkeepingDeadline deadline deadline = deadline + 1000))

open Runner Runner.InterruptedPaste in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.InterruptedPaste.common_prefix (← `(
    ∀ (path : Path) (first second : Branch),
      let count := if path == .notification then 1 else 2
      (scenarioCase path first).turns.take count = (scenarioCase path second).turns.take count))
  checkTheorem `Runner.InterruptedPaste.start_reachable (← `(
    ∀ (path : Path) (branch : Branch), Reachable [] [] (scenarioCase path branch).start))
  checkTheorem `Runner.InterruptedPaste.checked_accepts (← `(
    ∀ (path : Path) (branch : Branch),
      (let fixture := scenarioCase path branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      let fixture := scenarioCase path branch
      Accepts fixture.scenario fixture.start fixture.turns fixture.observation))
  checkTheorem `Runner.InterruptedPaste.checked_successor (← `(
    ∀ (path : Path) (branch : Branch),
      (let fixture := scenarioCase path branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      let fixture := scenarioCase path branch
      ∃ next, Trace fixture.start fixture.turns fixture.observation.effects next ∧
        next.visible = fixture.observation.visible ∧ next.status = fixture.observation.status))
  checkTheorem `Runner.InterruptedPaste.checked_all_successors (← `(
    ∀ {effects : List Effect} {next : State} (path : Path) (branch : Branch),
      (let fixture := scenarioCase path branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      (let fixture := scenarioCase path branch
       Trace fixture.start fixture.turns effects next) →
      let fixture := scenarioCase path branch
      effects = fixture.observation.effects ∧
        next.visible = fixture.observation.visible ∧ next.status = fixture.observation.status))
  checkTheorem `Runner.InterruptedPaste.checked_no_submit (← `(
    ∀ {effects : List Effect} {next : State} (path : Path) (branch : Branch),
      (let fixture := scenarioCase path branch
       check fixture.scenario fixture.start fixture.turns fixture.observation = .ok ()) →
      (let fixture := scenarioCase path branch
       Trace fixture.start fixture.turns effects next) →
      effects.countP (fun effect => match effect with
        | .request _ (.ptyWrite write) => write.stage == .submit
        | _ => false) = 0))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.step_recipientKey (← `(
    ∀ {before after : State} {turn : Turn} {effects : List Effect},
      step before turn effects after → after.recipientKey = before.recipientKey))
  checkTheorem `Runner.Reachable.message_keys_local (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state →
      ∀ entry ∈ state.messages, (⟨entry.owner.database, entry.recipient⟩ : RecipientKey) = state.recipientKey))
  checkTheorem `Runner.Reachable.message_writes_local (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state →
      ∀ record ∈ state.writes, ∀ part, record.request.target = .message part →
      part.recipient.database = state.scenario.owner.database))
  checkTheorem `Runner.Reachable.foreign_advance (← `(
    ∀ {turns : List Turn} {effects : List Effect} {before : State}
      {turn : Turn} {emitted : List Effect} {after : State},
      ∀ (projection : MessageProjection), Reachable turns effects before → step before turn emitted after →
      projection.key.database ≠ before.scenario.owner.database → projection.Advance before after))
  checkTheorem `Runner.Reachable.inactive_advance (← `(
    ∀ {turns : List Turn} {effects : List Effect} {before : State}
      {turn : Turn} {emitted : List Effect} {after : State},
      ∀ (projection : MessageProjection), Reachable turns effects before → step before turn emitted after →
      projection.key.database = before.scenario.owner.database →
      before.scenario.recipient ≠ projection.key.recipient → projection.Advance before after))
  checkTheorem `Runner.messageTimestamp_covered (← `(
    ∀ (key : RecipientKey) {history : List MessageMicrostep} {move : MessageMicrostep},
      move ∈ history → move.owner.database = key.database →
      ∀ {row : Storage.MessageRow}, (row ∈ move.beforeRows ∨ row ∈ move.afterRows) →
      row.recipient = key.recipient → row.createdAt ∈ messageTimestampDomain key history))
  checkTheorem `Runner.message_count_append (← `(
    ∀ (key : RecipientKey) (id : Int) (part : Nat) (before : List WriteRecord) (record : WriteRecord),
      countAttempts (messageTarget key id part) (before ++ [record]) =
        countAttempts (messageTarget key id part) before +
          (if firstMessageEffect key before record = some (id, part) then 1 else 0)))
  checkTheorem `Runner.messaging_projection (← `(
    ∀ {key : RecipientKey} {history : List Messaging.Event} {view : MessageView} {records : List WriteRecord},
      MessageJournal key history view records → Messaging.Reachable key.recipient.toNat history view.rows view.live))
  checkTheorem `Runner.messaging_attempt_count (← `(
    ∀ {key : RecipientKey} {history : List Messaging.Event} {view : MessageView} {records : List WriteRecord},
      MessageJournal key history view records → ∀ (id : Int), 0 < id → ∀ (part : Nat),
      countAttempts (messageTarget key id part) records = Messaging.attempts id.toNat part history))
  checkTheorem `Runner.at_most_one_message_attempt (← `(
    ∀ {key : RecipientKey} {history : List Messaging.Event} {view : MessageView} {records : List WriteRecord},
      MessageJournal key history view records → ∀ (id : Int), 0 < id → ∀ (part : Nat),
      countAttempts (messageTarget key id part) records ≤ 1))
  checkTheorem `Runner.insertMessage_projects (← `(
    ∀ (projection : MessageProjection) (state : State) (turn : Turn) (row : Storage.MessageRow),
      projection.key.database = state.scenario.owner.database →
      let next := (insertMessage state turn row).1
      ∃ event, MessageMove projection.key (projection.view state) state.writes event
        (projection.view next) state.writes))
  checkTheorem `Runner.MessageProjection.events_append (← `(
    ∀ (projection : MessageProjection) (before after : State) (messages : List MessageMicrostep),
      after.messages = before.messages ++ messages →
      projection.events after = messages.reverse.filterMap projection.eventsAt ++ projection.events before))
  checkTheorem `Runner.journal_advance (← `(
    ∀ (projection : MessageProjection) (before after : State) (turn : Turn)
        (action : MessageAction) (rowEffect : MessageRows before.queued action after.queued),
      after.messages = before.messages →
      MessageMove projection.key (projection.view before) before.writes
        (projection.eventsAt (messageMicrostep before after turn action rowEffect)) (projection.view after) after.writes →
      projection.Advance before (journal before after turn action rowEffect)))
  checkTheorem `Runner.crashJournal_advance (← `(
    ∀ (projection : MessageProjection) (before after : State) (turn : Turn),
      projection.key.database = before.scenario.owner.database →
      after.scenario = before.scenario → ∀ (sameQueue : after.queued = before.queued),
      after.messages = before.messages → after.writes = before.writes → after.messagePhase = .down →
      projection.Advance before (journalCrash before after turn sameQueue)))
  checkTheorem `Runner.MessageProjection.reachable_of_advance (← `(
    ∀ (projection : MessageProjection) {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state →
      (∀ {before turn emitted after}, step before turn emitted after →
        projection.Valid before → projection.Advance before after) →
      projection.Valid state))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Reachable.active_advance (← `(
    ∀ {turns : List Turn} {effects : List Effect} {before : State}
      {turn : Turn} {emitted : List Effect} {after : State},
      ∀ (projection : MessageProjection), Reachable turns effects before → step before turn emitted after →
      projection.key.database = before.scenario.owner.database →
      projection.key.recipient = before.scenario.recipient →
      MessageLineage before → MessageFresh before →
      (∀ row ∈ Messaging.sqlQueue before.scenario.recipient before.queued,
        row.createdAt ∈ projection.creationTimestamps) →
      (∀ row ∈ turn.inserts, row.recipient = before.scenario.recipient →
        row.createdAt ∈ projection.creationTimestamps) →
      projection.Advance before after))
  checkTheorem `Runner.Reachable.step_lineage (← `(
    ∀ {turns : List Turn} {effects : List Effect} {before : State}
      {turn : Turn} {emitted : List Effect} {after : State},
      Reachable turns effects before → step before turn emitted after →
      MessageLineage before → MessageFresh before → MessageLineage after ∧ MessageFresh after))
  checkTheorem `Runner.Reachable.lineage (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → MessageLineage state ∧ MessageFresh state))
  checkTheorem `Runner.Reachable.message_advance (← `(
    ∀ {turns : List Turn} {effects : List Effect} {before : State}
      {turn : Turn} {emitted : List Effect} {after : State},
      ∀ (projection : MessageProjection), Reachable turns effects before → step before turn emitted after →
      recipientTimestamps projection.key.recipient (turns ++ [turn]) ⊆ projection.creationTimestamps →
      projection.Advance before after))
  checkTheorem `Runner.Reachable.projected (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      ∀ (projection : MessageProjection), Reachable turns effects state →
      recipientTimestamps projection.key.recipient turns ⊆ projection.creationTimestamps →
      projection.Valid state))
  checkTheorem `Runner.Reachable.projected_prefix (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : RecipientKey) (suffix : List Turn) (final : State),
      (MessageProjection.forHistory key (turns ++ suffix) final).Valid state))
  checkTheorem `Runner.message_projection (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : RecipientKey),
      let projection := MessageProjection.forHistory key turns state
      Messaging.Reachable key.recipient.toNat (projection.events state)
        (projection.view state).rows (projection.view state).live))
  checkTheorem `Runner.message_attempt_count (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : RecipientKey) (id : Int), 0 < id → ∀ (part : Nat),
      countAttempts (messageTarget key id part) state.writes =
        Messaging.attempts id.toNat part ((MessageProjection.forHistory key turns state).events state)))
  checkTheorem `Runner.message_attempt_bound (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : RecipientKey) (id : Int), 0 < id → ∀ (part : Nat),
      countAttempts (messageTarget key id part) state.writes ≤ 1))

open Runner in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.input_attempt_count_append (← `(
    ∀ (key : OperationKey) (before appended : List WriteRecord),
      countAttempts key.matchesInput (before ++ appended) =
        countAttempts key.matchesInput before + (freshInputAttempts key before appended).length))
  checkTheorem `Runner.input_write_requests_append (← `(
    ∀ (key : OperationKey) (before appended : List Effect),
      inputWriteRequests key (before ++ appended) =
        inputWriteRequests key before ++ inputWriteRequests key appended))
  checkTheorem `Runner.input_attempts_append (← `(
    ∀ (before appended : List Input.Event),
      Input.attempts (before ++ appended) = Input.attempts before + Input.attempts appended))
  checkTheorem `Runner.input_unknown_write_counts (← `(
    ∀ (key : OperationKey) (id : RequestId) (write : WriteRequest),
      key.matchesInput write.target = true →
      countAttempts key.matchesInput [⟨id, write, .possibleIO⟩] = 1))
  checkTheorem `Runner.input_untouched_write_counts_zero (← `(
    ∀ (key : OperationKey) (id : RequestId) (write : WriteRequest),
      countAttempts key.matchesInput [⟨id, write, .noIO⟩] = 0))
  checkTheorem `Runner.input_projection (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : OperationKey) (entry : InputService.Entry),
      state.input.entry key = some entry →
      Input.Trace entry.identity (Input.initial entry.identity) entry.history entry.current))
  checkTheorem `Runner.projected_input_attempt_bound (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State} {entry : InputService.Entry},
      Reachable turns effects state → ∀ (key : OperationKey), state.input.entry key = some entry →
      Input.attempts entry.history ≤ 1))
  checkTheorem `Runner.projected_input_settled_continuation (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State} {entry : InputService.Entry}
      {disposition : Input.Disposition} {suffix : List Input.Event} {target : Input.State},
      Reachable turns effects state → ∀ (key : OperationKey), state.input.entry key = some entry →
      entry.current.row = .settled disposition → Input.Trace entry.identity entry.current suffix target →
      target.row = .settled disposition ∧ target.live.permit = false ∧
      ∀ event ∈ suffix, event.grantsOrWrites = false))
  checkTheorem `Runner.input_projection_continuation (← `(
    ∀ {before : List Turn} {prior : List Effect} {state : State}
      {turns : List Turn} {effects : List Effect} {next : State},
      Reachable before prior state → Runner.Trace state turns effects next →
      ∀ (key : OperationKey), InputKeyExtends key state.input next.input))
  checkTheorem `Runner.input_attempt_count (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : OperationKey),
      countAttempts key.matchesInput state.writes = projectedInputAttempts state.input key))
  checkTheorem `Runner.at_most_one_input_attempt (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : OperationKey),
      countAttempts key.matchesInput state.writes ≤ 1))
  checkTheorem `Runner.input_unbound_no_requests (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : OperationKey),
      state.input.entry key = none → inputWriteRequests key effects = []))
  checkTheorem `Runner.settled_input_continuation (← `(
    ∀ {before : List Turn} {prior : List Effect} {state : State}
      {turns : List Turn} {effects : List Effect} {next : State}
      {old : InputService.Entry} {disposition : Input.Disposition},
      Reachable before prior state → Runner.Trace state turns effects next →
      ∀ (key : OperationKey), state.input.entry key = some old → old.current.row = .settled disposition →
      ∃ current, next.input.entry key = some current ∧ current.identity = old.identity ∧
        current.current.row = .settled disposition ∧ current.current.live.permit = false ∧
        inputWriteRequests key effects = []))

open Runner Runner.Frame in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Frame.reachableNonordinary (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → Nonordinary state))
  checkTheorem `Runner.Frame.evaluate_factor (← `(
    ∀ {state next : State} {turn : Turn} {effects : List Effect},
      Nonordinary state → evaluate state turn = .ok (next, effects) →
      LogExtends state next ∧ EvaluationFactor state turn (next, effects)))

open Messaging in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Messaging.sqlOrder_binary (← `(
    ∀ (first second : Storage.MessageRow), sqlOrder first second ↔
      first.createdAt.toByteArray < second.createdAt.toByteArray ∨
        (first.createdAt = second.createdAt ∧ first.id ≤ second.id)))
  checkTheorem `Messaging.sqlHead_agrees (← `(
    ∀ (recipient : Int) (rows : List Storage.MessageRow),
      SqlSelection recipient rows (sqlHead recipient rows)))
  checkTheorem `Messaging.select_none_iff (← `(
    ∀ (recipient : Int) (rows : List Storage.MessageRow),
      select recipient rows = none ↔
        rows.filter (fun row => row.recipient == recipient && row.status == "queued") = []))
  checkTheorem `Messaging.select_preserves_reserved_on_insert (← `(
    ∀ {recipient : Int} {rows : List Storage.MessageRow} {reserved inserted : Storage.MessageRow},
      (sqlQueue recipient rows).find? (fun row => decide (0 < row.previewTotal)) = some reserved →
      select recipient (rows ++ [inserted]) = some reserved.id))

open Queue in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Queue.rank_comparison (← `(
    ∀ {history : List String} {a b : String} (shift : Int), a ∈ history → b ∈ history →
      (rank history shift a < rank history shift b ↔ a < b) ∧
      (rank history shift a = rank history shift b ↔ a = b)))
  checkTheorem `Queue.rank_prefix_stable (← `(
    ∀ {history : List String} (shift : Int) (timestamp : String) {before after : Storage.MessageRow},
      before.createdAt = timestamp → after.createdAt = timestamp →
      rank history shift before.createdAt = rank history shift after.createdAt))
  checkTheorem `Queue.select_ranked (← `(
    ∀ {history : List String} (shift : Int) (clock : String → Int)
      {recipient : Int} {rows : List Storage.MessageRow}, Snapshot rows recipient →
      (∀ row ∈ Messaging.sqlQueue recipient rows, row.createdAt ∈ history) →
      Messaging.Select (rankedRows history shift clock recipient rows)
        ((Messaging.select recipient rows).map Int.toNat)))
  checkTheorem `Queue.select_ranked_iff (← `(
    ∀ {history : List String} (shift : Int) (clock : String → Int)
      {recipient : Int} {rows : List Storage.MessageRow}, Snapshot rows recipient →
      (∀ row ∈ Messaging.sqlQueue recipient rows, row.createdAt ∈ history) →
      ∀ (candidate : Option Nat), Messaging.Select (rankedRows history shift clock recipient rows) candidate ↔
        candidate = (Messaging.select recipient rows).map Int.toNat))
  checkTheorem `Queue.equal_progress_rejected (← `(
    ∀ (rows : List Storage.MessageRow) (reservation : Reservation),
      reservation.written = reservation.total →
      validate rows reservation = .error (.invalidProgress reservation)))

open Broker in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Broker.rollback_preserves_rows (← `(
    ∀ {α : Type} (before : Storage.Rows) (candidate : Except Error (Storage.Rows × α)) (cause : Error),
      (finish before candidate (.rolledBack cause)).rows = before))
  checkTheorem `Broker.committed_lost_reply_preserves_update (← `(
    ∀ {α : Type} (before after : Storage.Rows) (reply : α) (cause : Error),
      finish before (.ok (after, reply)) (.lost .destination cause) = ⟨after, .error cause, true⟩))

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Events.permanentReplacementFences (← `(
    ∀ (cause : String), Events.writeEffect true (.error (.permanent cause)) = .fenceAndCount))
  checkTheorem `Events.writeDoesNotExtendShutdown (← `(
    ∀ (now shutdown : Nat), Events.writeDeadline now (some shutdown) ≤ shutdown))

private def checkCliSyntax : IO Unit := do
  let root := ["--database-url", "sqlite:root.db"]
  let group := ["member", "--database-url", "sqlite:group.db", "show"]
  let leaf := ["--database-url", "sqlite:leaf.db"]
  expectSuccess "Cli.parse: deepest database URL wins"
    (Cli.parse (root ++ group ++ leaf ++ ["42"])) ⟨.memberShow, [("<MEMBER_ID>", .integer 42)],
      some "sqlite:leaf.db"⟩
  match Cli.parse (root ++ group ++ leaf ++ ["--database-url", "sqlite:duplicate.db", "42"]) with
  | .error (.conflict "--database-url <URL>" "--database-url <URL>") => pure ()
  | other => throw <| IO.userError s!"Cli.parse: expected a same-level database URL conflict, got {repr other}"
  match Cli.parse ["member", "show"] with
  | .error diagnostic =>
    expectDecision "Cli.parse: missing member ID diagnostic" diagnostic.headline
      (some "the following required arguments were not provided: <MEMBER_ID>")
  | .ok inv => throw <| IO.userError s!"Cli.parse: expected missing member ID, got {repr inv}"

#eval checkCliSyntax

private def checkTerminationSpan (host : Cli.CommonHost) : IO Unit := do
  let work := Cli.request "complete protected work" []
  let mask : Multiplexer.Lock.SignalMask := ⟨0, []⟩
  let outermost : Cli.Execution Nat := do
    let _ ← Cli.withTerminationSpan mask (.ok ()) [.term] work
    Cli.emit { host with stdoutWrites := [.written] } (.text "unexpected normal output")
    return 0
  let nested : Cli.Execution Nat := do
    let outer ← Cli.beginTerminationSpan mask (.ok ())
    let (_, waiting) ← Cli.withTerminationSpan outer (.ok ()) [.term] work
    unless waiting == ⟨1, [.term]⟩ do
      throw (Cli.Failure.app "inner restoration did not retain TERM")
    Cli.request "continue after inner restoration" []
    let _ ← Cli.restoreTermination waiting []
    return 0
  let deferRequest := ("defer termination signals", ["SIGINT", "SIGTERM", "SIGHUP"])
  let complete := ("complete protected work", [])
  let restore := ("restore termination signal mask", [])
  let deliver := ("deliver deferred signal", ["SIGTERM"])
  for (label, action, expected) in [
      ("outermost", outermost, [deferRequest, complete, restore, deliver]),
      ("nested", nested, [deferRequest, deferRequest, complete, restore,
        ("continue after inner restoration", []), restore, deliver])] do
    let (outcome, _) := action.run.run {}
    match outcome with
    | .error failure =>
      expectExact s!"Cli.withTerminationSpan: {label} reports TERM with empty diagnostics"
        (Cli.terminated failure, failure.exitCode, failure.diagnostics) (true, 143, "")
    | .ok _ => throw <| IO.userError s!"Cli.withTerminationSpan: {label} did not terminate"
    let transition := Cli.runExecution host action
    let requests ← transition.effects.mapM fun
      | .request operation arguments => pure (operation, arguments)
      | _ => throw <| IO.userError s!"Cli.withTerminationSpan: {label} emitted an output effect"
    expectExact s!"Cli.withTerminationSpan: {label} restores before delivery" requests expected
    expectExact s!"Cli.withTerminationSpan: {label} has no normal output or diagnostics"
      (transition.exitCode, transition.stdoutAttempts, transition.stdout.data, transition.stderr.data,
        transition.missingEvidence) (143, 0, #[], #[], none)

private def checkCliDiagnostics : IO Unit := do
  let common : Cli.CommonHost := {
    release := ⟨"0.43.0", ByteArray.empty, .ok [], .ok [], .ok [], []⟩
    wallTime := ⟨2026, 1, 1, 0, 0, 0, 0⟩
    canonicalExecutable := "/bin/cafleet" }
  let host : Cli.HostEvidence := {
    common, setup := {}, messages := {}, control := {}, fleet := {}, member := {}
    doctor := {
      mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
      databaseIdentity := .error "no doctor command was supplied" } }
  let observed := Cli.runBytes ["member".toUTF8, "show".toUTF8] host
  expectDecision "Cli.runBytes: missing required positional exit status" observed.exitCode 2
  expectDecision "Cli.runBytes: missing required positional stdout" observed.stdout.data #[]
  expectDecision "Cli.runBytes: missing required positional stderr"
    observed.stderr.data
    "error: the following required arguments were not provided: <MEMBER_ID>\n".toUTF8.data
  expectDecision "Cli.runBytes: parser failure has complete evidence" observed.completeEvidence true
  checkTerminationSpan common

#eval checkCliDiagnostics

private def adapterField (record : Json) (name : String) (decode : Json → Except String α) : IO α := do
  match record.getObjVal? name >>= decode with
  | .ok value => pure value
  | .error cause => throw <| IO.userError s!"adapter field {name}: {cause}"

private def adapterArray (decode : Json → Except String α) (value : Json) : Except String (List α) := do
  (← value.getArr?).toList.mapM decode

private def adapterString (record : Json) (name : String) : IO String :=
  adapterField record name Json.getStr?

private def adapterRead (directory : System.FilePath) (name : String) : IO Json := do
  let path := directory / (name ++ ".json")
  match Json.parse (← IO.FS.readFile path) with
  | .ok value => pure value
  | .error cause => throw <| IO.userError s!"{path}: {cause}"

private def adapterList (directory : System.FilePath) (name : String) : IO (List Json) := do
  match (← adapterRead directory name).getArr? with
  | .ok list => pure list.toList
  | .error cause => throw <| IO.userError s!"{name}: {cause}"

private def adapterSucceeded (argv : List String) (raw : String) : Multiplexer.HostObservation :=
  ⟨⟨argv, none, true⟩, 0, .aggregate (.succeeded raw.toUTF8)⟩

private def checkAdapterCapture (directory : System.FilePath) : IO Unit := do
  let tmux : Multiplexer.Server := ⟨.tmux, "/sock"⟩
  let herdr : Multiplexer.Server := ⟨.herdr, "work"⟩
  let maximum : Int := 9223372036854775807
  for (name, server, pane) in [("tmux-capture", tmux, "%5"), ("herdr-capture", herdr, "p")] do
    let record ← adapterRead directory name
    let argv ← adapterField record "argv" (adapterArray Json.getStr?)
    let raw ← adapterString record "raw"
    let output ← adapterString record "output"
    let wall : Storage.WallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩
    let backend := if server.kind == .tmux then "tmux" else "herdr"
    let placement (id : Int) (target : String) : Storage.PlacementRow :=
      ⟨id, "session", server.selector, backend, "codex", wall.stamp, 0, "left",
        some "@1", some "capture", some target⟩
    let rows : Storage.Rows := {
      fleets := [⟨1, "capture", wall.stamp, none, some 1, 0⟩]
      members := [⟨1, 1, "Director", "", wall.stamp, "active"⟩, ⟨2, 1, "Worker", "", wall.stamp, "active"⟩]
      placements := [placement 1 "director", placement 2 pane] }
    let host : Cli.CommonHost := {
      release := ⟨"0.43.0", ByteArray.empty, .ok [], .ok [], .ok [], []⟩
      wallTime := wall, canonicalExecutable := "/bin/cafleet", rows, stdoutWrites := [.written] }
    let .ok invocation := Cli.parse ["member", "capture", "2", "--lines", toString maximum, "--ansi"]
      | throw <| IO.userError s!"{name}: invalid maximal-depth capture invocation"
    let evidence : Cli.Control.Evidence := { capture := [(2, ⟨.ok server, .ok raw⟩)] }
    let transition := Cli.runExecution host (Cli.Control.captureMember host evidence invocation)
    let commands := transition.effects.filterMap fun
      | .request "capture pane" arguments => some arguments
      | _ => none
    expectExact s!"{name}: maximal depth command and output"
      (transition.exitCode, transition.missingEvidence, commands, String.fromUTF8? transition.stdout)
      (0, none, [argv], some output)

private def checkAdapterTmuxRows (directory : System.FilePath) : IO Unit := do
  let server : Multiplexer.Server := ⟨.tmux, "/sock"⟩
  let extra := fun (_ : Char) => false
  let [separatorFree, emptyName] ← adapterList directory "tmux-window"
    | throw <| IO.userError "expected the two tmux window name fixtures"
  for (record, expected) in [(separatorFree, none), (emptyName, some "")] do
    let raw ← adapterString record "raw"
    let argv ← adapterField record "argv" (adapterArray Json.getStr?)
    let output ← adapterField record "output" fun value =>
      if value == .null then pure none else some <$> value.getStr?
    expectExact "tmux window query argv" (Multiplexer.windowNameArgs server "@1") argv
    expectExact s!"tmux window row {repr raw}" (Multiplexer.tmuxWindowName "@1" raw extra).toOption expected
    expectExact s!"tmux window adapter outcome {repr raw}" output expected
  let [mixed, malformed] ← adapterList directory "tmux-restore"
    | throw <| IO.userError "expected mixed-ending and malformed tmux restore fixtures"
  for (record, expected) in [(mixed, true), (malformed, false)] do
    let raw ← adapterString record "raw"
    let argv ← adapterField record "argv" (adapterArray (adapterArray Json.getStr?))
    let ok ← adapterField record "ok" Json.getBool?
    let query :: resizes := argv | throw <| IO.userError "tmux restore issued no list request"
    let observations := adapterSucceeded query raw :: resizes.map (adapterSucceeded · "")
    match Multiplexer.runOperation 0 observations (Multiplexer.restoreWindow server none "@4" extra) with
    | .ok (result, trace) =>
      expectExact s!"tmux restore result {repr raw}" (result.isOk, ok) (expected, expected)
      expectExact s!"tmux restore attempted argv {repr raw}" (trace.requests.map (·.argv)) argv
    | .error cause => throw <| IO.userError s!"tmux restore {repr raw}: {cause}"

private def checkAdapterHerdrResize (directory : System.FilePath) : IO Unit := do
  let server : Multiplexer.Server := ⟨.herdr, "work"⟩
  let extra := fun (_ : Char) => false
  let [invalid, hostFailure] ← adapterList directory "herdr-resize"
    | throw <| IO.userError "expected malformed-plan and partial-failure herdr fixtures"
  for (record, n) in [(invalid, 0), (hostFailure, 2)] do
    let raw ← adapterString record "raw"
    let argv ← adapterField record "argv" (adapterArray (adapterArray Json.getStr?))
    let hostError ← adapterField record "host_error" fun value =>
      if value == .null then pure none else some <$> value.getStr?
    expectExact "herdr resize prefix length" argv.length n
    let mut observed := [adapterSucceeded ["herdr", "--session", "work", "pane", "list"]
        "{\"result\":{\"panes\":[{\"pane_id\":\"a\",\"tab_id\":\"tab\"}]}}",
      adapterSucceeded ["herdr", "--session", "work", "pane", "layout", "--pane", "a"] raw]
    for (command, index) in argv.zipIdx do
      let response := match hostError with
        | some cause => if index + 1 == argv.length then .failed cause.toUTF8 [] else .succeeded ByteArray.empty
        | none => .succeeded ByteArray.empty
      observed := observed ++ [⟨⟨command, none, true⟩, 0, .aggregate response⟩]
    match Multiplexer.runOperation 0 observed (Multiplexer.restoreWindow server none "tab" extra) with
    | .ok (result, trace) =>
      expectExact "herdr restore rejected malformed layout or failed command" result.isOk false
      expectExact "herdr resize attempted prefix" ((trace.requests.drop 2).map (·.argv)) argv
      match result with
      | .ok () => throw <| IO.userError "herdr restore unexpectedly succeeded"
      | .error cause =>
        if n == 0 then
          expectExact "herdr malformed later ratio" (cause.started, cause.render.contains "ratio")
            (false, true)
        else
          expectExact "herdr host failure is preserved" (cause.started, cause.render.contains "resize_failed")
            (true, true)
    | .error cause => throw <| IO.userError s!"herdr restore: {cause}"

private def checkAdapterPressBound (directory : System.FilePath) : IO Unit := do
  let recording ← adapterRead directory "press-bound"
  let below ← adapterField recording "acquired_below_bound" Json.getBool?
  let equal ← adapterField recording "attempted_at_bound" Json.getBool?
  let wall : Storage.WallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩
  let stamp := "2026-02-03T01:02:00+00:00"
  let placement (id : Int) (side pane : String) : Storage.PlacementRow :=
    ⟨id, "session", "/sock", "tmux", "codex", stamp, 0, side, some "@1", some "name", some pane⟩
  let rows : Storage.Rows := {
    fleets := [⟨1, "press", stamp, none, some 1, 0⟩]
    members := [⟨1, 1, "Director", "", stamp, "active"⟩, ⟨2, 1, "Worker", "", stamp, "active"⟩]
    placements := [placement 1 "left" "%1", placement 2 "right" "%2"] }
  let .ok (some member) := Broker.getMember rows 2 1
    | throw <| IO.userError "invalid press fixture member"
  let host : Cli.CommonHost := {
    release := ⟨"0.43.0", ByteArray.empty, .ok [], .ok [], .ok [], []⟩
    wallTime := wall, canonicalExecutable := "/bin/cafleet", rows, stdoutWrites := [.written] }
  let .ok invocation := Cli.parse ["member", "press", "2", "--from-member-id", "1", "Enter"]
    | throw <| IO.userError "invalid press fixture argv"
  let .ok keys := Multiplexer.parseKeys ["Enter"] | throw <| IO.userError "invalid fixture key"
  let server : Multiplexer.Server := ⟨.tmux, "/sock"⟩
  let file : Multiplexer.Lock.FileIdentity := ⟨1, 2, true, false⟩
  let refProbe : Multiplexer.HostObservation :=
    ⟨⟨Multiplexer.keyTargetArgs server "%2", some 5000, true⟩, 4100,
      .aggregate (.succeeded "%2|@1|session\n".toUTF8)⟩
  let refDispatch : Multiplexer.HostObservation :=
    ⟨⟨Multiplexer.keyArgs server "%2" keys, some 5000, true⟩, 4700, .aggregate (.succeeded ByteArray.empty)⟩
  let run (now : Nat) (locked : Broker.MemberRecord) :=
    let evidence : Cli.Control.PressEvidence := {
      mux := .ok server, canonicalDatabase := .ok "/test.db", now, deadline := 5000, dispatchAt := 4500
      attempts := [(now, .held 1)], signalMask := ⟨0, []⟩, deferSignals := .ok (), deferredSignals := []
      afterLock := .ok (now, locked), target := [refProbe], revalidated := .ok member
      descriptorIdentity := .ok file, namedIdentity := .ok file, release := .ok (), writing := [refDispatch] }
    Cli.runExecution host (Cli.Control.pressMember host { press := [(2, evidence)] } invocation)
  let relevant (transition : Cli.Transition) := transition.effects.filterMap fun
    | .request name _ => if ["acquire pane input lock", "revalidate press member after pane lock",
        "verify key target", "send pane keys", "release pane input lock"].contains name then some name else none
    | _ => none
  for (now, shouldAcquire) in [(3999, below), (4000, equal)] do
    let transition := run now member
    expectExact s!"press strict acquisition at {now}" (relevant transition) (if shouldAcquire then
      ["acquire pane input lock", "revalidate press member after pane lock", "verify key target",
        "send pane keys", "release pane input lock"] else [])
    expectExact s!"press verdict at {now}" (transition.exitCode, transition.missingEvidence)
      (if shouldAcquire then 0 else 1, none)
  let moved := { member with placement := { member.placement with
    pane := some ⟨"@1", "name", "%9"⟩ } }
  let rejected := run 3999 moved
  expectExact "press checks the acquired placement before probing or dispatching"
    (rejected.exitCode, rejected.missingEvidence, rejected.stdout.isEmpty, relevant rejected)
    (1, none, true, ["acquire pane input lock", "revalidate press member after pane lock", "release pane input lock"])

private def checkAdapterEvidence : IO Unit := do
  let some directory ← IO.getEnv "CAFLEET_ADAPTER_EVIDENCE"
    | throw <| IO.userError "CAFLEET_ADAPTER_EVIDENCE must name the recorded adapter inputs"
  checkAdapterCapture directory
  checkAdapterTmuxRows directory
  checkAdapterHerdrResize directory
  checkAdapterPressBound directory

#eval checkAdapterEvidence

private def checkCellBoundaries : IO Unit := do
  let initial ← match Terminal.initial 2 3 with
    | .ok initial => pure initial
    | .error cause => throw <| IO.userError s!"Terminal.initial: {cause}"
  let (drawn, _) := Terminal.feed initial ⟨#[97, 98, 99]⟩
  let frame := Terminal.snapshot drawn
  expectDecision "Terminal.cell: first cell of the grid" (Terminal.cell frame 0 0).isSome true
  expectDecision "Terminal.cell: last cell of the grid" (Terminal.cell frame 1 2).isSome true
  expectDecision "Terminal.feed: full row leaves cursor pending wrap" frame.cursor (0, 3)
  expectDecision "Terminal.cell: pending-wrap cursor column"
    (Terminal.cell frame frame.cursor.1 frame.cursor.2) none
  expectDecision "Terminal.cell: final cell filled before wrapping"
    ((Terminal.cell frame 0 2).map Terminal.Cell.contents) (some "c")
  expectDecision "Terminal.cell: first row outside the grid" (Terminal.cell frame 2 0) none
  expectDecision "Terminal.pendingWrap: width one after the right edge"
    (Terminal.pendingWrap 3 3 1) true
  expectDecision "Terminal.pendingWrap: width two exactly fits"
    (Terminal.pendingWrap 3 1 2) false

#eval checkCellBoundaries

private def checkSplitPasteMarker : IO Unit := do
  let terminal ← match Terminal.initial 2 80 with
    | .ok initial => pure initial
    | .error cause => throw <| IO.userError s!"Terminal.initial: {cause}"
  let literal := String.ofList (List.replicate 1200 '日')
  let leadingText := String.ofList (List.replicate 67 'x')
  let editor : Detector.Editor := ⟨0, 2, "native", none, false, false⟩
  let check := fun firstRow chunks =>
    let paint := s!"› {firstRow}\r\n  tent 1200 chars]"
    let frame := Terminal.snapshot (Terminal.feedFinal terminal paint.toUTF8)
    let screen := Detector.Screen.fromSnapshot frame 80 none (some false)
    (Detector.extract .codex screen editor).map fun text =>
      (Detector.compareLiteral text chunks false, Detector.compareLiteral text chunks true)
  expectDecision "Codex paste marker crossing a proven soft wrap matches only with inferred text"
    (check (leadingText ++ "[Pasted Con") [leadingText, literal]) (some (.complete, .unreadable))
  expectDecision "Codex paste marker fragments across a hard break prove no complete literal"
    ((check "[Pasted Con" [literal]).any (fun comparison => comparison.1 == .complete)) false

#eval checkSplitPasteMarker

private def checkRawQueue : IO Unit := do
  let later := "2026-01-01T01:00:00+02:00"
  let earlier := "2026-01-01T00:00:00Z"
  let reservedAt := "2026-01-01T02:00:00Z"
  let reserved : Storage.MessageRow :=
    ⟨1, 4, 5, later, "queued", later, "first", 2, 0, some reservedAt⟩
  let third : Storage.MessageRow := ⟨3, 4, 5, earlier, "queued", earlier, "third", 0, 0, none⟩
  let second : Storage.MessageRow := { third with id := 2, text := "second" }
  let rows := [third, reserved, second]
  let token : Queue.Reservation := ⟨5, 1, 2, 0, reservedAt⟩
  expectDecision "Messaging.select: head with a reservation" (Messaging.select 5 rows) (some 1)
  let released ← match Queue.release rows token with
    | .ok released => pure released
    | .error cause => throw <| IO.userError s!"Queue.release: {repr cause}"
  expectDecision "Messaging.select: head after zero-byte release" (Messaging.select 5 released) (some 2)
  let domain := [later, earlier, earlier]
  expectDecision "Queue.rank: duplicate timestamp does not consume another rank"
    (Queue.rank domain 5 later) 6
  expectDecision "Queue.rank: BINARY order precedes time-zone-normalized order"
    (Queue.rank domain 5 earlier) 5
  let inherited := Queue.rankedRows domain 5 (fun _ => 10) 5 [reserved] 1
  let extended := Queue.rankedRows domain 5 (fun _ => 10) 5 rows 1
  expectDecision "Queue.rankedRows: inherited row keeps its history-wide rank across backdated insertions"
    (inherited.map (·.createdAt), extended.map (·.createdAt)) (some 6, some 6)
  expectDecision "Queue.rankedRows: reservation time uses its own projection"
    ((inherited.bind (·.reservation)).map (·.reservedAt)) (some 10)

#eval checkRawQueue

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Messaging.sqlRawOrder_typed (← `(
    ∀ (first second : Storage.MessageRow),
      Messaging.sqlRawOrder (Storage.QueueHeadRow.ofMessageRow first) (Storage.QueueHeadRow.ofMessageRow second) ↔
        Messaging.sqlOrder first second))
  checkTheorem `Messaging.selectRaw_typed (← `(
    ∀ (recipient : Int) (rows : List Storage.MessageRow),
      Messaging.selectRaw recipient (rows.map Storage.QueueHeadRow.ofMessageRow) = Messaging.select recipient rows))
  checkTheorem `Broker.queuedHeadId_typed (← `(
    ∀ (recipient : Int) (rows : List Storage.MessageRow),
      Broker.queuedHeadId recipient (rows.map Storage.QueueHeadRow.ofMessageRow) = Messaging.select recipient rows))

private def rawQueueHeadRows (reservedParts : Int) (validStatus : String) : List Storage.QueueHeadRow :=
  [⟨1, 5, .text ⟨#[255]⟩, "queued", reservedParts⟩,
   ⟨4, 5, .text "2026-01-01T00:00:00Z".toUTF8, validStatus, 0⟩,
   ⟨3, 5, .text ⟨#[128]⟩, "queued", 0⟩,
   ⟨5, 5, .blob ⟨#[0]⟩, "queued", 0⟩,
   ⟨2, 5, .text ⟨#[128]⟩, "queued", 0⟩]

example (recipient : Int) (rows : List Storage.QueueHeadRow) (head : Option Int) :
    Conformance.Accepts (.queueHead recipient) (.queueHead rows) [] (.queueHead head) ↔
      Broker.queuedHeadId recipient rows = head :=
  Iff.rfl

private def checkRawQueueHead : IO Unit := do
  expectExact "Broker.queuedHeadId: reserved invalid TEXT takes priority"
    (Broker.queuedHeadId 5 (rawQueueHeadRows 2 "queued")) (some 1)
  expectExact "Broker.queuedHeadId: after release the valid timestamp comes first"
    (Broker.queuedHeadId 5 (rawQueueHeadRows 0 "queued")) (some 4)
  expectExact "Broker.queuedHeadId: raw X80 precedes XFF and ties resolve by ID"
    (Broker.queuedHeadId 5 (rawQueueHeadRows 0 "sent")) (some 2)

#eval checkRawQueueHead

private def checkReservedRowBoundaries : IO Unit := do
  let createdAt := "2026-01-01T00:00:00Z"
  let reservedAt := "2026-01-01T00:00:01Z"
  let row : Storage.MessageRow :=
    ⟨1, 4, 5, createdAt, "queued", createdAt, "body", 1, 1, some reservedAt⟩
  let database : Storage.Rows := { messages := [row] }
  let file : Storage.FileObservation :=
    .existing ⟨.readable, .ok 1128351299,
      .ok [⟨.table, "cafleet_database"⟩, ⟨.table, "messages"⟩], .ok (some (.text "0.43.0"))⟩
  expectSuccess "Storage.classify: compatible schema" (Storage.classify "0.43.0" file) .current
  expectSuccess "Broker.showMessage: public row with hidden progress at total"
    (Broker.showMessage database 1) ⟨1, 4, 5, createdAt, .queued, createdAt, "body"⟩
  let token : Queue.Reservation := ⟨5, 1, 1, 1, reservedAt⟩
  match Queue.validate [row] token with
  | .error (.invalidProgress rejected) =>
    expectExact "Queue.validate: progress at total" rejected token
  | other => throw <| IO.userError s!"Queue.validate: expected invalid progress, got {repr other}"
  let uncertain := { row with
    status := "uncertain"
    statusTimestamp := reservedAt
    previewTotal := 0
    previewWritten := 0
    previewReservedAt := none }
  expectSuccess "Queue.retire: transition to uncertain despite progress at total"
    (Queue.retire [row] 5 none) ([uncertain], some 1)

#eval checkReservedRowBoundaries

private def checkCompactPaintedWidth : IO Unit := do
  let terminal ← match Terminal.initial 24 80 with
    | .ok initial => pure initial
    | .error cause => throw <| IO.userError s!"Terminal.initial: {cause}"
  for (rule, paint) in [
      ("opencode-shell-permission-compact",
        "△ Permission required\r\n# Shell command █\r\n$ true █\r\n \x1b[44mAllow once\x1b[0m   Reject\r\npgup/pgdn scroll"),
      ("opencode-reject-reason-compact",
        "△ Reject permission\r\nTell OpenCode what to do differently\r\nenter reject esc back")] do
    let frame := Terminal.snapshot (Terminal.feedFinal terminal paint.toUTF8)
    for painted in [36, 35] do
      let screen := Detector.Screen.fromSnapshot frame painted none (some false)
      let ruleIds := (Detector.interactionMatches .opencode screen).map (·.rule.id)
      expectExact s!"{rule} at {painted} painted columns" ruleIds
        (if painted == 36 then [rule] else [])

#eval checkCompactPaintedWidth

private def checkIndentedWordFit : IO Unit := do
  for (label, literal, rows) in [
      ("first hard line fits", "    a", 1),
      ("first hard line overflows", "     a", 2),
      ("later hard line fits", "a\n    b", 2),
      ("later hard line overflows", "a\n     b", 3),
      ("spaces fill a row", "     ", 1),
      ("spaces cross a row", "      ", 2)] do
    expectExact label (Detector.requiredRows .claude 9 literal) (some rows)

#eval checkIndentedWordFit

private def checkExtension : IO Unit := do
  let session : Extension.Session := ⟨"storage", "server", "session"⟩
  let key := ("storage", "goal/session")
  let active : Extension.Goal := ⟨"finish", .active, 7, 50, 2⟩
  let localState : Extension.Local :=
    { touched := ["session"], awaitingProgress := ["session"] }
  let state : Extension.State :=
    { goals := [(key, active)], generations := [(("storage", "goal-generation/session"), 7)],
      locals := [("server", localState)] }
  let normalHost : Extension.HostEvidence := fun request _ =>
    match request with
    | .synthetic .. => .item "queued"
    | _ => .done
  let idle := Extension.step state (.event session .succeeded) normalHost
  let paused : Extension.Goal := ⟨"finish", .paused, 8, 50, 3⟩
  expectDecision "Extension.step: idle pause saves third consecutive idle continuation at count 50"
    idle.successor.goals [(key, paused)]
  let idleNotice := "[cafleet goal] paused: no progress in 3 consecutive continuation turns; " ++
    "the operator resumes it with /cafleet-goal resume"
  expectDecision "Extension.step: idle notice wins over continuation count notice"
    idle.effects.getLast?
    (some (.queueCommitted (.synthetic "server" "session" idleNotice "queue" (some false) []) "queued"))

  let stale : Extension.ContextMessage :=
    ⟨some "stale", "user", ["[cafleet goal] Continue working toward the active goal: finish"], some 6⟩
  let current : Extension.ContextMessage := { stale with id := some "current", metadataGeneration := some 7 }
  let context := Extension.step state (.context session [stale, current]) normalHost
  expectDecision "Extension.step: stale continuation generation is filtered"
    context.outcome (.contextMessages [current])

  let instructionHost : Extension.HostEvidence := fun request occurrence =>
    match request with
    | .putInstruction .. => .failed "instruction unavailable"
    | _ => normalHost request occurrence
  let fresh := Extension.step {} (.command session (some "finish")) instructionHost
  expectDecision "Extension.step: instruction failure after goal insertion"
    fresh.outcome (.error "instruction unavailable")
  expectDecision "Extension.step: failed instruction insertion pauses the stored generation and keeps its count"
    fresh.successor.goals [(key, ⟨"finish", .paused, 2, 1, 0⟩)]
  expectDecision "Extension.step: failed instruction insertion leaves no instruction"
    fresh.successor.instructions []
  expectDecision "Extension.step: recovery reports the persisted pause even if its instruction fails"
    fresh.effects.getLast?
    (some (.log "[cafleet goal] persisted status for session session:"
      "{\"objective\":\"finish\",\"status\":\"paused\",\"generation\":2,\"continuations\":1,\"idle_streak\":0}"))

  let newer : Extension.Goal := ⟨"new objective", .active, 2, 4, 1⟩
  let supersededHost : Extension.HostEvidence := fun request occurrence =>
    match request with
    | .storeGoal .. => .goalStoredAcknowledgementLost "write acknowledgement lost"
    | .readGoal .. => if occurrence == 2 then .goalObserved (some newer) else .done
    | _ => normalHost request occurrence
  let superseded := Extension.step {} (.command session (some "finish")) supersededHost
  expectDecision "Extension.step: superseded activation preserves the original failure and the observed newer goal"
    (superseded.outcome, superseded.successor.goals)
    (.error "write acknowledgement lost", [(key, newer)])
  expectDecision "Extension.step: superseded activation reports the independently observed newer generation"
    superseded.effects.getLast?
    (some (.log "[cafleet goal] persisted status for session session:"
      "{\"objective\":\"new objective\",\"status\":\"active\",\"generation\":2,\"continuations\":4,\"idle_streak\":1}"))

  let beforeEnqueue : Extension.State :=
    { state with goals := [(key, ⟨"finish", .active, 7, 8, 0⟩)] }
  let failedEnqueue (recovery : Bool) : Extension.HostEvidence := fun request occurrence =>
    match request with
    | .synthetic _ _ _ _ none _ => .failed "enqueue unavailable"
    | .storeGeneration .. => if recovery then .done else .failed "pause unavailable"
    | _ => normalHost request occurrence
  let recovered := Extension.step beforeEnqueue (.event session .succeeded) (failedEnqueue true)
  expectDecision "Extension.step: failed enqueue recovers by pausing the stored goal"
    recovered.successor.goals [(key, ⟨"finish", .paused, 8, 9, 1⟩)]
  let recoveryNotice := "[cafleet goal] paused: the goal cannot continue (enqueue unavailable); " ++
    "the operator resumes it with /cafleet-goal resume"
  expectDecision "Extension.step: failed enqueue recovery notice"
    recovered.effects.getLast?
    (some (.queueCommitted (.synthetic "server" "session" recoveryNotice "queue" (some false) []) "queued"))
  let unrecovered := Extension.step beforeEnqueue (.event session .succeeded) (failedEnqueue false)
  expectDecision "Extension.step: failed enqueue and recovery preserve the last durable active goal"
    unrecovered.successor.goals [(key, ⟨"finish", .active, 7, 9, 1⟩)]
  expectDecision "Extension.step: enqueue recovery failure is logged"
    unrecovered.effects.getLast? (some (.log "[cafleet goal] pausing session session failed:" "pause unavailable"))

#eval checkExtension

private def checkKnownDigest : IO Unit :=
  expectSuccess "Digest.sha256: empty-buffer known-answer test" (Digest.sha256 ⟨#[]⟩)
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

#eval checkKnownDigest

private def checkAgentShellBoundary : IO Unit := do
  let argv := ["cafleet", "message", "show", "42", "--json"]
  expectDecision "Agent.brokerVerb: isolated broker argv"
    (Agent.brokerVerb (.command [] argv)) (some "message show")
  expectDecision "Agent.brokerVerb: same broker argv inside a compound shell invocation"
    (Agent.brokerVerb (.compound [["true"], argv] "true && cafleet message show 42 --json")) none

#eval checkAgentShellBoundary

private def checkAgentReceive : IO Unit := do
  let database : Agent.Database := ⟨"database", none⟩
  let key : Agent.MessageKey := ⟨database, 42, 8⟩
  let director : Agent.Director := ⟨11, 3, database⟩
  let host : Agent.HostEvidence := { reply := fun _ => .unavailable "unexpected broker call" }
  let envelope := "[cafleet #42 from #8] resume your work if something was running | "
  let second := Agent.receive {} (.preview (some director) database (envelope ++ "part: world [2/2]") 100) host
  expectDecision "Agent.receive: no delivery effect until the multipart preview is complete" second.effects []
  let first := Agent.receive second.successor
    (.preview (some director) database (envelope ++ "part: hello  [1/2]") 101) host
  expectDecision "Agent.receive: preserve multipart order and trailing space at the cut"
    first.effects [.received key "hello world" false]
  let duplicate := Agent.receive first.successor
    (.preview (some director) database (envelope ++ "body: hello world") 102) host
  expectDecision "Agent.receive: previously consumed identity has no effects" duplicate.effects []
  let reference := r#"{"event_id":27,"run_id":9,"member_id":8,"fleet_id":3,"director_member_id":11,"kind":"interaction_opened"}"#
  let body := r#"{"event_id":27,"run_id":9,"kind":"interaction_opened","member_id":8,"fleet_id":3,"director_member_id":11,"interaction_id":3,"classification":"permission_request","director_action":{"kind":"review_permission_request","inspect_argv":["cafleet","permission","inspect","3","--event-id","27","--from-member-id","11","--json"]}}"#
  let proposal := Agent.receive {}
    (.preview (some director) database (envelope ++ "body: " ++ reference) 100) host
  expectDecision "Agent.receive: compact receipt persists before any authority-dependent action"
    proposal.effects [.received key reference false, .persisted key .receipt]
  let showRequest := Agent.Request.eventShow key 27 ["cafleet", "event", "show", "27", "--json"]
  let document := "{\"event\":" ++ body ++
    r#","message_id":42,"notification_state":"inbox","run":{"run_id":9,"owner_epoch":4,"current_interaction_id":3,"status":"running"},"interaction":{"interaction_id":3,"run_id":9,"classification":"permission_request","closed_at":null}}"#
  let inspect := ["cafleet", "permission", "inspect", "3", "--event-id", "27", "--from-member-id", "11", "--json"]
  let waiting := Agent.receive proposal.successor (.verify key) host
  expectDecision "Agent.receive: transient broker failure requests only event show"
    waiting.effects [.request showRequest]
  let durableHost :=
    { host with reply := fun request =>
      if request == showRequest then .process 0 document "" else .unavailable "unexpected event show" }
  let verified := Agent.receive waiting.successor (.verify key) durableHost
  let [pending] := verified.successor.pending
    | throw <| IO.userError "Agent.receive: expected one verified pending event"
  let some event := pending.verified
    | throw <| IO.userError "Agent.receive: expected successful verification from the correlated event show"
  expectDecision "Agent.receive: same-key retry derives inspection from the durable event"
    verified.effects [.request showRequest, .persisted key .verified,
      .inspect key inspect]
  let inspected (effects : List Agent.Effect) := effects.filter fun
    | .inspect .. => true
    | _ => false
  let repeated := Agent.receive verified.successor (.verify key) durableHost
  expectDecision "Agent.receive: a live binding authorizes inspection at most once"
    (inspected repeated.effects) []
  let lookalikeHost := { durableHost with
    reply := fun _ => .process 0 (document.replace "\"message_id\":42" "\"message_id\":43") "" }
  let lookalike := Agent.receive proposal.successor (.verify key) lookalikeHost
  let rebound := Agent.receive lookalike.successor (.verify key) durableHost
  expectDecision "Agent.receive: a different associated message confers no authority or retry"
    (inspected lookalike.effects, inspected rebound.effects) ([], [])
  let unbound := Agent.receive proposal.successor (.verify key)
    { host with reply := fun _ => .process 1 "" "Error: Event 27 not found\n" }
  expectDecision "Agent.receive: an ordinary reference lookalike completes as data"
    (unbound.effects, unbound.successor.pending.length) ([.request showRequest], 0)
  let messageShow := Agent.Request.messageShow key ["cafleet", "message", "show", "42", "--json"]
  let recover (state : Agent.State) (text : String) :=
    let template := r#"{"message":{"message_id":42,"from_member_id":8,"to_member_id":11,"text":%TEXT%}}"#
    let message := template.replace "%TEXT%" (Lean.Json.compress (.str text))
    Agent.receive state (.recover (some director) key)
      { host with reply := fun request =>
        if request == messageShow then .process 0 message "" else .unavailable "unexpected message show" }
  let recovered := recover waiting.successor body
  expectDecision "Agent.receive: exact recovery preserves the receive key and replaces its receipt"
    (recovered.effects, recovered.successor.pending.length)
    ([.request messageShow, .received key body true, .persisted key .receipt], 1)
  let full := Agent.receive recovered.successor (.verify key) durableHost
  expectDecision "Agent.receive: exact recovered bytes also authorize the durable inspection"
    (inspected full.effects) [.inspect key inspect]
  let replayed := recover verified.successor body
  let reverified := Agent.receive replayed.successor (.verify key) durableHost
  expectDecision "Agent.receive: exact recovery cannot reauthorize a verified receive key"
    (inspected reverified.effects) []
  let alteredBody := body.replace "\"classification\":\"permission_request\"" "\"classification\":\"question\""
  let altered := recover waiting.successor alteredBody
  let mismatched := Agent.receive altered.successor (.verify key) durableHost
  expectDecision "Agent.receive: matching compact fields cannot validate altered full event bytes"
    (inspected mismatched.effects) []
  let token := String.ofList (List.replicate 64 'a')
  let binding : Agent.RequestBinding := ⟨"database", 27, 9, 3, 4, token, ["allow", "deny"]⟩
  let facts : Agent.OperationEvidence :=
    ⟨"cargo test", ["cargo", "test"], "/project", [], ["workspace"], "current_user", "off", "single_request"⟩
  let capture : Agent.OperationObservation := ⟨binding, 8, .authorizedCapture "capture-1" 55, facts⟩
  let live : Agent.HostEvidence := { host with
    inspection := some r#"{"request":{"output_seq":55}}"#
    operationObservations := [capture] }
  expectDecision "Agent.observedOperation: live capture matches the request and evidenced operation"
    (Agent.observedOperation live event binding facts) (some capture)
  let stale := { live with inspection := some r#"{"request":{"output_seq":56}}"# }
  expectDecision "Agent.observedOperation: a capture at an older sequence supplies no evidence"
    (Agent.observedOperation stale event binding facts) none
  expectDecision "Agent.observedOperation: matching binding cannot substitute different argv evidence"
    (Agent.observedOperation live event binding { facts with arguments := ["cargo", "build"] }) none
  let stalledRef := reference.replace "interaction_opened" "input_delivery_stalled"
  let stalled := Agent.receive {}
    (.preview (some director) database (envelope ++ "body: " ++ stalledRef) 100) host
  for (kind, input, blocker, inspection) in [
      ("review_stalled_delivery", "5", "null", ["cafleet", "member", "capture", "8", "--json"]),
      ("reconcile_uncertain_input", "null", "5", ["cafleet", "input", "show", "5", "--json"])] do
    let event := (stalledRef.dropEnd 1).toString ++
      s!",\"input_id\":{input},\"blocked_by_input_id\":{blocker},\"director_action\":" ++
      "{" ++ s!"\"kind\":\"{kind}\",\"inspect_argv\":" ++
      Lean.Json.compress (.arr (inspection.map Lean.Json.str).toArray) ++ "}}"
    let evidence (ids : String) := { host with
      reply := fun request => if request == showRequest then
        .process 0 ("{\"event\":" ++ event ++
          r#","message_id":42,"notification_state":"inbox","run":{"run_id":9,"owner_epoch":4,"status":"running","unresolved_input_ids":IDS},"interaction":null}"#.replace "IDS" ids) ""
        else .unavailable "unexpected event show" }
    let live := Agent.receive stalled.successor (.verify key) (evidence "[5,6]")
    expectDecision s!"{kind}: the identified unresolved input authorizes inspection"
      (inspected live.effects) [.inspect key inspection]
    let settled := Agent.receive stalled.successor (.verify key) (evidence "[6]")
    expectDecision s!"{kind}: a resolved input retires the proposal while the run is still live"
      (inspected settled.effects, settled.successor.pending.isEmpty) ([], true)

#eval checkAgentReceive

private def deliveryKey : Runner.OperationKey :=
  ⟨⟨"/cafleet.db", "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩, 3, "exec:native"⟩

open Runner Runner.Delivery in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Delivery.preserves_attempt (← `(
    ∀ {active : Active} {obs : StageObservation} {request : WriteRequest}
        {written : WriteResult} {advanced : Advanced},
      advance active obs request written = .ok advanced →
        advanced.next.attempt = active.attempt ∧ advanced.next.target = active.target))
private def checkDelivery : IO Unit := do
  let .ok empty := Terminal.initial 8 80 | throw <| IO.userError "Delivery terminal is invalid"
  let border := String.ofList (List.replicate 80 '─')
  let screen := s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n{border}\r\n  GPT-6\x1b[6;3H"
  let budget := Detector.minimumAttemptMs .codex
  let invocation : Conformance.Delivery := ⟨deliveryKey, 1, .exec, "true", 7, 0, some budget⟩
  let host : Conformance.DeliveryHost :=
    ⟨some "0.177.3", ⟨.codex, Terminal.snapshot (Terminal.feedFinal empty screen.toUTF8),
      .clear, true, false, budget⟩⟩
  let ordinaryBytes := "! \x1b[200~true\x1b[201~".toUTF8.data.toList
  let profile : Runner.Delivery.Program := ⟨some "0.177.3",
    [⟨.literal, ordinaryBytes, 1000⟩, ⟨.submit, [13], 0⟩]⟩
  let ordinary : Runner.WriteRequest := ⟨.ordinary deliveryKey 1, .literal, 7, 0, ordinaryBytes⟩
  let observation : Runner.Delivery.StageObservation := ⟨0, true, true, true, true, .clear⟩
  expectSuccess "Conformance.deliveryTrace: exact native budget starts with bracketed literal"
    (Conformance.deliveryTrace invocation host [⟨observation, some (ordinary, .accepted 18)⟩])
    (.ready profile, [⟨.write ordinary, .firstBytes 18, true⟩])
  let short := { host.observation with remainingMs := budget - 1 }
  expectSuccess "Conformance.deliveryTrace: insufficient native budget queues before writing"
    (Conformance.deliveryTrace { invocation with clientExpires := some (budget - 1) }
      { host with observation := short } [])
    (.queued "delivery_budget_exhausted", [])

private def checkOperationMatching : IO Unit := do
  let operation : Conformance.Operation :=
    ⟨.memberPty, false, [.pty], [.identity "member-pane", .cause "child_write_failed" (some "EIO")]⟩
  let host : Conformance.Host := ⟨[.pty], [("member-pane", "%27".toUTF8)]⟩
  let observed (pane errno wording : String) : List Release.ObservedField :=
    [.exact pane.toUTF8, .cause ⟨"child_write_failed", some errno, wording.toUTF8⟩]
  for (label, platform, fields, expected) in [
      ("substituted identity", host, observed "%27" "EIO" "write failed", true),
      ("host-specific cause wording", host, observed "%27" "EIO" "input/output error", true),
      ("different pane", host, observed "%28" "EIO" "write failed", false),
      ("missing identity", {host with identities := []}, observed "%27" "EIO" "write failed", false),
      ("different errno", host, observed "%27" "EPIPE" "write failed", false)] do
    expectDecision s!"Conformance.operationMatches: {label}"
      (Conformance.operationMatches operation platform .memberRunner fields) expected

#eval checkDelivery
#eval checkOperationMatching

private def runnerDatabase : Lifecycle.DatabaseIdentity := ⟨"/db", "instance", ⟨1, 2⟩⟩

private def runnerPart : Runner.MessagePart := ⟨⟨runnerDatabase, 5⟩, 11, 1⟩

private def checkRunnerTiming : IO Unit := do
  let part := runnerPart
  let nextPart := { part with part := 2 }
  expectExact "Runner.schedule: first regular and occupied opportunity"
    (Runner.schedule {} (some part) 100 true) (⟨true, true⟩, ⟨some 350, some (part, 150)⟩)
  let saved : Runner.Deadlines := ⟨some 350, some (part, 150)⟩
  expectExact "Runner.schedule: no service opportunity preserves both deadlines"
    (Runner.schedule saved (some part) 350 false) (⟨false, false⟩, saved)
  expectExact "Runner.schedule: before the occupied deadline"
    (Runner.schedule saved (some part) 149 true) (⟨false, false⟩, saved)
  expectExact "Runner.schedule: occupied work preserves the regular deadline"
    (Runner.schedule saved (some part) 150 true) (⟨false, true⟩, ⟨some 350, some (part, 200)⟩)
  expectExact "Runner.schedule: changed identity starts a new occupied cadence"
    (Runner.schedule saved (some nextPart) 149 true) (⟨false, true⟩, ⟨some 350, some (nextPart, 199)⟩)
  expectExact "Runner.schedule: coincident due work advances each deadline from now"
    (Runner.schedule ⟨some 350, some (part, 350)⟩ (some part) 351 true)
    (⟨true, true⟩, ⟨some 601, some (part, 401)⟩)

  expectDecision "Runner.attemptDeadline: full five-second attempt" (Runner.attemptDeadline 0 none) 5000
  expectDecision "Runner.attemptDeadline: earlier client expiry" (Runner.attemptDeadline 0 (some 4900)) 4900
  expectDecision "Runner.literalCutoff: 250 ms reserve before the full attempt deadline"
    (Runner.literalCutoff 5000) 4750
  expectDecision "Runner.submitHasMargin: exactly 2250 ms left" (Runner.submitHasMargin 2750 5000) true
  expectDecision "Runner.submitHasMargin: only 2249 ms left" (Runner.submitHasMargin 2751 5000) false
  expectDecision "Runner.verificationCutoff: client expiry clips submit verification"
    (Runner.verificationCutoff 3500 5000) 5000
  let pending : Runner.Verification := { cutoff := 5000, submittedSeq := 10 }
  let clear := { pending with firstBare := some 4905 }
  expectExact "Runner.verifySubmit: first clear observation records the evaluation time"
    (Runner.verifySubmit pending 4900 4905 11 .bare) (.wait clear)
  expectExact "Runner.verifySubmit: 50 ms between acquisitions and 49 ms between evaluations"
    (Runner.verifySubmit clear 4950 4954 12 .bare) (.wait clear)
  expectExact "Runner.verifySubmit: clear evaluations 50 ms apart"
    (Runner.verifySubmit clear 4950 4955 12 .bare) .accepted
  expectExact "Runner.verifySubmit: intervening retained draft resets corroboration"
    (Runner.verifySubmit clear 4925 4925 12 .retained) (.wait pending)
  expectExact "Runner.verifySubmit: without fresh output the evidence cannot corroborate"
    (Runner.verifySubmit clear 4950 4955 10 .bare) (.wait pending)
  let editor : Runner.BareEditor := ⟨0, 0, 40, 120, 120, "boxed", 36, 37⟩
  let moved := { editor with top := 35, bottom := 36 }
  let initial := { clear with cutoff := 5100, bareEditor := some editor }
  let restarted := { initial with firstBare := some 4955, bareEditor := some moved }
  expectExact "Runner.verifySubmit: a changed editable region restarts corroboration"
    (Runner.verifySubmit initial 4950 4955 12 .bare (some moved)) (.wait restarted)
  expectExact "Runner.verifySubmit: the new editor confirms after its own full interval"
    (Runner.verifySubmit restarted 5000 5005 13 .bare (some moved)) .accepted
  expectExact "Runner.verifySubmit: acquired before cutoff, evaluated at cutoff"
    (Runner.verifySubmit clear 4999 5000 12 .bare) .submitUnconfirmed
  expectExact "Runner.verifySubmit: draft retained at cutoff"
    (Runner.verifySubmit pending 5000 5000 12 .retained) .submitUnconfirmed

#eval checkRunnerTiming

private def isDueAccountingRequest (replies : List Runner.Reply) : Runner.Effect → Bool
  | .request id (.account pending 0) =>
    replies.any (fun reply => reply.id == id && reply.request == .account pending 0)
  | _ => false

private def omitDueAccounting (fixture : Runner.Example) : Runner.Observation :=
  let replies := fixture.turns.getLast?.toList.flatMap (·.replies)
  { fixture.observation with
    effects := fixture.observation.effects.filter (fun effect => !isDueAccountingRequest replies effect) }

private def checkPreviewWallStamps : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let [opening, submit, clear, due] := fixture.turns
    | throw <| IO.userError "Runner wall timestamps: expected opening, submit, clearance and retry"
  let [reserveReply, writeReply, busyReply] := opening.replies
    | throw <| IO.userError "Runner wall timestamps: opening requires reservation, write and accounting replies"
  let .reserve owner original := reserveReply.request
    | throw <| IO.userError "Runner wall timestamps: opening reservation reply is missing"
  let [settlementReply] := due.replies
    | throw <| IO.userError "Runner wall timestamps: retry requires one settlement reply"
  let stamps : Runner.PreviewWallStamps :=
    ⟨"2026-02-03T01:02:10+00:00", "2026-02-03T01:02:11+00:00", "2026-02-03T01:02:12+00:00"⟩
  let retryWall := "2026-02-03T01:02:13+00:00"
  let reservation := { original with reservedAt := stamps.reservation }
  let reserve := Runner.Request.reserve owner reservation
  let pending : Runner.Accounting := ⟨owner, reservation, stamps.completion⟩
  let account := Runner.Request.account pending 0
  let opening := { opening with
    previewWallStamps := some stamps
    replies := [{ reserveReply with request := reserve }, writeReply, { busyReply with request := account }] }
  let (waiting, effects) ← requireRunner opening fixture.start
  expectExact "Runner wall timestamps: opening issues the reserved time and original completion time"
    (effects.filter fun | .request .. => true | _ => false)
    [.request reserveReply.id reserve, .request writeReply.id writeReply.request, .request busyReply.id account]
  let attempt : Queue.Attempt := ⟨reservation, stamps.attempt⟩
  expectExact "Runner wall timestamps: busy accounting retains the reservation, attempt and completion"
    (waiting.queued.map (·.previewReservedAt), waiting.attemptEvidence, waiting.pending)
    ([some stamps.reservation], some attempt, some pending)
  let (beforeRetry, _) ← match Runner.run waiting
      [{ submit with wallStamp := stamps.completion }, { clear with wallStamp := stamps.completion }] with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner wall timestamps: accounting prefix: {cause}"
  let retry := { due with wallStamp := retryWall, replies := [{ settlementReply with request := account }] }
  let (settled, effects) ← requireRunner retry beforeRetry
  expectExact "Runner wall timestamps: retry issues only the original accounting request"
    effects [.request settlementReply.id account]
  expectExact "Runner wall timestamps: settlement records the original completion and clears the reservation"
    (settled.queued, settled.pending, settled.writes)
    (fixture.observation.visible.queued.map (fun row => { row with statusTimestamp := stamps.completion }),
      none, beforeRetry.writes)
  let changed := Runner.Request.account { pending with completedAt := retryWall } 0
  let forged := { retry with replies := [{ settlementReply with request := changed }] }
  match Runner.evaluate beforeRetry forged with
  | .error cause =>
    expectExact "Runner wall timestamps: reject a retry-time completion reply"
      cause "inadmissible runner turn"
  | .ok _ => throw <| IO.userError "Runner wall timestamps: accepted a retry-time completion reply"
where
  requireRunner (turn : Runner.Turn) (start : Runner.State) : IO (Runner.State × List Runner.Effect) :=
    match Runner.evaluate start turn with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner wall timestamps: turn {turn.now}: {cause}"

#eval checkPreviewWallStamps

private def checkPendingAccounting : IO Unit := do
  for role in [Runner.Role.member, .director] do
    let fixture := Runner.Witness.pendingAccounting role
    let observation := fixture.observation
    let some previous := fixture.turns.getLast?
      | throw <| IO.userError "Runner.Witness.pendingAccounting: no regular resolution turn"
    let (beforeDue, _) ← match Runner.run fixture.start fixture.turns.dropLast with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"Runner.run: accounting prefix: {cause}"
    let (_, dueEffects) ← match Runner.evaluate beforeDue previous with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"Runner.evaluate: due accounting turn: {cause}"
    let [original] := previous.replies
      | throw <| IO.userError "Runner.Witness.pendingAccounting: expected one due reply"
    let extra := { original with id := { original.id with occurrence := original.id.occurrence + 1 } }
    let unmatched := { previous with replies := previous.replies ++ [extra] }
    expectDecision s!"Runner.entryAdmissible: {repr role} unmatched reply passes entry structure checks"
      (Runner.entryAdmissible beforeDue unmatched) true
    expectDecision s!"Runner.correlatedResponses: {repr role} no actual request matches the extra response"
      (Runner.correlatedResponses beforeDue dueEffects unmatched) false
    match Runner.check fixture.scenario fixture.start (fixture.turns.dropLast ++ [unmatched]) observation with
    | .error cause =>
      expectDecision s!"Conformance.Accepts: {repr role} rejects unmatched response at the turn boundary"
        cause "inadmissible runner turn"
    | .ok () =>
      throw <| IO.userError s!"Conformance.Accepts: {repr role} accepted an unmatched same-invocation response"
    expectDecision s!"Runner.check: {repr role} clearance survives the regular accounting turn"
      (observation.visible.occupied.any (·.savedClear)) true
    let ordinaryDraft := "\x1b[6;1H\x1b[2K\x1b[1m›\x1b[0m x\x1b[6;4H".toUTF8.data.toList
    let release := { previous with now := 300, replies := [], ptyReads := [ordinaryDraft], directorStatus := none }
    let afterRelease := { observation with
      effects := observation.effects ++ [.forwardedOutput ordinaryDraft]
      visible := { observation.visible with occupied := none } }
    expectSuccess s!"Runner.check: {repr role} saved clearance releases the slot with a new ordinary draft"
      (Runner.check fixture.scenario fixture.start (fixture.turns ++ [release]) afterRelease) ()
    let final ← match Runner.run fixture.start (fixture.turns ++ [release]) with
      | .ok (state, _) => pure state
      | .error cause => throw <| IO.userError s!"Runner.run: ordinary draft frame: {cause}"
    if role == .director then
      let binding := Runner.Witness.directorTestIdentity fixture.scenario.owner fixture.scenario.recipient
      expectDecision "Runner.run: Director accounting uses a verified and published binding"
        (final.directorRelay.any fun relay => relay.status.verified &&
          relay.status.binding == some binding && relay.status.publisher.durable.isSome) true

#eval checkPendingAccounting

private def checkDirectorBinding : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .director
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.evaluate: missing Director opening"
  let some host := opening.directorStatus
    | throw <| IO.userError "Runner.evaluate: missing Director registration evidence"
  let noBinding := { opening with replies := [], directorStatus := none }
  match Runner.evaluate fixture.start noBinding with
  | .error cause => expectDecision "Runner.evaluate: a due Director must observe binding" cause "inadmissible runner turn"
  | .ok _ => throw <| IO.userError "Runner.evaluate: accepted a due Director turn without observing binding"
  let manual : Runner.WriteRequest := ⟨.human, .forward, 0, 0, [120]⟩
  let reply : Runner.Reply := ⟨⟨1, 0⟩, .ptyWrite manual, .write (.accepted 1)⟩
  for outcome in [DirectorStatus.BindingObservation.unavailable, .verified none] do
    let passiveHost := { host with
      bindingObservation := some (opening.now, outcome)
      publication := none
      bind := none }
    let passive := { noBinding with directorStatus := some passiveHost, outerReads := [[120]], replies := [reply] }
    let (state, effects) ← match Runner.evaluate fixture.start passive with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"Runner.evaluate: passive Director: {cause}"
    let requests := effects.filterMap fun
      | .request id request => some (id, request)
      | _ => none
    expectExact "Runner.evaluate: unbound Director permits manual input and holds automatic preview"
      (requests, state.directorBound, state.queued)
      ([(⟨1, 0⟩, .ptyWrite manual)], false, opening.inserts)

private def checkOrderedReplies : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.evaluate: missing multi-request opening"
  for (label, replies) in [
      ("reverse ordered responses", opening.replies.reverse),
      ("omitted accounting outcome", opening.replies.dropLast)] do
    match Runner.evaluate fixture.start { opening with replies } with
    | .error cause => expectDecision s!"Runner.evaluate: {label}" cause "inadmissible runner turn"
    | .ok _ => throw <| IO.userError s!"Runner.evaluate: accepted {label}"

#eval checkDirectorBinding
#eval checkOrderedReplies

private def checkRequestProcessLoss : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.evaluate: missing process-loss opening"
  let requests := fun (effects : List Runner.Effect) => effects.filterMap fun
    | .request id request => some (id, request)
    | _ => none
  for lostAt in [0, 1] do
    let some lost := opening.replies[lostAt]?
      | throw <| IO.userError "Runner.evaluate: process-loss control is missing its request"
    let preceding := opening.replies.take lostAt
    let turn := { opening with replies := preceding ++ [{ lost with response := .processLost }] }
    let (next, effects) ← match Runner.evaluate fixture.start turn with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"Runner.evaluate: process loss at {lostAt}: {cause}"
    let expected := (preceding ++ [lost]).map fun reply => (reply.id, reply.request)
    expectExact "Runner.evaluate: process loss halts requests at the observed boundary" (requests effects) expected
    expectExact "Runner.evaluate: process loss fences without an orderly exit"
      (next.status, next.processLost, next.fenced, effects.any fun effect =>
        match effect with | .exit _ => true | _ => false) (.lost, true, true, false)
    let sameOwner : Runner.Turn := {
      now := 50
      owner := opening.owner
      wallStamp := opening.wallStamp
      reopen := some { next.scenario with invocation := next.scenario.invocation + 1 } }
    expectDecision "Runner.evaluate: process loss requires a different verified owner"
      (Runner.entryAdmissible next sameOwner) false
    if lostAt == 0 then
      expectExact "Runner.evaluate: process loss before PTY I/O leaves no write history" next.writes []
      expectExact "Runner.evaluate: process loss before reserve confirmation keeps the original row"
        next.queued opening.inserts
    else
      let .ptyWrite write := lost.request
        | throw <| IO.userError "Runner.evaluate: expected an outstanding process at a PTY write"
      expectExact "Runner.evaluate: process loss at a write preserves possible I/O"
        next.writes [⟨lost.id, write, .possibleIO⟩]
      expectDecision "Runner.evaluate: process loss preserves the reservation for verified recovery"
        (next.queued.any fun row => row.previewTotal == 1 && row.previewWritten == 0) true
    let prior := next.scenario.owner
    let owner := { prior with
      epoch := prior.epoch + 1
      process := ⟨prior.process.pid + 1, "replacement"⟩
      nonce := "replacement" }
    let scenario := { next.scenario with owner, invocation := next.scenario.invocation + 1 }
    let takeover := { sameOwner with
      owner := .verified owner
      priorOwner := .absent
      reopen := some scenario
      service := false }
    let (recovered, recoveryEffects) ← match Runner.evaluate next takeover with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"Runner.evaluate: verified process-loss takeover: {cause}"
    let expectedRows := if lostAt == 0 then opening.inserts else opening.inserts.map fun row =>
      { row with status := "uncertain", statusTimestamp := opening.wallStamp }
    expectExact "Runner.evaluate: verified takeover retires only the reserved preview"
      (recovered.scenario, recovered.status, recovered.processLost, recovered.queued, recovered.writes)
      (scenario, .running, false, expectedRows, next.writes)
    expectExact "Runner.evaluate: takeover issues no new request for the old attempt" (requests recoveryEffects) []

#eval checkRequestProcessLoss

open Runner Runner.WriteBoundary in
private def recordedWriteReceipt (before : State) (turn : Runner.Turn)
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

open Runner.WriteBoundary in
private def checkNotificationSubmitAuthority : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let [original, submit, clear, _] := fixture.turns
    | throw <| IO.userError "expected the notification accounting, submit and clearance turns"
  let opening := { original with
    replies := original.replies.map fun reply =>
      match reply.request with
      | .account .. => { reply with response := .accounting (.committed true) }
      | _ => reply }
  let run (label : String) (state : Runner.State) (turn : Runner.Turn) :
      IO (Runner.State × List Runner.Effect) := do
    match Runner.evaluate state turn with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.evaluate: {label}: {cause}"
  let observe (state : Runner.State) (now : Nat) (reads : List (List UInt8)) : Runner.Turn :=
    let terminal := reads.foldl (fun term raw => (Terminal.feed term ⟨raw.toArray⟩).1) state.terminal
    { now, owner := opening.owner, wallStamp := opening.wallStamp, ptyReads := reads
      paneLocked := true, drainedAt := some (Terminal.snapshot terminal).screenSeq
      drainAcquiredAt := some now, drain := some (Runner.DrainInput.quiescent now) }
  let (occupied, _) ← run "open accounted preview" fixture.start opening
  let some enter := occupied.enter
    | throw <| IO.userError "accounted preview requires Enter authority"
  let withQueueHint (reads : List (List UInt8)) (column : Nat) := reads ++
    [s!"\x1b[8;1H\x1b[2K  \x1b[1mtab\x1b[0m to queue message\x1b[6;{column}H".toUTF8.data.toList]
  let queuedDraft := withQueueHint submit.ptyReads 24
  let queuedEmpty := withQueueHint clear.ptyReads 3
  let inspect (role : Runner.Role) (reads : List (List UInt8)) :=
    let terminal := reads.foldl (fun term raw => (Terminal.feed term ⟨raw.toArray⟩).1) fixture.start.terminal
    Runner.Editor.inspect .codex role (Terminal.snapshot terminal)
  for role in [Runner.Role.member, .director] do
    let draft := inspect role queuedDraft
    expectDecision "the styled native queue hint is present in the occupied frame" draft.queued true
    expectExact "the styled native queue hint preserves exact occupied-literal verification"
      (draft.compareNotification "[cafleet #1 from #3]" enter.literal) .complete
  let fresh := inspect .member queuedEmpty
  expectDecision "the styled native queue hint is present in verified empty chat"
    (fresh.queued && fresh.cleared) true
  expectExact "the styled native queue hint holds fresh notification admission"
    (fresh.notificationInsertion enter.literal) none
  let write : Runner.WriteRequest := ⟨.message enter.part, .submit, enter.attempt, 0, [13]⟩
  let matched := observe occupied 50 queuedDraft
  let eligible := { matched with replies := [⟨occupied.nextId, .ptyWrite write, .outstanding⟩] }
  let (issued, effects) ← run "exact staged literal authorizes Enter" occupied eligible
  let placement : Storage.Placement := ⟨fixture.scenario.recipient, "session", "server", "tmux",
    "codex", opening.wallStamp, 0, .left, some ⟨"@1", "worker", "%2"⟩⟩
  let binding := Binding.member placement
  let receipt ← recordedWriteReceipt occupied eligible binding
  let ledger := Ledger.openFor occupied binding
  match checkEvaluated ledger occupied eligible [receipt] issued effects with
  | .ok _ => pure ()
  | .error cause => throw <| IO.userError s!"Runner.WriteBoundary: exact staged literal: {cause}"
  let (id, emitted, due, checkpoint) :: history := issued.notificationCheckpoints
    | throw <| IO.userError "automatic Enter has no checkpoint"
  let forged := { issued with notificationCheckpoints :=
    (id, emitted, { due with occupied := false }, checkpoint) :: history }
  match checkEvaluated ledger occupied eligible [receipt] forged effects with
  | .error cause =>
    expectExact "automatic Enter requires its occupied inspection checkpoint"
      cause s!"notification write boundary rejected the issued request: {repr Failure.requestMismatch}"
  | .ok _ => throw <| IO.userError "accepted an automatic Enter checkpoint with occupied due false"
  let edited := "\x1b[6;1H\x1b[2K\x1b[1m›\x1b[0m revised\x1b[6;10H".toUTF8.data.toList
  let (conflict, effects) ← run "verified draft conflicts with the staged literal" occupied
    (observe occupied 50 [edited])
  expectExact "verified content conflict forwards only child output" effects [.forwardedOutput edited]
  let (restored, effects) ← run "original literal reappears after the conflict" conflict
    (observe conflict 600050 submit.ptyReads)
  expectExact "restoring the literal leaves automatic Enter disarmed" effects
    (submit.ptyReads.map Runner.Effect.forwardedOutput)
  let (cleared, effects) ← run "editor is cleared without a manual submit" restored
    (observe restored 600100 clear.ptyReads)
  expectExact "clear alone writes no input" effects (clear.ptyReads.map Runner.Effect.forwardedOutput)
  expectDecision "clear alone retains the occupied notification" cleared.occupied.isSome true
  let manual : Runner.WriteRequest := ⟨.human, .forward, cleared.occurrence, 0, [13]⟩
  let manualTurn := { observe cleared 600150 submit.ptyReads with
    outerReads := [[13]], replies := [⟨cleared.nextId, .ptyWrite manual, .write (.accepted 1)⟩] }
  let (submitted, effects) ← run "manual Enter follows a verified chat frame" cleared manualTurn
  expectExact "manual Enter forwards exactly once" effects
    (submit.ptyReads.map Runner.Effect.forwardedOutput ++ [.request cleared.nextId (.ptyWrite manual)])
  expectDecision "manual Enter establishes a verified submit boundary"
    (submitted.outer.verifiedSubmit.isSome && submitted.occupied.any (·.submittedAt.isSome)) true
  let (released, _) ← run "a new empty repaint follows manual Enter" submitted
    (observe submitted 600200 queuedEmpty)
  expectExact "post-submit empty repaint releases the slot with the styled native queue hint"
    released.occupied none

#eval checkNotificationSubmitAuthority

private def checkOrdinaryAfterPreviewFence : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.run: missing preview accounting turn"
  let fence := { opening with
    replies := opening.replies.map fun reply =>
      match reply.request with
      | .account .. => { reply with response := .accounting (.failure .verify .other false (.succeeded true)) }
      | _ => reply }
  let (cleared, _) ← match Runner.run fixture.start (fence :: (fixture.turns.drop 1).take 2) with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.run: fenced preview prefix: {cause}"
  expectDecision "Runner.run: manual clearance leaves the message fence but releases the slot"
    (cleared.fenced, cleared.occupied.isNone) (true, true)
  let owner := cleared.scenario.owner
  let payload : Runner.Submission := ⟨"prompt-after-preview-fence", .prompt, "echo", 5000⟩
  let key : Runner.OperationKey := ⟨owner.database, owner.runId, payload.operationKey⟩
  let .ok (.new identity) := Runner.preflight key payload cleared.scenario.recipient.toNat
    owner.epoch cleared.input.nextInputId 250 cleared.input.receipts
    | throw <| IO.userError "Runner.evaluate: expected a fresh ordinary input identity"
  let insert := Runner.Request.receipt (.insert identity .immediate { method := some .profile })
  let prompt : Runner.Turn := {
    now := 250
    owner := .verified owner
    wallStamp := opening.wallStamp
    paneLocked := true
    drain := some (Runner.DrainInput.quiescent 250)
    submissions := [payload]
    replies := [⟨cleared.nextId, insert, .storage .committed⟩] }
  let requests := fun (effects : List Runner.Effect) => effects.filterMap fun
    | .request id request => some (id, request)
    | _ => none
  let (bound, effects) ← match Runner.evaluate cleared prompt with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.evaluate: ordinary input with preview fenced: {cause}"
  expectExact "Runner.evaluate: preview fence leaves the ordinary receipt transaction available"
    (requests effects) [(cleared.nextId, insert)]
  let bytes := "\x1b[200~echo\x1b[201~".toUTF8.data.toList
  let write : Runner.WriteRequest := ⟨.ordinary key identity.inputId, .literal, cleared.nextId.occurrence, 0, bytes⟩
  let writing := { prompt with
    now := 251
    drain := some (Runner.DrainInput.quiescent 251)
    submissions := []
    replies := [⟨bound.nextId, .ptyWrite write, .write (.accepted bytes.length)⟩] }
  let (active, emitted) ← match Runner.evaluate bound writing with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.evaluate: ordinary PTY with preview fenced: {cause}"
  expectExact "Runner.evaluate: ordinary work resumes and the affected preview remains fenced"
    (requests emitted, active.fenced, active.queued) ([(bound.nextId, .ptyWrite write)], true, cleared.queued)
  let lost := { prompt with owner := .lost, replies := [] }
  match Runner.evaluate cleared lost with
  | .error cause =>
    expectDecision "Runner.evaluate: rejects a submission from the lost owner"
      cause "inadmissible runner turn"
  | .ok _ => throw <| IO.userError "Runner.evaluate: accepted a submission from the lost owner"

#eval checkOrdinaryAfterPreviewFence

private def checkAccountingTransactionEvidence : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.evaluate: missing accounting-transaction fixture"
  for (label, response, expected, retain, discard) in [
      ("busy before transaction", Runner.Response.accounting (.failure .begin .busy true .notAttempted),
        Runner.AccountingDecision.retry, true, false),
      ("locked update and confirmed rollback", .accounting (.failure .update .locked false (.succeeded true)),
        .retry, true, false),
      ("busy commit and failed rollback", .accounting (.failure .commit .busy false (.failed false)),
        .fenced true .rollbackFailure, false, true),
      ("unconfirmed accounting", .noResponse, .fenced false .ambiguousCommit, false, false)] do
    let turn := { opening with
      replies := opening.replies.map fun reply =>
        match reply.request with
        | .account .. => { reply with response }
        | _ => reply }
    let (next, effects) ← match Runner.evaluate fixture.start turn with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"Runner.evaluate: {label}: {cause}"
    expectExact s!"Runner.evaluate: {label} transaction decision" response.accountingDecision expected
    expectExact s!"Runner.evaluate: {label} pending accounting and connection disposition"
      (next.pending.isSome, next.fenced, effects.contains .discardAccountingConnection)
      (retain, !retain, discard)

#eval checkAccountingTransactionEvidence

private def checkRuntimeReferencePlanning : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let owner := fixture.scenario.owner
  let database := owner.database
  let limit : Nat := 9223372036854775807
  let eventOwner := { owner with runId := limit - 1 }
  let sender := limit - 2
  let fleet := limit - 3
  let recipient := limit - 4
  let messageId := limit - 5
  let run : Events.Run := ⟨eventOwner, sender, fleet, recipient, "codex", some "0.177.3", .running, none, none⟩
  let context : Events.Context := ⟨eventOwner, database, .live,
    ⟨fleet, fleet, recipient, true, true, true⟩, [], .ok database.canonicalPath, ⟨limit, 1, messageId⟩⟩
  let stamp := "2026-02-03T01:02:00+00:00"
  let .ok evidence := Events.lifecycleEvidence run "runner-lifecycle" 0
    | throw <| IO.userError "runtime reference fixture requires valid lifecycle evidence"
  let transition : Events.Transition := ⟨eventOwner.runId, 1, stamp, evidence, .exited (some 0) none⟩
  let .ok (durable, event, true) := Events.persist ⟨run, [], [], [], []⟩ context transition
    | throw <| IO.userError "runtime reference fixture requires a newly persisted event"
  let [stored] := durable.messages
    | throw <| IO.userError "runtime reference fixture requires exactly one durable message"
  expectExact "the durable event and its associated message store identical full bytes" stored.text event.payload
  let row : Storage.MessageRow := {
    id := messageId, sender, recipient, createdAt := stamp, status := "queued",
    statusTimestamp := stamp, text := stored.text }
  let bound : Runner.HeadAssociation := ⟨database, row.id, .ok (some ⟨durable, context, event⟩)⟩
  let reference := "{" ++ s!"\"event_id\":{limit},\"run_id\":{eventOwner.runId},\"member_id\":{sender}," ++
    s!"\"fleet_id\":{fleet},\"director_member_id\":{recipient},\"kind\":\"runner_exited\"" ++ "}"
  let literal := Runner.notificationEnvelope row.id row.sender ++ " | body: " ++ reference
  let reserve := Runner.Request.reserve owner ⟨row.recipient, row.id, 1, 0, stamp⟩
  let write : Runner.WriteRequest := ⟨.message ⟨⟨database, row.recipient⟩, row.id, 1⟩, .literal, 1, 0,
    ("\x1b[200~" ++ literal ++ "\x1b[201~").toUTF8.data.toList⟩
  let expected := [Runner.Effect.request ⟨1, 0⟩ reserve, .request ⟨1, 1⟩ (.ptyWrite write)]
  let opening (columns : Nat) : IO (Runner.State × Runner.Turn) := do
    let scenario := { fixture.scenario with recipient := row.recipient, cols := columns }
    let .ok start := Runner.create scenario
      | throw <| IO.userError "runtime reference fixture requires usable terminal dimensions"
    let border := String.ofList (List.replicate columns '─')
    let paint := s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n{border}\r\n  GPT-6\x1b[6;3H"
    let terminal := (Terminal.feed start.terminal paint.toUTF8).1
    return (start, {
      now := 0, owner := .verified owner, wallStamp := stamp, ptyReads := [paint.toUTF8.data.toList]
      inserts := [row], headAssociation := some bound, paneLocked := true,
      drainedAt := some (Terminal.snapshot terminal).screenSeq, drainAcquiredAt := some 0,
      drain := some (Runner.DrainInput.quiescent 0) })
  let (wideStart, wide) ← opening 120
  let wide := { wide with replies := [⟨⟨1, 0⟩, reserve, .storage .committed⟩,
    ⟨⟨1, 1⟩, .ptyWrite write, .outstanding⟩] }
  let requests := fun (effects : List Runner.Effect) => effects.filter fun
    | .request .. => true
    | _ => false
  let planned ← compare wideStart wide
  expectExact "a bound event writes one exact maximum-width reference literal"
    (requests planned.effects) expected
  let (narrowStart, narrow) ← opening 40
  let held ← compare narrowStart narrow
  expectExact "a narrow pane holds the full reference with no reservation or PTY write"
    (requests held.effects, held.candidate) ([], none)
  for (label, evidence) in [
      ("missing evidence", none),
      ("association lookup failure", some { bound with result := .error "busy" }),
      ("mismatched database", some { bound with database := { database with instanceId := "other" } }),
      ("mismatched selected message", some { bound with messageId := row.id + 1 })] do
    let step ← compare wideStart { wide with replies := [], headAssociation := evidence }
    expectExact s!"{label}: no reservation or PTY write" (requests step.effects, step.candidate) ([], none)
  let altered := { wide with replies := [], inserts := [{ row with text := row.text ++ " " }] }
  let step ← compare wideStart altered
  expectExact "bound lookup rejects even a one-byte change to the selected durable message"
    (requests step.effects, step.candidate) ([], none)
  let multipart := Runner.Request.reserve owner ⟨row.recipient, row.id, 2, 0, stamp⟩
  let ordinary := { wide with
    replies := [⟨⟨1, 0⟩, multipart, .storage .rolledBack⟩]
    planningClock := some { deadline := 1, fitSamples := [0, 0, 0, 0, 0] }
    headAssociation := some (.ordinary database row.id) }
  let step ← compare wideStart ordinary
  let some plan := step.candidate
    | throw <| IO.userError "the byte-identical unbound message requires an ordinary multipart plan"
  expectExact "the unbound body splits into two ordinary parts" plan.parts.length 2
  expectExact "ordinary parts preserve the entire unbound body in order"
    (String.join plan.parts) stored.text
  expectExact "Runner and Planning reserve the same ordinary multipart count" (requests step.effects)
    [.request ⟨1, 0⟩ multipart]
where
  compare (start : Runner.State) (turn : Runner.Turn) : IO Runner.Planning.StepView := do
    let effects ← match Runner.evaluate start turn with
      | .ok (_, effects) => pure effects
      | .error cause => throw <| IO.userError s!"runtime reference runner turn: {cause}"
    let step ← match Runner.Planning.evaluate (Runner.Planning.start start) turn with
      | .ok (_, step) => pure step
      | .error cause => throw <| IO.userError s!"runtime reference planning turn: {cause}"
    expectExact "Runner and Planning agree on the selected association" step.effects effects
    return step

#eval checkRuntimeReferencePlanning

private def checkPlanningYield : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some original := fixture.turns.head?
    | throw <| IO.userError "Runner.Planning: missing initial editor observation"
  let some originalRow := original.inserts.head?
    | throw <| IO.userError "Runner.Planning: missing queued head"
  let row := { originalRow with text := String.ofList (List.replicate 16385 'a') }
  let submission : Runner.Submission := ⟨"expired-during-planning", .prompt, "echo", 0⟩
  let yielding := { original with
    inserts := [row]
    replies := []
    submissions := [submission]
    planningPending := true }
  let beforeDue : Runner.Turn := {
    now := 249, owner := original.owner, wallStamp := original.wallStamp
    headAssociation := yielding.headAssociation }
  let turns := [yielding, beforeDue]
  let (actual, steps) ← match Runner.Planning.replay fixture.start turns with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Planning: yielded trace: {cause}"
  let key : Runner.OperationKey :=
    ⟨fixture.scenario.owner.database, fixture.scenario.owner.runId, submission.operationKey⟩
  expectExact "Runner.Planning: yielded turn preserves ordinary work and issues no preview request"
    actual.effects (original.ptyReads.map Runner.Effect.forwardedOutput ++
      [.inputResult key .absent (some "ordinary input is held before insertion")])
  expectExact "Runner.Planning: the yielded head stays unreserved and running"
    (actual.visible.queued, actual.status) ([row], .running)
  expectDecision "Runner.Planning: the first turn yields and the pre-cadence turn bypasses work"
    (steps.map (·.decision)) [.yielded, .bypass]
  expectExact "Runner.Planning: the real fold budget stops before fit checks or admission"
    (steps.map (fun step => (step.work.foldedBytes, step.work.fitChecks, step.candidate.isNone)))
    [(16384, 0, true), (0, 0, true)]
  let .ok (staged, _) := Runner.Planning.evaluate (Runner.Planning.start fixture.start) yielding
    | throw <| IO.userError "Runner.Planning: could not inspect yielded state"
  let .ok (elapsed, _) := Runner.Planning.evaluate staged beforeDue
    | throw <| IO.userError "Runner.Planning: could not inspect non-due state"
  expectExact "Runner.Planning: yielding preserves the clock and regular deadline"
    (elapsed.runner.clock, elapsed.runner.deadlines.regular) (249, some 250)
  match Runner.Planning.replay fixture.start [{ yielding with planningPending := false }] with
  | .error _ => pure ()
  | .ok _ => throw <| IO.userError "Runner.Planning: accepted a yielded turn with planningPending false"

private def checkPlanningBudgetEdges : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.Planning: missing initial editor observation"
  let some row := opening.inserts.head?
    | throw <| IO.userError "Runner.Planning: missing queued head"
  for (name, body, trailing, folded) in [
      ("CRLF crosses the fold budget", String.ofList (List.replicate 16383 'a') ++ "\r\n", 2, 16385),
      ("trailing scan hits the budget", String.ofList (List.replicate 16384 ' '), 16384, 0)] do
    let first := { opening with
      inserts := [{ row with text := body }]
      replies := []
      planningPending := true
      planningClock := if folded > 0 then some { deadline := 20, fitSamples := [0, 20] } else none }
    let (next, step) ← match Runner.Planning.evaluate (Runner.Planning.start fixture.start) first with
      | .ok result => pure result
      | .error cause => throw <| IO.userError s!"{name}: {cause}"
    expectExact s!"{name}: consumed bytes" (step.work.trailingBytes, step.work.foldedBytes)
      (trailing, folded)
    expectDecision s!"{name}: enters fitting when the body is fully folded"
      (decide (0 < step.work.fitChecks)) (decide (0 < folded))
    expectExact s!"{name}: yield forwards output alone"
      step.effects (opening.ptyReads.map Runner.Effect.forwardedOutput)
    expectExact s!"{name}: durable head remains queued and unreserved"
      next.runner.visible.queued [{ row with text := body }]

#eval checkPlanningBudgetEdges

private def checkPlanningClockBoundary : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner.Planning: missing initial editor observation"
  let some row := opening.inserts.head?
    | throw <| IO.userError "Runner.Planning: missing queued head"
  let body := String.ofList (List.replicate 1024 'a')
  let first := { opening with
    inserts := [{ row with text := body }]
    replies := []
    planningPending := true
    planningClock := some { deadline := 20, fitSamples := [20] } }
  let (saved, step) ← match Runner.Planning.evaluate (Runner.Planning.start fixture.start) first with
    | .ok value => pure value
    | .error cause => throw <| IO.userError s!"Runner.Planning: fit at equality: {cause}"
  expectExact "Runner.Planning: equality yields before the first fit iteration"
    (step.decision, step.work.fitCutoff, step.work.fitChecks) (.yielded, true, 0)
  expectExact "Runner.Planning: equality emits output with no reservation or literal"
    step.effects (opening.ptyReads.map Runner.Effect.forwardedOutput)

  let resume := { first with
    now := 250
    inserts := []
    ptyReads := []
    drainedAt := none
    drainAcquiredAt := none
    drain := some (Runner.DrainInput.quiescent 250)
    planningClock := some { deadline := 251, fitSamples := [250, 251] } }
  let (_, resumed) ← match Runner.Planning.evaluate saved resume with
    | .ok value => pure value
    | .error cause => throw <| IO.userError s!"Runner.Planning: same editor: {cause}"
  expectExact "Runner.Planning: same editor resumes fitting without folding again"
    (resumed.resumed, resumed.work.foldedBytes, resumed.work.fitChecks, resumed.work.fitCutoff)
    (true, 0, 1, true)
  expectExact "Runner.Planning: continued yield produces no effects" resumed.effects []
  let (invalidated, held) ← match Runner.Planning.evaluate saved
      { resume with headAssociation := none, planningPending := false, planningClock := none } with
    | .ok value => pure value
    | .error cause => throw <| IO.userError s!"Runner.Planning: missing fresh head association: {cause}"
  expectExact "Runner.Planning: missing association discards tentative fit work without I/O"
    (invalidated.tentative.isNone, held.candidate, held.effects) (true, none, [])
  match Runner.Planning.evaluate saved { resume with planningClock := none } with
  | .error cause =>
    expectExact "Runner.Planning: resuming a fit requires clock samples"
      cause "planning clock samples differ from the observed fit iterations"
  | .ok _ => throw <| IO.userError "Runner.Planning accepted a resumed fit without clock evidence"

  let border := String.ofList (List.replicate 79 '─')
  let paint := s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n{border}\r\n  GPT-6\x1b[6;3H"
  let changed := { resume with resize := some (8, 79), ptyReads := [paint.toUTF8.data.toList] }
  let (_, restarted) ← match Runner.Planning.evaluate saved changed with
    | .ok value => pure value
    | .error cause => throw <| IO.userError s!"Runner.Planning: changed editor: {cause}"
  expectExact "Runner.Planning: a changed editor starts folding from the original bytes"
    (restarted.resumed, restarted.work.foldedBytes, restarted.work.fitChecks, restarted.work.fitCutoff)
    (false, 1024, 1, true)
  expectExact "Runner.Planning: changed editor forwards output without reservation or literal"
    restarted.effects (changed.ptyReads.map Runner.Effect.forwardedOutput)

  let reversed := { resume with
    planningClock := some { deadline := 251, fitSamples := [250, 249, 251] } }
  match Runner.Planning.evaluate saved reversed with
  | .error cause =>
    expectExact "Runner.Planning rejects a decreasing fit clock"
      cause "planning clock samples differ from the observed fit iterations"
  | .ok _ => throw <| IO.userError "Runner.Planning accepted decreasing fit samples"

#eval checkPlanningClockBoundary

private def checkPlanningAccountingPriority : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let [_, _, clear, due] := fixture.turns
    | throw <| IO.userError "Runner.Planning: missing clearance or accounting turn"
  let (prior, _) ← match Runner.run fixture.start fixture.turns.dropLast with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Planning: accounting prefix: {cause}"
  let (after, effects) ← match Runner.evaluate prior due with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Planning: due accounting turn: {cause}"
  let (actual, steps) ← match Runner.Planning.replay prior [due] with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Planning: due accounting trace: {cause}"
  expectDecision "Runner.Planning: due accounting bypasses planning" (steps.map (·.decision)) [.bypass]
  expectExact "Runner.Planning: due accounting and occupied state follow the actual runner turn"
    actual ⟨effects, after.visible, after.status⟩
  let originalRow ← match after.queued.head? with
    | some row => pure row
    | none => throw <| IO.userError "Runner.Planning: missing the accounted row"
  let row := { originalRow with
    id := 2
    status := "queued"
    previewTotal := 0
    previewWritten := 0
    previewReservedAt := none
    text := String.ofList (List.replicate 16385 'a') }
  let draft := "\x1b[6;1H\x1b[2K\x1b[1m›\x1b[0m x\x1b[6;4H".toUTF8.data.toList
  let release : Runner.Turn := {
    now := 300
    owner := due.owner
    wallStamp := due.wallStamp
    ptyReads := [draft]
    inserts := [row]
    headAssociation := some (.ordinary after.scenario.owner.database row.id)
    paneLocked := true
    drain := some (Runner.DrainInput.quiescent 300)
    planningPending := false }
  let (released, steps) ← replay "occupied release in a draft" after release
  expectDecision "an occupied editor suppresses fitting the next row" (steps.map (·.decision)) [.bypass]
  expectExact "saved clearance releases the slot and preserves the ordinary draft"
    (released.visible.occupied, released.effects) (none, [.forwardedOutput draft])
  let empty := { release with ptyReads := clear.ptyReads, planningPending := true }
  let (released, steps) ← replay "occupied release in an empty editor" after empty
  expectDecision "the empty editor permits bounded fitting of the next row"
    (steps.map (·.decision)) [.yielded]
  expectExact "occupied inspection releases the slot before planning yields"
    (released.visible.occupied, released.effects) (none, clear.ptyReads.map Runner.Effect.forwardedOutput)
where
  replay (label : String) (state : Runner.State) (turn : Runner.Turn) :
      IO (Runner.Observation × List Runner.Planning.StepView) :=
    match Runner.Planning.replay state [turn] with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Planning: {label}: {cause}"

#eval checkPlanningYield
#eval checkPlanningAccountingPriority

run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Planning.Trace.runner_trace (← `(
    ∀ {initial : Runner.State} {turns : List Runner.Turn}
        {actual : Runner.Observation} {steps : List Runner.Planning.StepView},
      Runner.Planning.Trace initial turns actual steps →
      ∃ final, Runner.Trace initial turns actual.effects final ∧
        final.visible = actual.visible ∧ final.status = actual.status))
  checkTheorem `Runner.Planning.Trace.runner_check (← `(
    ∀ {invocation : Runner.Scenario} {initial : Runner.State} {turns : List Runner.Turn}
        {actual : Runner.Observation} {steps : List Runner.Planning.StepView},
      initial.scenario = invocation → Runner.Planning.Trace initial turns actual steps →
      Runner.check invocation initial turns actual = .ok ()))
  checkTheorem `Conformance.planning_runner (← `(
    ∀ {invocation : Runner.Scenario} {start : Runner.Checked.State} {turns : List Conformance.Turn}
        {actual : Runner.Observation} {steps : List Runner.Planning.StepView},
      Conformance.Accepts (.planning invocation) (.runner start) turns (.planning actual steps) →
      Conformance.Accepts (.runner invocation) (.runner start) turns (.runner actual)))

example (invocation : Runner.Scenario) (start : Runner.Checked.State) (turns : List Conformance.Turn)
    (actual : Runner.Observation) (steps : List Runner.Planning.StepView) :
    Conformance.Accepts (.planning invocation) (.runner start) turns (.planning actual steps) ↔
      ∃ raw, turns = raw.map Conformance.Turn.runner ∧ Runner.Checked.Reachable start ∧
        Runner.Checked.replay invocation start raw = .ok (actual, steps) :=
  Iff.rfl

open Runner Runner.WriteBoundary in
private def checkRunnerWriteEvidence : IO Unit := do
  let .ok start := create Crash.scenario
    | throw <| IO.userError "Runner.WriteBoundary: cannot create strict fixture"
  let some rawOpening := Crash.multipartBeforeCrash.head?
    | throw <| IO.userError "Runner.WriteBoundary: missing strict fixture opening"
  let opening := { rawOpening with
    planningClock := some { deadline := rawOpening.now + 1, fitSamples := List.replicate 12 rawOpening.now } }
  let placement : Storage.Placement := ⟨2, "session", "server", "tmux", "codex", opening.wallStamp,
    0, .left, some ⟨"@1", "worker", "%2"⟩⟩
  let binding := Binding.member placement
  let receipt ← recordedWriteReceipt start opening binding
  expectExact "Runner.WriteBoundary: the raw turn issues the exact first literal"
    (receipt.id, receipt.write) (⟨1, 1⟩, Crash.firstWrite)
  let strict := Runner.Checked.start start [⟨start.scenario.owner, binding⟩]
  let (final, effects, _) ← match Runner.Checked.run strict [(opening, [receipt])] with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.Checked: valid write transaction: {cause}"
  let observation : Runner.Observation := ⟨effects, final.planning.runner.visible, final.planning.runner.status⟩
  expectDecision "Runner.Checked: valid evidence admits the exact first literal"
    (observation.effects.contains (.request ⟨1, 1⟩ (.ptyWrite Crash.firstWrite))) true
  let key : AttemptKey := ⟨1, Crash.firstWrite.target, Crash.firstWrite.attempt⟩
  expectExact "Runner.Checked: the opening literal records one anchor under the pinned registration"
    (final.ledger.registrations, final.ledger.attempts) ([⟨start.scenario.owner, binding⟩], [(key, receipt.anchor)])
  let [checkpoint] := final.planning.runner.notificationCheckpoints
    | throw <| IO.userError "Runner.WriteBoundary: opening literal must record one checkpoint"
  for (label, checkpoints) in [("missing", []), ("duplicate", [checkpoint, checkpoint])] do
    let changed := { final.planning.runner with notificationCheckpoints := checkpoints }
    match checkEvaluated strict.ledger start opening [receipt] changed effects with
    | .error cause =>
      expectExact s!"Runner.WriteBoundary: {label} issuance checkpoint"
        cause "notification issuance checkpoints differ from actual effects"
    | .ok _ => throw <| IO.userError s!"Runner.WriteBoundary: accepted a {label} issuance checkpoint"
  let evidence := receipt.evidence
  let readable := { evidence with readiness := { evidence.readiness with outer := .bytes [13] } }
  for (label, observed, cause) in [
      ("missing immediate transaction", { evidence with transaction := none }, Failure.transactionUnavailable),
      ("newly readable keyboard input", readable, .outerNotReady)] do
    let changed := { receipt with evidence := observed }
    match Runner.Checked.check start.scenario strict [(opening, [changed])] observation with
    | .error actual =>
      expectDecision s!"Runner.Checked: {label}" actual
        s!"notification write boundary rejected the issued request: {repr cause}"
    | .ok () => throw <| IO.userError s!"Runner.Checked: accepted {label}"

#eval checkRunnerWriteEvidence

open Runner Runner.WriteBoundary in
private def checkLiteralBoundary : IO Unit := do
  let .ok initial := create Crash.scenario
    | throw <| IO.userError "Runner.WriteBoundary: cannot create the multipart runner"
  let some opening := Crash.multipartBeforeCrash.head?
    | throw <| IO.userError "Runner.WriteBoundary: missing multipart opening"
  let shortWrite := { opening with
    replies := opening.replies.map fun reply =>
      if reply.request == .ptyWrite Crash.firstWrite then
        { reply with response := .write (.accepted 2) }
      else reply }
  let (started, _) ← match evaluate initial shortWrite with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.WriteBoundary: partial prefix: {cause}"
  let turn : Runner.Turn := {
    now := 1
    wallStamp := opening.wallStamp
    owner := opening.owner
    paneLocked := true
    drain := some (DrainInput.quiescent 1) }
  let ready := prepareInbox (prepareTransport started turn).1 turn
  let state := ready.state
  let some proof := state.drainProof
    | throw <| IO.userError "Runner.WriteBoundary: expected a newly acquired proof"
  let write : WriteRequest := { Crash.firstWrite with offset := 2, bytes := Crash.firstWrite.bytes.drop 2 }
  let placement : Storage.Placement := ⟨2, "session", "server", "tmux", "codex", opening.wallStamp,
    0, .left, some ⟨"@1", "worker", "%2"⟩⟩
  let binding := Binding.member placement
  let owner := state.scenario.owner
  let activity : Activity := ⟨state.outer.editorGeneration, proof.humanGeneration, proof.pointerGeneration,
    state.outer.submitGeneration, proof.resizeSeq⟩
  let anchor : Anchor := ⟨binding, activity, true, 0, 200⟩
  let transaction : Transaction := {
    mode := .immediate
    busyWaitMs := 0
    beganAt := 1
    database := owner.database
    owner := .verified owner
    binding
    queued := state.queued }
  let readiness : Readiness := ⟨proof.instanceId, proof.turn, 2, 3, 4, .wouldBlock, .wouldBlock⟩
  let evidence : Evidence := { transaction := some transaction, activity, observationGaps := 0, readiness }
  let id := state.nextId
  expectSuccess "Runner.WriteBoundary: a fresh drain authorizes the pinned suffix"
    (validate state turn ready.due id write anchor evidence) ()
  let reservedLater := state.queued.map (fun row => { row with
    previewReservedAt := some "2026-02-03T01:02:11+00:00" })
  for (label, request, input, failure) in [
      ("unpinned bytes", { write with bytes := Crash.firstWrite.bytes }, evidence, Failure.requestMismatch),
      ("missing immediate transaction", write, { evidence with transaction := none }, .transactionUnavailable),
      ("nonzero busy wait", write, { evidence with transaction := some { transaction with busyWaitMs := 1 } },
        .transactionMode),
      ("changed database", write, { evidence with transaction := some { transaction with
        database := { owner.database with instanceId := "replacement" } } }, .ownerMismatch),
      ("changed ownership epoch", write, { evidence with transaction := some { transaction with
        owner := .verified { owner with epoch := owner.epoch + 1 } } }, .ownerMismatch),
      ("changed pane binding", write, { evidence with transaction := some { transaction with
        binding := .member { placement with pane := some ⟨"@1", "worker", "%3"⟩ } } }, .bindingMismatch),
      ("changed reservation", write, { evidence with transaction := some { transaction with
        queued := reservedLater } }, .changedReservation),
      ("stale drain turn", write, { evidence with readiness := { readiness with drainTurn := proof.turn + 1 } },
        .staleDrain),
      ("pointer changed", write, { evidence with activity := { activity with pointer := activity.pointer + 1 } },
        .changedActivity),
      ("outer input arrived", write, { evidence with readiness := { readiness with outer := .bytes [13] } },
        .outerNotReady),
      ("child output arrived", write, { evidence with readiness := { readiness with child := .bytes [65] } },
        .childNotReady),
      ("original deadline", write, { evidence with readiness := { readiness with syscallAt := 200 } }, .expired)] do
    match validate state turn ready.due id request anchor input with
    | .error actual => expectExact s!"Runner.WriteBoundary: {label}" actual failure
    | .ok () => throw <| IO.userError s!"Runner.WriteBoundary: {label} authorized a write"
  let consumed ← match consume state turn ready.due id write anchor evidence with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.WriteBoundary: consume: {repr cause}"
  expectExact "Runner.WriteBoundary: authorization clears its proof before the syscall"
    (consumed.drainProof.isSome, consumed.visible, consumed.nextId) (false, state.visible, id)
  match consume consumed turn ready.due id write anchor evidence with
  | .error cause => expectExact "Runner.WriteBoundary: the same proof cannot authorize another write" cause .staleDrain
  | .ok _ => throw <| IO.userError "Runner.WriteBoundary: reused a consumed proof"

#eval checkLiteralBoundary

open Runner Runner.WriteBoundary in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.WriteBoundary.consume_clears_drain (← `(
    ∀ {state next : State} {turn : Runner.Turn} {due : Due} {id : RequestId}
        {write : WriteRequest} {anchor : Anchor} {evidence : Evidence},
      consume state turn due id write anchor evidence = .ok next → next.drainProof = none))
  checkTheorem `Runner.WriteBoundary.consume_once (← `(
    ∀ {state next : State} {turn : Runner.Turn} {due : Due} {id : RequestId}
        {write : WriteRequest} {anchor : Anchor} {evidence : Evidence},
      consume state turn due id write anchor evidence = .ok next →
        consume next turn due id write anchor evidence = .error .staleDrain))

open Runner Runner.WriteBoundary in
example (state : State) (turn : Runner.Turn) (due : Due) (id : RequestId) (write : WriteRequest)
    (anchor : Anchor) (evidence : Evidence) (result : Except Failure State) :
    Conformance.Accepts (.writeBoundary due id write anchor) (.boundary state)
      [.writeBoundary turn evidence] (.writeBoundary result) ↔
      consume state turn due id write anchor evidence = result :=
  Iff.rfl

private def checkRunnerResize : IO Unit := do
  let fixture := Runner.Witness.pendingAccounting .member
  let some opening := fixture.turns.head?
    | throw <| IO.userError "Runner resize: missing initial child output"
  let scenario := { fixture.scenario with rows := 20, cols := 36 }
  let frame (columns : Nat) (content : String) :=
    let border := String.ofList (List.replicate columns '─')
    s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[17;1H{border}\r\n\x1b[1m›\x1b[0m {content}\r\n{border}\r\n  GPT-6\x1b[18;3H".toUTF8
  let placeholder := "\x1b[2mAsk Codex\x1b[0m"
  let .ok narrow := Runner.create scenario
    | throw <| IO.userError "Runner resize: unable to initialize the narrow terminal"
  let narrowPaint := frame 36 placeholder
  let narrowTerminal := (Terminal.feed narrow.terminal narrowPaint).1
  let skinny := { opening with
    ptyReads := [narrowPaint.data.toList]
    drainedAt := some (Terminal.snapshot narrowTerminal).screenSeq
    replies := [] }
  let (before, narrowEffects) ← match Runner.evaluate narrow skinny with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner resize: initial child output: {cause}"
  expectExact "Runner resize: a 36-column pane forwards output without reserving the queued message"
    narrowEffects (skinny.ptyReads.map Runner.Effect.forwardedOutput)
  let literal := "[cafleet #1 from #3] hi"
  let inspect (width : Nat) (content : String) : IO Runner.Editor.Inspection := do
    let .ok terminal := Terminal.initial 20 width
      | throw <| IO.userError "Runner resize: unable to initialize the occupied editor"
    let snapshot := Terminal.snapshot (Terminal.feedFinal terminal (frame width content))
    return Runner.Editor.inspect .codex .member snapshot
  let narrowDraft ← inspect 36 literal
  let grownDraft ← inspect 79 literal
  expectExact "Runner resize: occupied-literal verification requires the measured minimum width"
    (narrowDraft.compareNotification "[cafleet #1 from #3]" literal,
      grownDraft.compareNotification "[cafleet #1 from #3]" literal) (.unreadable, .complete)
  let narrowEmpty ← inspect 36 placeholder
  let grownEmpty ← inspect 79 placeholder
  expectExact "Runner resize: occupied-slot clearance requires the measured minimum width"
    (narrowEmpty.notificationCleared, grownEmpty.notificationCleared) (false, true)
  let owner := fixture.scenario.owner
  let duplicate : Runner.Turn := {
    now := 1
    owner := .verified owner
    wallStamp := opening.wallStamp
    service := false
    resize := some (20, 36) }
  let (unchanged, _) ← match Runner.evaluate before duplicate with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner resize: duplicate size: {cause}"
  let marks (state : Runner.State) :=
    ((Runner.snapshot state).screenSeq, state.resizeSeq, state.childOutputWatermark)
  expectExact "Runner resize: a duplicate report preserves all sequence evidence"
    (unchanged.ptySize, marks unchanged) ((20, 36), marks before)
  let resize : Runner.Turn := { duplicate with
    now := 2
    service := true
    resize := some (20, 79)
    headAssociation := opening.headAssociation
    paneLocked := true
    drain := some (Runner.DrainInput.quiescent 2) }
  let (resized, held) ← match Runner.evaluate unchanged resize with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner resize: changed size: {cause}"
  let oldScreen := (Runner.snapshot unchanged).screenSeq
  expectExact "Runner resize: a changed report advances only screen and resize evidence"
    (resized.ptySize, marks resized) ((20, 79), oldScreen + 1, oldScreen + 1, unchanged.childOutputWatermark)
  expectDecision "Runner resize: a fresh drain without child output cannot qualify after resizing"
    (Runner.resizeOutputCurrent resized) false
  expectExact "Runner resize: the due runner emits no reservation or literal before new child output" held []
  let repeated := { duplicate with now := 3, resize := some (20, 79) }
  let (sameSize, _) ← match Runner.evaluate resized repeated with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner resize: repeated changed size: {cause}"
  expectExact "Runner resize: repeating the new size neither advances nor clears resize evidence"
    (marks sameSize, Runner.resizeOutputCurrent sameSize) (marks resized, false)
  let reservation : Queue.Reservation := ⟨2, 1, 1, 0, opening.wallStamp⟩
  let reserve := Runner.Request.reserve owner reservation
  let bytes := "\x1b[200~[cafleet #1 from #3] resume your work if something was running | body: hi\x1b[201~".toUTF8.data.toList
  let message : Runner.MessagePart := ⟨⟨owner.database, 2⟩, 1, 1⟩
  let write := Runner.Request.ptyWrite ⟨.message message, .literal, 1, 0, bytes⟩
  let refreshed : Runner.Turn := { resize with
    now := 252
    resize := none
    ptyReads := [(frame 79 placeholder).data.toList]
    drain := some (Runner.DrainInput.quiescent 252)
    replies := [⟨⟨1, 0⟩, reserve, .storage .committed⟩, ⟨⟨1, 1⟩, write, .outstanding⟩] }
  let (resumed, emitted) ← match Runner.evaluate sameSize refreshed with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner resize: actual repaint: {cause}"
  expectDecision "Runner resize: actual child output qualifies after the resize" (Runner.resizeOutputCurrent resumed) true
  let requests := emitted.filter fun
    | .request .. => true
    | _ => false
  expectExact "Runner resize: a verified repaint enables the pinned first literal"
    requests [.request ⟨1, 0⟩ reserve, .request ⟨1, 1⟩ write]

#eval checkRunnerResize

private def checkMultipart : IO Unit := do
  let before ← match Runner.Multipart.verifyBeforeSubmit with
    | .ok witness => pure witness.val
    | .error cause => throw <| IO.userError s!"Runner.Multipart: empty editor before submission: {cause}"
  expectDecision "Runner.Multipart: the unsubmitted first part still occupies the slot"
    (before.observation.visible.occupied.any (fun slot => slot.part.part == 1 && slot.submittedAt.isNone)) true
  expectDecision "Runner.Multipart: accounting remains pending before verified submission"
    before.observation.visible.pending.isSome true
  let held ← match Runner.Multipart.verifyRelease false with
    | .ok witness => pure witness.val
    | .error cause => throw <| IO.userError s!"Runner.Multipart: held continuation: {cause}"
  let writes := held.observation.effects.filter fun
    | .request _ (.ptyWrite _) => true
    | _ => false
  expectDecision "Runner.Multipart: an occupied editor holds the frozen part" writes []
  expectDecision "Runner.Multipart: holding preserves the original accounted index and follower"
    (held.observation.visible.queued.map fun row => (row.id, row.status, row.previewWritten))
    [(1, "queued", 1), (2, "queued", 0)]

#eval checkMultipart

private def checkStrictPendingAccounting : IO Unit := do
  for role in [Runner.Role.member, .director] do
    let fixture := Runner.Witness.pendingAccounting role
    let opening :: remaining := fixture.turns
      | throw <| IO.userError "Runner.Checked: missing pending accounting opening"
    let owner := fixture.scenario.owner
    let recipient := fixture.scenario.recipient
    let binding : Runner.WriteBoundary.Binding := match role with
      | .member => .member ⟨recipient, "session", "server", "tmux", "codex", opening.wallStamp,
          0, .left, some ⟨"@1", "worker", "%2"⟩⟩
      | .director => .director (Runner.Witness.directorTestIdentity owner recipient)
    let receipt ← recordedWriteReceipt fixture.start opening binding
    let turns : List Runner.Checked.Turn := (opening, [receipt]) :: remaining.map (fun turn => (turn, []))
    let start := Runner.Checked.start fixture.start [⟨owner, binding⟩]
    expectSuccess s!"Runner.Checked: {repr role} due accounting witness has strict write evidence"
      (Runner.Checked.check fixture.scenario start turns fixture.observation) ()
    match Runner.Checked.check fixture.scenario start turns (omitDueAccounting fixture) with
    | .error cause =>
      expectDecision "Runner.Checked: rejects omitted mandatory accounting" cause
        "runner observation differs from checked execution"
    | .ok () => throw <| IO.userError "Runner.Checked: accepted an omitted accounting effect"
    if role == .member then
      let some submit := remaining.head?
        | throw <| IO.userError "Runner.Checked: missing second turn for competing errors"
      let duplicate := (opening, [receipt, receipt])
      for (label, second, expected) in [
          ("the later planning error takes precedence over the extra opening receipt",
            { submit with planningPending := true }, "planning yield differs from the bounded planner"),
          ("correcting the later turn exposes the extra opening receipt",
            submit, "notification write receipts differ in number from issued requests")] do
        match Runner.Checked.run start [duplicate, (second, [])] with
        | .error cause => expectExact s!"Runner.Checked: {label}" cause expected
        | .ok _ => throw <| IO.userError s!"Runner.Checked: {label}: expected {expected}"
      let forged := { opening with planningPending := true, replies := [] }
      let suppressed : Runner.Observation :=
        ⟨opening.ptyReads.map Runner.Effect.forwardedOutput,
          { fixture.start.visible with queued := opening.inserts }, .running⟩
      match Runner.Checked.check fixture.scenario start [(forged, [])] suppressed with
      | .error cause =>
        expectDecision "Runner.Checked: a fitting head cannot claim a yield"
          cause "planning yield differs from the bounded planner"
      | .ok () => throw <| IO.userError "Runner.Checked: accepted a forged yield for a fitting head"

#eval checkStrictPendingAccounting

example (role : Runner.Role) (start : Runner.Checked.State) (turns : List Runner.Checked.Turn)
    (prior : Runner.Checked.Reachable start)
    (verified :
      let fixture := Runner.Witness.pendingAccounting role
      Runner.Checked.check fixture.scenario start turns fixture.observation = .ok ())
    (changed :
      let fixture := Runner.Witness.pendingAccounting role
      (omitDueAccounting fixture).effects ≠ fixture.observation.effects) :
    let fixture := Runner.Witness.pendingAccounting role
    let scenario := Conformance.Scenario.runner fixture.scenario
    let world := Conformance.World.runner start
    let turns := turns.map Conformance.Turn.runner
    let observation := fixture.observation
    Conformance.Accepts scenario world turns (.runner observation) ∧
      ¬ Conformance.Accepts scenario world turns (.runner (omitDueAccounting fixture)) := by
  let fixture := Runner.Witness.pendingAccounting role
  have accepted := (Conformance.runner_check_iff fixture.scenario start turns
    fixture.observation prior).mp verified
  exact ⟨accepted, Conformance.runner_rejects_changed_effects accepted changed⟩

private def checkRunnerWrite : IO Unit := do
  let initial ← match Terminal.initial 2 20 with
    | .ok state => pure state
    | .error cause => throw <| IO.userError s!"Terminal.initial: {cause}"
  let (enabled, _) := Terminal.feed initial ⟨#[27, 91, 63, 50, 48, 48, 52, 104]⟩
  let pinned := Runner.Literal.pin (Terminal.snapshot enabled) true "é"
  expectExact "Runner.Literal.pin: UTF-8 body in the negotiated bracketed frame"
    pinned ⟨[27, 91, 50, 48, 48, 126, 195, 169, 27, 91, 50, 48, 49, 126], true⟩
  let operation : Runner.OperationKey := ⟨runnerDatabase, 7, "operation"⟩
  let target : Runner.WriteTarget := .ordinary operation 3
  let active : Runner.ActiveWrite := ⟨target, 1, pinned, 0, 5000⟩
  let some first := active.request 4700
    | throw <| IO.userError "Runner.ActiveWrite.request: expected the first literal write"
  let splitOpener := { active with offset := 2 }
  expectSuccess "Runner.ActiveWrite.advance: split opener consumes exactly its recorded bytes"
    (active.advance first (.accepted 2)) (.pending splitOpener)
  expectExact "Runner.ActiveWrite.request: suffix of the split opener"
    (splitOpener.request 4701) (some ⟨target, .literal, 1, 2,
      [50, 48, 48, 126, 195, 169, 27, 91, 50, 48, 49, 126]⟩)
  let splitUtf8 := { active with offset := 7 }
  expectExact "Runner.ActiveWrite.request: suffix beginning at a split UTF-8 scalar"
    (splitUtf8.request 4702) (some ⟨target, .literal, 1, 7, [169, 27, 91, 50, 48, 49, 126]⟩)

  let splitCloser := { active with offset := 10 }
  expectExact "Runner.ActiveWrite.request: first two closer bytes already written"
    (splitCloser.request 4749) (some ⟨target, .literal, 1, 10, [50, 48, 49, 126]⟩)
  expectExact "Runner.ActiveWrite.request: stop before writing literal bytes at cutoff"
    (splitCloser.request 4750) none
  let staged := { active with offset := 14 }
  expectExact "Runner.submitRequest: locked complete comparison with exactly 2250 ms left"
    (Runner.submitRequest staged 2750 .complete true [13]) (some ⟨target, .submit, 1, 0, [13]⟩)
  expectExact "Runner.submitRequest: locked complete comparison with only 2249 ms left"
    (Runner.submitRequest staged 2751 .complete true [13]) none
  expectExact "Runner.submitRequest: completion comparison requires a pane lock"
    (Runner.submitRequest staged 2750 .complete false [13]) none
  expectExact "Runner.submitRequest: retained content cannot send a submit key"
    (Runner.submitRequest staged 2750 .retained true [13]) none
  let verifiedClose : Runner.Closing := ⟨target, 1, 0, 5000⟩
  expectSuccess "Runner.closeInterrupted: verified write restarts the full closer at 4800 ms"
    (Runner.closeInterrupted splitCloser 4800 false) (some verifiedClose)
  let some fullCloser := verifiedClose.request 4800
    | throw <| IO.userError "Runner.Closing.request: expected verified closer at 4800 ms"
  expectExact "Runner.Closing.request: all verified close bytes"
    fullCloser ⟨target, .closePaste, 1, 0, [27, 91, 50, 48, 49, 126]⟩
  expectSuccess "Runner.Closing.advance: verified complete close yields short_write"
    (verifiedClose.advance fullCloser (.accepted 6)) .shortWrite
  expectSuccess "Runner.Closing.advance: verified short close yields write_failed"
    (verifiedClose.advance fullCloser (.accepted 5)) .writeFailed
  expectSuccess "Runner.Closing.advance: verified failed close yields write_failed"
    (verifiedClose.advance fullCloser .failed) .writeFailed

  let notificationTarget : Runner.WriteTarget := .message runnerPart
  let notification := { splitCloser with target := notificationTarget }
  let notificationClose : Runner.Closing := ⟨notificationTarget, 1, 2, 5050⟩
  expectSuccess "Runner.closeInterrupted: notification resumes closer under a separate 250 ms budget"
    (Runner.closeInterrupted notification 4800 false) (some notificationClose)
  let some remainingCloser := notificationClose.request 5049
    | throw <| IO.userError "Runner.Closing.request: expected notification closer before deadline"
  expectExact "Runner.Closing.request: notification writes only remaining closer bytes"
    remainingCloser ⟨notificationTarget, .closePaste, 1, 2, [50, 48, 49, 126]⟩
  expectExact "Runner.Closing.request: notification deadline ends closer writes"
    (notificationClose.request 5050) none
  expectSuccess "Runner.Closing.advance: unfinishable notification close fails the relay"
    (notificationClose.advance remainingCloser .failed) .relayFailed

  expectSuccess "Runner.ActiveWrite.advance: ambiguous I/O stops the pinned literal"
    (active.advance first .possibleIO) (.stopped true)

#eval checkRunnerWrite

private def checkRunnerAttempts : IO Unit := do
  let operation : Runner.OperationKey := ⟨runnerDatabase, 7, "operation"⟩
  let first : Runner.WriteRequest := ⟨.ordinary operation 3, .literal, 1, 0, [65, 66, 67]⟩
  let zero : Runner.WriteRecord := ⟨⟨5, 1⟩, first, .accepted 0⟩
  let ambiguous : Runner.WriteRecord := ⟨⟨5, 2⟩, first, .possibleIO⟩
  let isOperation : Runner.WriteTarget → Bool
    | .ordinary key _ => decide (key = operation)
    | _ => false
  expectDecision "Runner.countAttempts: zero progress never counts as an attempt"
    (Runner.countAttempts isOperation [zero]) 0
  expectDecision "Runner.countAttempts: possible unrecorded I/O counts once"
    (Runner.countAttempts isOperation [zero, ambiguous]) 1
  let positive : Runner.WriteRecord := ⟨⟨5, 1⟩, first, .accepted 2⟩
  let suffix : Runner.WriteRecord := ⟨⟨5, 2⟩, { first with offset := 2, bytes := [67] }, .accepted 1⟩
  expectDecision "Runner.countAttempts: authorized suffix stays in its existing attempt"
    (Runner.countAttempts isOperation [positive, suffix]) 1

#eval checkRunnerAttempts

private def checkOrdinaryInput : IO Unit := do
  let key : Runner.OperationKey := ⟨runnerDatabase, 7, "operation"⟩
  let first : Input.Identity :=
    ⟨7, "operation", 1, .prompt, "f065f06b11a50f15e8f8769882bb1126af348708d79322a8fe1ef240f851c507",
      3, 5, 4⟩
  let changed : Input.Identity :=
    ⟨7, "operation", 2, .prompt, "bae71ca778eddd68c7e86eb1a349534815de6d74aa02fcf80f31c0f2ca54e29c",
      4, 5, 4⟩
  let replacement : Runner.Submission := ⟨"operation", .prompt, "after", 5000⟩
  expectSuccess "Runner.preflight: changed payload can bind a still-rowless key"
    (Runner.preflight key replacement 5 4 2 4 []) (.new changed)
  let rolledBack := Runner.insertion key first .immediate .rolledBack
  expectExact "Runner.insertion: rollback leaves the key unbound" rolledBack none
  expectSuccess "Runner.preflight: changed payload can bind after rollback"
    (Runner.preflight key replacement 5 4 2 4 rolledBack.toList) (.new changed)
  let committed := Runner.insertion key first .immediate (.lostReply true)
  let bound : Runner.Receipt := ⟨key, first, .inProgress, {}⟩
  expectExact "Runner.insertion: committed insertion binds even with a lost reply" committed (some bound)
  expectSuccess "Runner.preflight: changed digest conflicts after committed insertion"
    (Runner.preflight key replacement 5 4 2 4 committed.toList) (.bound bound false)
  let settled := { bound with row := .settled .submitted }
  expectSuccess "Runner.preflight: changed digest conflicts with durable settled receipt"
    (Runner.preflight key replacement 5 4 2 4 [settled]) (.bound settled false)

  let ready := { bound with row := .ready }
  let begin : Runner.Deferred := ⟨ready, .beginAttempt, 5⟩
  let destination := { begin with receipt := bound }
  expectSuccess "Runner.Deferred.apply: committed lost reply preserves destination"
    (begin.apply (.lostReply true)) destination
  expectSuccess "Runner.Deferred.apply: unchanged lost reply preserves source" (begin.apply (.lostReply false)) begin
  expectExact "Runner.Deferred.recover: authorized destination confirmation before expiry"
    (destination.recover (.receipt (some (first, .inProgress))) 4 true true) .confirmBegin
  expectExact "Runner.Deferred.recover: eligible unchanged source retries before expiry"
    (begin.recover (.receipt (some (first, .ready))) 4 true true) (.retry begin)
  expectExact "Runner.Deferred.recover: ineligible unchanged source cannot retry"
    (begin.recover (.receipt (some (first, .ready))) 4 true false) .wait
  expectExact "Runner.Deferred.recover: unknown reread leaves the handoff pending"
    (destination.recover .noResponse 5 true true) .wait
  expectExact "Runner.Deferred.recover: conflicting stored identity fences"
    (destination.recover (.receipt (some (changed, .inProgress))) 4 true true) .fence
  let expireFromSource := { begin with change := .settle .ready }
  let expireFromDestination := { destination with change := .settle .inProgress }
  expectExact "Runner.Deferred.recover: expiry settles from confirmed source"
    (begin.recover (.receipt (some (first, .ready))) 5 true true) (.expire expireFromSource)
  expectExact "Runner.Deferred.recover: expiry settles from confirmed destination"
    (destination.recover (.receipt (some (first, .inProgress))) 5 true true) (.expire expireFromDestination)
  match expireFromSource.apply .committed, expireFromDestination.apply .committed with
  | .ok sourceSettled, .ok destinationSettled =>
    expectExact "Runner.Deferred.apply: expiry stores notSubmitted for both durable outcomes"
      (sourceSettled.receipt.row, destinationSettled.receipt.row) (.settled .notSubmitted, .settled .notSubmitted)
    expectExact "Runner.Deferred.recover: source settlement can publish only after reread"
      (sourceSettled.recover (.receipt (some (first, .settled .notSubmitted))) 6 true true) .publish
    expectExact "Runner.Deferred.recover: destination settlement can publish only after reread"
      (destinationSettled.recover (.receipt (some (first, .settled .notSubmitted))) 6 true true) .publish
  | source, destination =>
    throw <| IO.userError s!"Runner.Deferred.apply: expected settled receipts, got {repr source} and {repr destination}"

#eval checkOrdinaryInput

private def replayDeferred (label : String) (branch : Runner.DeferredWitness.Branch) :
    IO (List Runner.DeferredWitness.Observation) := do
  let observed ← match Runner.DeferredWitness.replay Runner.DeferredWitness.initial branch.turns with
    | .ok result => pure result
    | .error cause => throw <| IO.userError s!"Runner.DeferredWitness: {label}: {cause}"
  expectExact s!"Runner.DeferredWitness: {label}: all intermediate observations" observed branch.expected
  pure observed

private def deferredWrites (history : List Runner.DeferredWitness.Observation) : List (List UInt8) :=
  (history.flatMap (·.effects)).filterMap fun
    | .request _ (.ptyWrite write) => some write.bytes
    | _ => none

private def checkDeferredWitnesses : IO Unit := do
  let common ← replayDeferred "common FIFO" Runner.DeferredWitness.commonQueue
  expectDecision "Runner.DeferredWitness: queue insertion writes no bytes" (deferredWrites common) []
  let blocked ← replayDeferred "ineligible head" Runner.DeferredWitness.ineligibleHead
  expectDecision "Runner.DeferredWitness: ineligible head writes no bytes" (deferredWrites blocked) []
  let due ← replayDeferred "head at deadline" Runner.DeferredWitness.atDeadline
  expectDecision "Runner.DeferredWitness: the head writes no bytes at its deadline" (deferredWrites due) []
  for committed in [true, false] do
    let recovered ← replayDeferred s!"reread branch committed={committed} before expiry"
      (Runner.DeferredWitness.recoveredBegin committed)
    let framed := "\x1b[200~alpha\x1b[201~".toUTF8.data.toList
    expectDecision "Runner.DeferredWitness: recovery stages exactly the head literal" (deferredWrites recovered) [framed]
    let expired ← replayDeferred s!"reread branch committed={committed} at expiry"
      (Runner.DeferredWitness.expiredBegin committed)
    expectDecision "Runner.DeferredWitness: expiry replay writes no bytes" (deferredWrites expired) []
    let receipt := expired.getLast?.bind (fun observed => observed.entries.head?.map (·.receipt.row))
    expectExact "Runner.DeferredWitness: expiry publishes a durable notSubmitted disposition"
      receipt (some (.settled .notSubmitted))
  for branch in [Runner.DeferredWitness.FirstAttempt.held, .rolledBack] do
    let history ← replayDeferred "unbound key accepts a changed digest" (Runner.DeferredWitness.identityReuse branch)
    let frames := deferredWrites history
    expectDecision "Runner.DeferredWitness: the original rowless attempt writes nothing"
      (deferredWrites (history.take 2)) []
    expectDecision "Runner.DeferredWitness: the replacement writes its literal and one Enter"
      frames ["\x1b[200~changed\x1b[201~".toUTF8.data.toList, [13]]
    expectDecision "Runner.DeferredWitness: first attempt left no receipt"
      ((history[1]?).map (·.entries.length)) (some 0)
    let receipt := history.getLast?.bind (fun observed => observed.entries.head?.map (·.receipt.row))
    expectExact "Runner.DeferredWitness: replacement settles as accepted" receipt (some .accepted)
  let history ← replayDeferred "committed insertion binds the key despite a lost reply"
    (Runner.DeferredWitness.identityReuse .committed)
  expectDecision "Runner.DeferredWitness: conflicting payload writes no bytes" (deferredWrites history) []
  let details := (history.flatMap (·.effects)).filterMap fun
    | .inputResult _ _ detail _ => detail
    | _ => none
  expectDecision "Runner.DeferredWitness: conflict remains after owner loss"
    (details.filter (· == "conflicting input operation key reuse")).length 2

#eval checkDeferredWitnesses

private def checkVerifiedSubmission : IO Unit := do
  expectSuccess "composed verified submission" Runner.VerifiedSubmit.checkCases ()
  for (kind, branch) in Runner.VerifiedSubmit.caseMatrix do
    let fixture := Runner.VerifiedSubmit.scenarioCase kind branch
    let label := s!"Runner.check: {repr kind}, {repr branch}"
    let (attempts, row, cause) : Nat × Input.Row × Option String := match branch with
      | .shortMargin | .clientShortMargin | .unlocked => (0, .uncertain, some "deadline_expired")
      | .retained | .cutoff => (1, .uncertain, some "submit_unconfirmed")
      | .accepted | .clientCutoff | .stale => (1, .accepted, none)
    let submitRequests := fixture.observation.effects.filterMap fun
      | .request _ (.ptyWrite write) => if write.stage == .submit then some write.bytes else none
      | _ => none
    expectDecision s!"{label}: exact submit-key trace" submitRequests (List.replicate attempts [13])
    let results := fixture.observation.effects.filterMap fun
      | .inputResult key receipt reason _ => some (key.key, receipt, reason)
      | _ => none
    expectExact s!"{label}: terminal outcome and duplicate response for the same key" results
      [("verified-echo", row, cause), ("verified-echo", row, none)]
    expectExact s!"{label}: final receipt disposition"
      (fixture.observation.visible.receipts.map (·.row)) [row]

#eval checkVerifiedSubmission

private def checkInterruptedPaste : IO Unit := do
  expectSuccess "Runner.InterruptedPaste: complete accepted prefixes and retained-input outcomes"
    Runner.InterruptedPaste.checkExamples ()
  let full : List UInt8 := [27, 91, 50, 48, 49, 126]
  let suffix : List UInt8 := [50, 48, 49, 126]
  let paths : List Runner.InterruptedPaste.Path := [.prompt, .exec, .notification]
  for path in paths do
    let branches : List Runner.InterruptedPaste.Branch :=
      [.splitOpener, .closeComplete, .closeFailed, .closeShort, .utf8Split] ++
        if path == .notification then [.closeTimeout] else [.closeRetry, .utf8Retry]
    for branch in branches do
      let label := s!"Runner.InterruptedPaste: {repr path}, {repr branch}"
      expectDecision s!"{label}: branch is replayed"
        (Runner.InterruptedPaste.matrix.contains (path, branch)) true
      let fixture := Runner.InterruptedPaste.scenarioCase path branch
      let writes := fixture.observation.visible.writes
      let cleanup := writes.filter (·.request.stage == .closePaste)
      let close := cleanup.map (·.request.bytes)
      let retries := branch == .closeRetry || branch == .utf8Retry
      let expectedClose : List (List UInt8) :=
        if branch == .splitOpener then []
        else if retries then [full, full]
        else if path != .notification || branch == .utf8Split then [full]
        else if branch == .closeShort then [suffix, [48, 49, 126]]
        else [suffix]
      expectDecision s!"{label}: exact closer requests" close expectedClose
      if retries then
        expectExact s!"{label}: retry follows known zero I/O and completes the full closer"
          (cleanup.map (·.result)) [.noIO, .accepted 6]
      expectDecision s!"{label}: cleanup never submits" (writes.any (·.request.stage == .submit)) false
      if path == .notification then
        let shouldForward := [.closeComplete, .closeShort, .utf8Split].contains branch
        let forwarded := writes.filterMap fun record =>
          if record.request.stage == .forward then some record.request.bytes else none
        expectDecision s!"{label}: retained input follows successful cleanup"
          forwarded (if shouldForward then [[120]] else [])
        let cleanupOrder := (writes.map (·.request.stage)).filter (· != .literal)
        expectExact s!"{label}: closer completes before forwarding any retained input"
          cleanupOrder (List.replicate expectedClose.length .closePaste ++ if shouldForward then [.forward] else [])
        expectExact s!"{label}: exit status" fixture.observation.status
          (if shouldForward then .running else .completed 1)
      else
        let reason := if branch == .closeFailed || branch == .closeShort then "write_failed"
          else if branch == .closeRetry then "deadline_expired" else "short_write"
        let outcomes := fixture.observation.effects.filterMap fun
          | .inputResult _ row cause _ => some (row, cause)
          | _ => none
        expectExact s!"{label}: uncertain receipt and exact cleanup cause" outcomes [(.uncertain, some reason)]

#eval checkInterruptedPaste

private def permissionDrain (observation : Permission.Observation) : Permission.Drain :=
  ⟨observation.instanceId, observation.turn, observation.human, observation.pointer,
    observation.outputSeq, true, true, true⟩

private def checkPermissionEpisode : IO Unit := do
  let owner : Permission.Owner := ⟨"/db", 2, "nonce", 3, "codex"⟩
  let association : Permission.Association := ⟨owner, 4, 5, 6, 7, 8, 9, 10, "shell"⟩
  let plan : Permission.Plan :=
    ⟨"tested-allow", "codex", "shell", .allow, "once", false,
      [⟨[27, 91], none⟩, ⟨[13], some (.focus "confirm")⟩]⟩
  let prompt : Permission.Request :=
    ⟨.request, "shell", "shell command", ["once", "confirm"], "request", some "once", [plan]⟩
  let live : Permission.Observation := ⟨some association, .request prompt, none, 1, 0, 0, 0, 1, 1, 1⟩
  let token := String.ofList (List.replicate 64 'a')
  let response : Permission.Response := ⟨owner, 6, 7, 9, token, .allow⟩
  let initial := Permission.initial association
  let (inspected, inspection) :=
    Permission.step initial (.inspect live (permissionDrain live) 0 500 (some token))
  expectExact "Permission.step: inspect binds the tested decision and token"
    inspection [.inspection ⟨[.allow], some "tested-allow", some token, none⟩]
  let stale := { response with token := String.ofList (List.replicate 64 'b') }
  let (rejected, rejection) := Permission.step inspected (.respond stale live 1 500)
  expectExact "Permission.step: stale token is rejected before a write"
    rejection [.error "permission response token identity changed"]
  expectExact "Permission.step: stale token leaves no queued write"
    (Permission.step rejected (.service live (permissionDrain live) 2)).2 []
  let (armed, _) := Permission.step inspected (.respond response live 1 500)
  let (pending, first) := Permission.step armed (.service live (permissionDrain live) 2)
  let request : Permission.WriteRequest := ⟨association, 0, 0, [27, 91], 1⟩
  expectExact "Permission.step: authorized first-stage bytes" first [.write request]

  let (retry, zero) := Permission.step pending (.complete request .retryZero)
  expectDecision "Permission.episodeAttempts: zero progress consumes no attempt"
    (Permission.episodeAttempts pending.consumed zero) 0
  expectExact "Permission.step: a zero-byte retry requires a fresh drain"
    (Permission.step retry (.service live (permissionDrain live) 3)).2 []
  let fresh := { live with turn := 2 }
  let retryRequest : Permission.WriteRequest := { request with occurrence := 1 }
  expectExact "Permission.step: a fresh drain authorizes the same retry bytes"
    (Permission.step retry (.service fresh (permissionDrain fresh) 3)).2 [.write retryRequest]
  let invalidated := { fresh with human := 1 }
  expectExact "Permission.step: intervening human activity invalidates the zero-byte retry"
    (Permission.step retry (.service invalidated (permissionDrain invalidated) 3)).2
    [.error "input changed between answer stages"]

  let (afterFirst, positive) := Permission.step pending (.complete request (.positive 2))
  expectDecision "Permission.episodeAttempts: positive stage consumes one attempt"
    (Permission.episodeAttempts pending.consumed positive) 1
  let focused := { fresh with
    generation := 2
    outputSeq := 2
    screen := .request { prompt with focus := some "confirm" } }
  let (secondPending, second) := Permission.step afterFirst (.service focused (permissionDrain focused) 3)
  let nextRequest : Permission.WriteRequest := ⟨association, 1, 1, [13], 2⟩
  expectExact "Permission.step: fresh matching next-stage gate authorizes the submit byte"
    second [.write nextRequest]
  let (finished, completion) := Permission.step secondPending (.complete nextRequest (.positive 1))
  expectExact "Permission.step: full response is accepted"
    completion [.recorded nextRequest (.positive 1), .reply .accepted .submitted (some 2) none]
  expectDecision "Permission.episodeAttempts: authorized next stage stays within one answer"
    (Permission.episodeAttempts secondPending.consumed completion) 0
  expectExact "Permission.step: positive progress precludes a second answer in the same episode"
    (Permission.step finished (.respond response live 4 500)).2
    [.reply .rejected .zeroBytes (some 1) (some "an answer was already sent for this episode")]

  let wrongFocus := { focused with screen := .request { prompt with focus := some "deny" } }
  expectExact "Permission.step: mismatched gate records partial progress and writes no next-stage bytes"
    (Permission.step afterFirst (.service wrongFocus (permissionDrain wrongFocus) 3)).2
    [.diagnostic "the request changed other than to the next stage's focus",
      .reply .uncertain .«partial» (some 2) (some "write_failed")]
  let (_, ambiguous) := Permission.step pending (.complete request .unknownWrite)
  expectExact "Permission.step: ambiguous syscall is reported separately from ordinary receipts"
    ambiguous [.recorded request .unknownWrite, .diagnostic "permission write outcome unavailable",
      .reply .uncertain .unknown (some 1) (some "write_failed")]
  expectDecision "Permission.episodeAttempts: ambiguous write consumes one attempt"
    (Permission.episodeAttempts pending.consumed ambiguous) 1

#eval checkPermissionEpisode

private structure GuideEntry where
  declaration : String
  path : String

private def parseGuideEntry (line : String) : Option GuideEntry := do
  let [purpose, reference] := line.splitOn " — [`" | none
  guard (purpose.startsWith "- " && !(purpose.drop 2).trimAscii.isEmpty)
  guard (!(purpose.contains "]("))
  let [declaration, destination] := reference.splitOn "`](" | none
  guard (!declaration.isEmpty && !(declaration.contains '`'))
  guard (destination.startsWith "lean/Spec/" && destination.endsWith ".lean)")
  let path := (destination.dropEnd 1).toString
  pure ⟨declaration, path⟩

private def checkDeclarations : CoreM Unit := do
  let entries ← labelled `spec_entry
  for name in [`Layout.canAdmit, `Messaging.Select, `Messaging.Reachable, `Input.Trace] do
    unless entries.contains name do
      throwError "{name} is missing the spec_entry label"
  for name in entries do
    checkAxioms name

private def commandEntry : Cli.Command → Name
  | .launch => `Cli.Fleet.launch
  | .memberRun => `Cli.Control.runMember
  | .setup => `Cli.setupCommand
  | .doctor => `Cli.Doctor.execute
  | .fleetCreate => `Cli.Fleet.create
  | .fleetList => `Cli.Fleet.listResult
  | .fleetShow => `Cli.Fleet.showResult
  | .fleetDelete => `Cli.Fleet.delete
  | .memberCreate => `Cli.Member.create
  | .memberDelete => `Cli.Member.delete
  | .memberShow => `Cli.Member.showMember
  | .memberList => `Cli.Member.roster
  | .memberPrompt | .memberExec => `Cli.Control.dispatchMember
  | .memberPress => `Cli.Control.pressMember
  | .memberCapture => `Cli.Control.captureMember
  | .messageSend | .messageShow => `Cli.messageCommand
  | .eventShow => `Cli.Control.eventPresentation
  | .inputShow => `Cli.Control.inputPresentation
  | .inputReconcile => `Cli.Control.reconcileInput
  | .permissionInspect | .permissionRespond => `Cli.Control.permissionCommand

private def checkGuide : CoreM Unit := do
  let guide ← IO.FS.lines "../SPEC.md"
  let publicEntries ← labelled `guide_entry
  let checkedEntries ← labelled `spec_entry
  for name in publicEntries do
    unless checkedEntries.contains name do
      throwError "{name} is a guide_entry and is missing the spec_entry label"
  for command in Cli.Command.all do
    let name := commandEntry command
    unless publicEntries.contains name do
      let path := String.intercalate " " command.path
      throwError "CLI command {path} has no public guide entry at {name}"
  unless publicEntries.size ≤ 686 do
    throwError "../SPEC.md: expected at most 686 public entries, found {publicEntries.size}"
  let mut seen : Std.HashSet Name := {}
  for index in [:guide.size] do
    let line := guide[index]!
    if line.contains " — [`" || line.contains "](lean/Spec/" then
      let location := s!"../SPEC.md:{index + 1}"
      let some entry := parseGuideEntry line
        | throwError "{location}: malformed declaration entry: {line}"
      let some name := publicEntries.find? (·.toString == entry.declaration)
        | throwError "{location}: unexpected declaration {entry.declaration}"
      if seen.contains name then
        throwError "{location}: duplicate declaration {name}"
      let expectedPath ← Spec.Guide.definingPath name
      unless entry.path == expectedPath do
        throwError "{location}: {name} is defined in {expectedPath}, linked to {entry.path}"
      seen := seen.insert name
  for name in publicEntries do
    unless seen.contains name do
      throwError "../SPEC.md: missing labelled declaration {name}"

run_cmd Elab.Command.liftCoreM do
  checkDeclarations
  checkGuide
