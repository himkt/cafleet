import Spec.Conformance
import ReviewSupport

open ReviewSupport

private def reviewTime : Storage.WallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩

private def reviewOwner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 7, 2, .runner, ⟨5, "start"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "runner"⟩

private def reviewRun : Events.Run :=
  { owner := reviewOwner, memberId := 2, fleetId := 1, directorId := 1, backend := "codex"
    nativeVersion := some "0.177.3", status := .running, endedAt := none, exitCode := none
    recoveryOriginStatus := none }

private def reviewRuntime : Events.State :=
  ⟨reviewRun, [], [], [], []⟩

private def attached : Runtime.Scenario := .attached 7

private def runtimeTurn (state : Runtime.State) (now : Nat) (action : Runtime.Action) :
    IO (Runtime.State × List Runtime.Effect) :=
  succeed s!"attached runtime at {now} ms"
    (Runtime.step attached state ⟨now, reviewTime.stamp, action⟩)

private def runtimeViewport : IO Runtime.State := do
  let start ← succeed "attached runtime" (Runtime.initial attached reviewRuntime 0 false [])
  let (ready, effects) ← runtimeTurn start 0 (.resize 12 120 0)
  expectExact "runtime viewport initializes sequence zero" (ready.outputSeq, effects) (0, [])
  return ready

private def checkRuntimeSequence : IO Unit := do
  let ready ← runtimeViewport
  match Runtime.step attached ready ⟨1, reviewTime.stamp, .transport [.wouldBlock] 0 [65] 1 99⟩ with
  | .error cause =>
    expectExact "runtime rejects a forged sequence" cause "child output observation sequence changed"
  | .ok (next, _) => throw <| IO.userError s!"runtime accepted one byte and sequence {next.outputSeq}"
  let (next, effects) ← runtimeTurn ready 1 (.transport [.wouldBlock] 0 [65, 13, 66] 3 3)
  expectExact "runtime forwards bytes and emits each derived observation in order"
    (next.outputSeq, effects) (3, [.transportOutput [65, 13, 66], .screenObserved 1 false,
      .screenObserved 2 false, .screenObserved 3 false])

