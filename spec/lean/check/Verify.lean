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
  checkAxioms name
  unless (← labelled `spec_entry).contains name do
    throwError "{name} is missing the spec_entry label"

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

private def checkLayout : IO Unit := do
  for (label, actual, expected) in [
      ("eighth pane", Layout.canAdmit false 135 7 15, true),
      ("ninth pane", Layout.canAdmit false 135 8 15, false),
      ("first pane in a short overflow column", Layout.canAdmit true 10 0 16, true),
      ("first pane in a short regular column", Layout.canAdmit false 10 0 16, false)] do
    unless actual == expected do
      throw <| IO.userError s!"Layout.canAdmit: {label}: expected {expected}, got {actual}"

#eval checkLayout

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

private def guideModulePath (moduleName : Name) : String :=
  "lean/" ++ String.intercalate "/" (moduleName.toString.splitOn ".") ++ ".lean"

private def checkGuide : CoreM Unit := do
  let guide ← IO.FS.lines "../SPEC.md"
  let entries ← labelled `spec_entry
  let env ← getEnv
  for name in [`Layout.canAdmit, `Messaging.Select, `Messaging.Reachable, `Input.Trace] do
    unless entries.contains name do
      throwError "{name} is missing the spec_entry label"
  let mut seen : Std.HashSet Name := {}
  let mut covered : Std.HashSet Name := {}
  for index in [:guide.size] do
    let line := guide[index]!
    if line.contains " — [`" ||
        (line.contains "](lean/Spec/" && (line.contains " — " || line.contains "[`")) then
      let location := s!"../SPEC.md:{index + 1}"
      let some entry := parseGuideEntry line
        | throwError "{location}: malformed declaration entry: {line}"
      let some name := entries.find? (·.toString == entry.declaration)
        | throwError "{location}: unexpected declaration {entry.declaration}"
      if seen.contains name then
        throwError "{location}: duplicate declaration {name}"
      let some moduleIndex := env.getModuleIdxFor? name
        | throwError "{location}: missing defining module for {name}"
      let moduleName := env.header.moduleNames[moduleIndex.toNat]!
      let expectedPath := guideModulePath moduleName
      unless entry.path == expectedPath do
        throwError "{location}: {name} is defined in {expectedPath}, linked to {entry.path}"
      checkAxioms name
      seen := seen.insert name
      covered := covered.insert moduleName
  for name in entries do
    unless seen.contains name do
      throwError "../SPEC.md: missing labelled declaration {name}"
  for moduleName in env.header.moduleNames do
    if (`Spec).isPrefixOf moduleName && moduleName != `Spec && moduleName != `Spec.Guide then
      unless covered.contains moduleName do
        throwError "../SPEC.md: behavioral module {moduleName} has no public entries"

run_cmd Elab.Command.liftCoreM checkGuide
