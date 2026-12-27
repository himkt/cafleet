import Spec

open Lean

run_cmd do
  let paths ← System.FilePath.walkDir "Spec"
  let expected := (paths.filter (·.extension == some "lean")).map (·.toString)
  let modules := (← getEnv).header.moduleNames.filter fun name =>
    (`Spec).isPrefixOf name && name != `Spec
  let loaded := modules.map fun name => String.intercalate "/" (name.toString.splitOn ".") ++ ".lean"
  for path in expected do
    unless loaded.contains path do
      throwError "Spec.lean does not import {path}"
  for path in loaded do
    unless expected.contains path do
      throwError "Spec.lean imports {path} without a corresponding source file"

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
      Reachable recipient history db live → ∀ (id : Nat), attempts id history ≤ 1))
  checkTheorem `Messaging.sent_delivered (← `(
    ∀ {db recipient id createdAt live history reservation},
      Reachable recipient history db live → db id = some ⟨createdAt, .sent, reservation⟩ →
        reservation = none ∧ SentEvidence history id))
  checkTheorem `Messaging.pending_crash_retirement (← `(
    let plan : Plan := ⟨2, 3, 1, ⟨10⟩⟩
    let reservedRows := put (fun _ => none) 1 ⟨5, .queued, some plan.reservation⟩
    ∃ history db, Reachable 2 history reservedRows (.pending plan 15) ∧
      Reachable 2 (.retire .confirmed :: .crash :: .contention :: history) db .down ∧
      db 1 = some ⟨5, .uncertain, none⟩ ∧ Delivered history 1 ∧ attempts 1 history = 1))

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
  checkTheorem `DirectorStatus.freshAt_inclusive (← `(
    ∀ (now : Int) (stamp : String), Storage.parseAgeTimestamp stamp = .ok (now - 5000000000) →
      DirectorStatus.freshAt now stamp = .ok true))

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
  checkTheorem `Runner.NotificationTrace.accounting_before_submission (← `(
    NotificationTrace.check = .ok () →
    let owner := Crash.scenario.owner
    let account := Request.account Crash.lastAccount 0
    let follower := NotificationTrace.follower
    let followerReservation : Queue.Reservation := ⟨follower.recipient, follower.id, NotificationTrace.retryAt⟩
    let pendingEffects : List Effect := [
      .forwardedOutput Crash.emptyFrame,
      .request ⟨1, 0⟩ (.reserve owner Crash.initialReservation),
      .request ⟨1, 1⟩ (.ptyWrite Crash.firstWrite),
      .request ⟨1, 2⟩ account,
      .forwardedOutput Crash.notificationShown]
    let commitEffects : List Effect := [.request ⟨1, 3⟩ account]
    let submitEffects : List Effect := [
      .forwardedOutput Crash.notificationShown,
      .request ⟨1, 4⟩ (.ptyWrite NotificationTrace.enterWrite),
      .forwardedOutput Crash.notificationShown]
    let clearEffects : List Effect := [
      .forwardedOutput Crash.emptyFrame,
      .request ⟨1, 5⟩ (.reserve owner followerReservation),
      .request ⟨1, 6⟩ (.ptyWrite NotificationTrace.followerWrite)]
    let occupiedByHead (state : State) (submitted : Bool) := state.occupied.any fun slot =>
      WriteTarget.message slot.target == Crash.firstWrite.target && slot.submittedAt.isSome == submitted
    let stagedDraftMatches (state : State) := state.enter.any fun authority =>
      authority.compare state (inspectEditor state) == .complete
    let reserved : Storage.MessageRow := {
      Crash.message with previewReservedAt := some Crash.initialReservation.reservedAt }
    let sent : Storage.MessageRow := {
      Crash.message with status := "sent", statusTimestamp := Crash.lastAccount.completedAt }
    let literalRecord : WriteRecord := ⟨⟨1, 1⟩, Crash.firstWrite, .accepted Crash.firstWrite.bytes.length⟩
    let enterRecord : WriteRecord := ⟨⟨1, 4⟩, NotificationTrace.enterWrite, .accepted 1⟩
    ∃ pending accounted submitted cleared,
      Reachable NotificationTrace.pendingTurns pendingEffects pending ∧
      Reachable NotificationTrace.commitTurns (pendingEffects ++ commitEffects) accounted ∧
      Reachable NotificationTrace.submitTurns ((pendingEffects ++ commitEffects) ++ submitEffects) submitted ∧
      Reachable NotificationTrace.clearTurns
        (((pendingEffects ++ commitEffects) ++ submitEffects) ++ clearEffects) cleared ∧
      (pending.queued = [reserved, follower] ∧ pending.pending = some Crash.lastAccount ∧
        occupiedByHead pending false = true ∧ stagedDraftMatches pending = true ∧ pending.writes = [literalRecord] ∧
        accounted.queued = [sent, follower] ∧ accounted.pending = none ∧ occupiedByHead accounted false = true ∧
        stagedDraftMatches accounted = true ∧ accounted.writes = pending.writes ∧
        submitted.queued = accounted.queued ∧ occupiedByHead submitted true = true ∧
        submitted.writes = [literalRecord, enterRecord] ∧
        cleared.queued = [sent, { follower with previewReservedAt := some NotificationTrace.retryAt }] ∧
        cleared.occupied = none ∧ cleared.writes = submitted.writes ∧
        cleared.awaiting = [(⟨1, 6⟩, .ptyWrite NotificationTrace.followerWrite)])))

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
  checkTheorem `Runner.Crash.notification_crash_retirement (← `(
    Crash.checkRetirement = .ok () →
    let waitingRow : Storage.MessageRow := { Crash.message with
      previewReservedAt := some Crash.initialReservation.reservedAt }
    let records : List WriteRecord := [
      ⟨⟨1, 1⟩, Crash.firstWrite, .accepted Crash.firstWrite.bytes.length⟩,
      ⟨⟨1, 3⟩, ⟨.human, .forward, 3, 0, [13]⟩, .accepted 1⟩]
    ∃ pending retired,
      Reachable Crash.beforeCrash Crash.crashEffects pending ∧
      Reachable (Crash.beforeCrash ++ [Crash.shutdownTurn]) (Crash.crashEffects ++ [.exit 1]) retired ∧
      (pending.queued = [waitingRow] ∧ pending.pending = some Crash.lastAccount ∧
        pending.occupied.any (fun slot => slot.target == ⟨Crash.key, 1⟩ &&
          slot.submittedAt.isSome && slot.savedClear) = true ∧
        pending.writes = records ∧ countAttempts (· == Crash.firstWrite.target) pending.writes = 1 ∧
        retired.queued = [Crash.retiredRow Crash.attemptedAt] ∧ retired.pending = none ∧
        retired.status = .completed 1 ∧ retired.writes = pending.writes)))
  checkTheorem `Runner.Crash.takeover_reserved_attempt (← `(
    Crash.checkTakeover = .ok () →
    let waitingRow : Storage.MessageRow := { Crash.message with
      previewReservedAt := some Crash.initialReservation.reservedAt }
    ∃ before after,
      Reachable Crash.takeoverBeforeCrash Crash.takeoverEffects before ∧
      Reachable (Crash.takeoverBeforeCrash ++ Crash.takeoverTurns)
        (Crash.takeoverEffects ++ Crash.takeoverResumedEffects) after ∧
      admissible before Crash.unverifiedHandoff = false ∧
      (before.queued = [waitingRow] ∧ before.awaiting = [(⟨1, 1⟩, .ptyWrite Crash.firstWrite)] ∧
        before.writes = [] ∧ after.queued = [Crash.retiredRow Crash.initialReservation.reservedAt] ∧
        after.awaiting = [] ∧ after.scenario = Crash.replacement ∧ after.status = .running ∧
        after.occupied = none ∧ after.writes = [⟨⟨1, 1⟩, Crash.firstWrite, .possibleIO⟩] ∧
        countAttempts (· == Crash.firstWrite.target) after.writes = 1)))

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
      ∀ record ∈ state.writes, ∀ target, record.request.target = .message target →
      target.key.database = state.scenario.owner.database))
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
    ∀ (key : RecipientKey) (id : Int) (before : List WriteRecord) (record : WriteRecord),
      countAttempts (messageTarget key id) (before ++ [record]) =
        countAttempts (messageTarget key id) before +
          (if firstMessageEffect key before record = some id then 1 else 0)))
  checkTheorem `Runner.messaging_projection (← `(
    ∀ {key : RecipientKey} {history : List Messaging.Event} {view : MessageView} {records : List WriteRecord},
      MessageJournal key history view records → Messaging.Reachable key.recipient.toNat history view.rows view.live))
  checkTheorem `Runner.messaging_attempt_count (← `(
    ∀ {key : RecipientKey} {history : List Messaging.Event} {view : MessageView} {records : List WriteRecord},
      MessageJournal key history view records → ∀ (id : Int), 0 < id →
      countAttempts (messageTarget key id) records = Messaging.attempts id.toNat history))
  checkTheorem `Runner.at_most_one_message_attempt (← `(
    ∀ {key : RecipientKey} {history : List Messaging.Event} {view : MessageView} {records : List WriteRecord},
      MessageJournal key history view records → ∀ (id : Int), 0 < id →
      countAttempts (messageTarget key id) records ≤ 1))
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
      Reachable turns effects state → ∀ (key : RecipientKey) (id : Int), 0 < id →
      countAttempts (messageTarget key id) state.writes =
        Messaging.attempts id.toNat ((MessageProjection.forHistory key turns state).events state)))
  checkTheorem `Runner.message_attempt_bound (← `(
    ∀ {turns : List Turn} {effects : List Effect} {state : State},
      Reachable turns effects state → ∀ (key : RecipientKey) (id : Int), 0 < id →
      countAttempts (messageTarget key id) state.writes ≤ 1))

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
      (sqlQueue recipient rows).find? (fun row => row.previewReservedAt.isSome) = some reserved →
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
  checkTheorem `Queue.reserve_result (← `(
    ∀ {rows after : List Storage.MessageRow} {reservation : Reservation},
      reserve rows reservation = .ok after →
      ∃ row, Messaging.sqlHead reservation.recipient rows = some row ∧ row.id = reservation.id ∧
        row.previewReservedAt = none ∧
        after = replace rows { row with previewReservedAt := some reservation.reservedAt }))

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

open Runner Runner.Delivery in
run_cmd Elab.Command.liftTermElabM do
  checkTheorem `Runner.Delivery.preserves_attempt (← `(
    ∀ {active : Active} {obs : StageObservation} {request : WriteRequest}
        {written : WriteResult} {advanced : Advanced},
      advance active obs request written = .ok advanced →
        advanced.next.attempt = active.attempt ∧ advanced.next.target = active.target))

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