private def clearCodexFrame : String :=
  let border := String.ofList (List.replicate 120 '─')
  s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[8;1H{border}\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n{border}\r\n  GPT-6\x1b[9;3H"

private def approvalCodexFrame : String :=
  "\x1b[2J\x1b[1;1H  Would you like to run the following command?\r\n" ++
  "  Environment: local\r\n  Reason: Confirm the native permission form\r\n  $ true\r\n\r\n\r\n" ++
  "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
  "  Press enter to confirm or esc to cancel"

private def repaint (state : Runtime.State) (now : Nat) (frame : String) :
    IO (Runtime.State × List Runtime.Effect) :=
  let bytes := frame.toUTF8.data.toList
  runtimeTurn state now (.transport [.wouldBlock] 0 bytes bytes.length (state.outputSeq + UInt64.ofNat bytes.length))

private def runtimeGate (state : Runtime.State) : Bool × Option (Nat × String) :=
  let visible := Runtime.visible state
  (visible.interactionHeld, visible.measuredInteraction)

private def checkRuntimeDebounce : IO Unit := do
  let ready ← runtimeViewport
  let (empty, _) ← repaint ready 1 clearCodexFrame
  let (candidate, _) ← repaint empty 10 approvalCodexFrame
  expectExact "runtime holds while approval is an opening candidate" (runtimeGate candidate) (true, none)
  let (earlyOpen, earlyEffects) ← runtimeTurn candidate 109 (.transport [.wouldBlock] 0 [] 0 candidate.outputSeq)
  expectExact "runtime leaves the candidate pending at 99 ms" (runtimeGate earlyOpen, earlyEffects)
    ((true, none), [])
  let (openState, opened) ← runtimeTurn earlyOpen 110 (.transport [.wouldBlock] 0 [] 0 earlyOpen.outputSeq)
  expectExact "runtime idle recheck opens the measured approval at 100 ms"
    (runtimeGate openState, opened)
    ((true, some (1, "codex-exec-approval")), [.screenObserved earlyOpen.outputSeq true, .eventQueued .opened])
  let (obscured, _) ← repaint openState 125 "\x1b[2J\x1b[Hopaque redraw"
  let (stillHeld, idle) ← runtimeTurn obscured 500 (.transport [.wouldBlock] 0 [] 0 obscured.outputSeq)
  expectExact "runtime keeps the gate held through an unverified redraw" (runtimeGate stillHeld, idle)
    ((true, none), [])
  let (clearing, _) ← repaint stillHeld 501 clearCodexFrame
  let (earlyClose, earlyClear) ← runtimeTurn clearing 750 (.transport [.wouldBlock] 0 [] 0 clearing.outputSeq)
  expectExact "runtime holds through 249 ms of verified clearance" (runtimeGate earlyClose, earlyClear)
    ((true, none), [])
  let (closed, cleared) ← runtimeTurn earlyClose 751 (.transport [.wouldBlock] 0 [] 0 earlyClose.outputSeq)
  expectExact "runtime idle recheck closes the episode at 250 ms"
    (runtimeGate closed, cleared, (Runtime.visible closed).pendingEvents)
    ((false, none), [.screenObserved earlyClose.outputSeq true, .eventQueued .closed], 2)

#eval checkRuntimeSequence
#eval checkRuntimeDebounce

private def checkDiagnosticExtrema : IO Unit := do
  let stamp (second : String) := "2026-02-03T01:02:" ++ second ++ "+00:00"
  let first ← succeed "buffer diagnostic at 03" (Events.bufferDiagnostic ⟨[], 0, 0⟩ "writer" "retry" (stamp "03"))
  let (stored, next) := Events.persistDiagnostics [] 1 7 first (stamp "03")
  let second ← succeed "buffer another diagnostic at 02" (Events.bufferDiagnostic ⟨[], 0, 0⟩ "writer" "other" (stamp "02"))
  let during ← succeed "receive duplicate diagnostic at 01" (Events.bufferDiagnostic second "writer" "retry" (stamp "01"))
  for (buffer, rows, id) in [(Events.flushDiagnostics first 10 (.error .busy) during, [], 1), (during, stored, next)] do
    let (persisted, _) := Events.persistDiagnostics rows id 7 buffer (stamp "04")
    expectExact "coalescing across a busy flush or two commits preserves extrema, counts and order"
      (persisted.map (·.item)) [⟨"writer", "retry", 2, stamp "01", stamp "03"⟩, ⟨"writer", "other", 1, stamp "02", stamp "02"⟩]

#eval checkDiagnosticExtrema

private def checkRecoveryKeepsTerminalOrigin : IO Unit := do
  let recover := Runtime.Scenario.recover 7 100
  let wall := reviewTime.stamp
  let context (owner : Lifecycle.Ownership) : Events.Context :=
    ⟨owner, owner.database, .recovery, ⟨1, 1, 1, true, true, true⟩, [],
      .ok owner.database.canonicalPath, ⟨1, 1, 1⟩⟩
  let takeOver (state : Runtime.State) (path : Lifecycle.RuntimePathEvidence) (now : Nat) := do
    let owner := state.durable.run.owner
    let evidence : Runtime.RecoveryEvidence :=
      ⟨context owner, path, .absent, none, false, true, ⟨owner.process.pid + 1, "reconciler"⟩,
        [], now, wall, .ok (), some path⟩
    succeed "take over terminal run without a recorded exit event"
      (Runtime.step recover state ⟨now, wall, .recover evidence⟩)
  let durable := { reviewRuntime with run := { reviewRun with status := .exited, exitCode := some 7 } }
  let start ← succeed "open exited run for recovery" (Runtime.initial recover durable 0 false [])
  let (interrupted, _) ← takeOver start .pinnedAcquired 1
  expectExact "locked takeover persists the status and original exit"
    (interrupted.durable.run.status, interrupted.durable.run.recoveryOriginStatus)
    (.recovering, some .exited)
  let reloaded ← succeed "fresh recovery opens the durable intermediate state"
    (Runtime.initial recover interrupted.durable 2 false [])
  let (locked, _) ← takeOver reloaded .pinnedAcquired 3
  let (completed, _) ← succeed "finish locked recovery without publishing a loss"
    (Runtime.step recover locked
      ⟨4, wall, .advanceRecovery (context locked.durable.run.owner) none (.ok ())⟩)
  let path := Lifecycle.RuntimePathEvidence.verifiedLoss .directoryMissing
  let (databaseOnly, _) ← takeOver reloaded path 3
  let (directDatabaseOnly, _) ← takeOver start path 1
  for final in [completed, databaseOnly, directDatabaseOnly] do
    expectExact "recovery preserves the exited origin and publishes no loss"
      (final.durable.run.status, final.durable.run.recoveryOriginStatus,
        final.durable.run.exitCode, final.durable.events.length)
      (.exited, some .exited, some 7, 0)

#eval checkRecoveryKeepsTerminalOrigin

private def shutdownStart : Runtime.State :=
  { durable := reviewRuntime, phase := .live }

private def shutdownTurns : List Runtime.Turn := [
  ⟨1, reviewTime.stamp, .stop ⟨.signal, none, [], none, none⟩⟩,
  ⟨4001, reviewTime.stamp, .service none (some {
    reap := some (.ok none)
    close := some (.ok ())
    flushed := some (.ok 0)
    joinedAt := some 4001
    restored := some (.ok ())
    cleanupCommit := some (.ok ())
  })⟩]

private def shutdownResult : Runtime.Completion :=
  .terminated 1 none ["native exit remains unconfirmed"]

private def shutdownVisible : Runtime.Visible :=
  ⟨reviewRun, [], [], [], [], false, ["native exit remains unconfirmed"], 0, 0, 0, false, none⟩

private def shutdownEffects : List Runtime.Effect := [
  .holdProgrammaticInput, .waitChildUntil 2001, .closePty, .displayUntil 3001,
  .stopWriter 4001 4051, .restoreTerminal, .cleanupTransaction 4001, .releaseOwnership,
  .complete shutdownResult]

private def shutdownObserved : Runtime.Observation :=
  .completed shutdownEffects shutdownVisible shutdownResult

private theorem shutdownAccepts : Runtime.Accepts attached shutdownStart shutdownTurns shutdownObserved :=
  ⟨.initial reviewRuntime 0 false [] shutdownStart rfl, by cbv⟩

example : Conformance.Accepts (.runtime attached) (.runtime shutdownStart)
    (shutdownTurns.map Conformance.Turn.runtime) (.runtime shutdownObserved) :=
  ⟨shutdownTurns, rfl, shutdownAccepts⟩

example : ¬ Conformance.Accepts (.runtime attached) (.runtime shutdownStart)
    (shutdownTurns.map Conformance.Turn.runtime)
    (.runtime (.completed shutdownEffects.dropLast shutdownVisible shutdownResult)) := by
  rintro ⟨turns, equal, accepted⟩
  let project : Conformance.Turn → Option Runtime.Turn
    | .runtime turn => some turn
    | _ => none
  have same : shutdownTurns = turns := by
    simpa only [List.filterMap_map, Function.comp_def, project, List.filterMap_some] using
      congrArg (List.filterMap project) equal
  subst turns
  exact Runtime.rejectsChangedEffects shutdownAccepts (by decide) accepted

example : Runtime.runObservation attached shutdownStart
    (shutdownTurns ++ [⟨4002, reviewTime.stamp, .service none none⟩]) =
    .error "runtime invocation already completed" := by cbv

private def trailingUrl : List String := ["cafleet", "message", "show", "7", "--database-url", "x"]
private def leadingUrl : List String := ["cafleet", "--database-url", "x", "message", "show", "7"]

private def codexPolicy (rules : List Backend.PrefixRule) : Backend.CommandPolicy :=
  .codex "on-request" false true rules

private def brokerPolicy := codexPolicy Backend.brokerRules

example : Conformance.Accepts (.agentCommand (.command [] trailingUrl)) (.agentCommand brokerPolicy) []
    (.agentCommand ⟨some "message show", true, some .allow⟩) := rfl

example : Conformance.Accepts (.agentCommand (.command [] leadingUrl)) (.agentCommand brokerPolicy) []
    (.agentCommand ⟨some "message show", false, some .ask⟩) := rfl

example : Conformance.Accepts
    (.agentCommand (.compound [["true"], trailingUrl] "true && cafleet message show 7 --database-url x"))
    (.agentCommand brokerPolicy) [] (.agentCommand ⟨none, false, none⟩) := rfl

example : Conformance.Accepts (.agentCommand (.command [] leadingUrl))
    (.agentCommand (codexPolicy [⟨["cafleet", "--database-url", "x", "message", "show"], .allow⟩])) []
    (.agentCommand ⟨some "message show", false, some .allow⟩) := rfl

example : Conformance.Accepts (.agentCommand (.command [] trailingUrl))
    (.agentCommand (codexPolicy (Backend.brokerRules ++ [⟨["cafleet", "message"], .prompt⟩]))) []
    (.agentCommand ⟨some "message show", true, some .ask⟩) := rfl

example : Conformance.Accepts (.agentCommand (.command [] trailingUrl))
    (.agentCommand (codexPolicy (Backend.brokerRules ++
      [⟨["cafleet", "message"], .prompt⟩, ⟨["cafleet"], .forbidden⟩]))) []
    (.agentCommand ⟨some "message show", true, some .refuse⟩) := rfl
