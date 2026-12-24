import Spec.Cli
import Spec.Runner.Checked

namespace Evidence

structure CommitBusy where
  database : Lifecycle.DatabaseIdentity
  fileBacked : Bool
  rollbackJournal : Bool
  writer : Nat
  reader : Nat
  reservedAt : Nat
  readerAt : Nat
  frameAt : Nat
  updateAt : Nat
  commitAt : Nat
  rollbackAt : Nat
  readerReleasedAt : Nat
  updatedRows : Nat
  commit : Runner.AccountingObservation

def checkCommitBusy (evidence : CommitBusy) : Except String Unit := do
  unless evidence.fileBacked && evidence.rollbackJournal do
    throw "busy-commit evidence requires a file-backed rollback journal"
  unless evidence.reader != evidence.writer do
    throw "the reader and writer must use separate connections"
  unless evidence.reservedAt < evidence.readerAt && evidence.readerAt < evidence.frameAt &&
      evidence.frameAt < evidence.updateAt && evidence.updateAt < evidence.commitAt &&
      evidence.commitAt < evidence.rollbackAt && evidence.rollbackAt < evidence.readerReleasedAt do
    throw "reservation, reader lock, frame, update, commit, rollback and reader release are out of order"
  unless evidence.updatedRows == 1 do
    throw "the accounting update must succeed for exactly one row before commit"
  unless evidence.commit == .failure .commit .busy false (.succeeded true) do
    throw "expected SQLITE_BUSY at commit and a successful rollback restoring autocommit"

structure CliBytes where
  exitCode : Nat
  stdout : ByteArray
  stderr : ByteArray

private def compareCliBytes (actual : Cli.Transition) (expected : CliBytes) : Except String Unit := do
  if let some missing := actual.missingEvidence then
    throw ("missing CLI evidence: " ++ missing)
  unless actual.exitCode == expected.exitCode do throw "CLI exit code differs"
  unless actual.stdout.data == expected.stdout.data do throw "CLI stdout bytes differ"
  unless actual.stderr.data == expected.stderr.data do throw "CLI stderr bytes differ"

def checkCliBytes (argv : List ByteArray) (host : Cli.HostEvidence)
    (expected : CliBytes) : Except String Unit :=
  compareCliBytes (Cli.runBytes argv host) expected

structure CliComparison where
  argv : List ByteArray
  host : Cli.HostEvidence
  expected : CliBytes
  requests : List (String × List String)

def checkCliExchange (evidence : CliComparison) : Except String Unit := do
  let actual := Cli.runBytes evidence.argv evidence.host
  compareCliBytes actual evidence.expected
  let requests := actual.effects.filterMap fun
    | .request operation arguments => some (operation, arguments)
    | _ => none
  unless requests == evidence.requests do throw "ordered CLI host requests or arguments differ"

inductive RetryBranch where
  | untouchedDraft
  | submittedIntermediate
  deriving DecidableEq, Repr

structure RuntimeComparison where
  scenario : Runner.Scenario
  registrations : List Runner.WriteBoundary.Registration
  turns : List Runner.Checked.Turn
  outcome : Runner.Observation
  childBytes : List UInt8

private def acceptedBytes (writes : List Runner.WriteRecord) : List UInt8 :=
  writes.flatMap fun record =>
    match record.result with
    | .accepted count => record.request.bytes.take count
    | _ => []

private def initialRunner (evidence : RuntimeComparison) : Except String Runner.Checked.State := do
  let state ← Runner.create evidence.scenario
  return Runner.Checked.start state evidence.registrations

def checkRuntime (evidence : RuntimeComparison) : Except String Unit := do
  let initial ← initialRunner evidence
  Runner.Checked.check evidence.scenario initial evidence.turns evidence.outcome
  unless acceptedBytes evidence.outcome.visible.writes == evidence.childBytes do
    throw "accepted child bytes differ from the checked writes"

structure BusyReconciliation where
  runtime : RuntimeComparison
  transaction : CommitBusy
  request : Runner.RequestId
  branch : RetryBranch
  busyTurn : Nat
  releaseTurn : Nat

private structure RuntimeTurn where
  before : Runner.State
  turn : Runner.Turn
  after : Runner.State
  effects : List Runner.Effect

private def replayTurns (initial : Runner.Checked.State) (turns : List Runner.Checked.Turn) :
    Except String (List RuntimeTurn) := do
  let mut state := initial
  let mut replayed := #[]
  for turn in turns do
    let (next, effects, _) ← Runner.Checked.run state [turn]
    replayed := replayed.push ⟨state.planning.runner, turn.1, next.planning.runner, effects⟩
    state := next
  return replayed.toList

private def accountRequests (turn : RuntimeTurn) : List (Runner.RequestId × Runner.Accounting × Nat) :=
  turn.effects.filterMap fun
    | .request id (.account pending waitMs) => some (id, pending, waitMs)
    | _ => none

private def journalDelta (turn : RuntimeTurn) : List Runner.MessageMicrostep :=
  turn.after.messages.drop turn.before.messages.length

private def writesDelta (turn : RuntimeTurn) : List Runner.WriteRecord :=
  turn.after.writes.drop turn.before.writes.length

private def automaticMessageWrite : Runner.Effect → Bool
  | .request _ (.ptyWrite write) => match write.target with
    | .message _ => write.stage == .literal || write.stage == .submit
    | _ => false
  | _ => false

private def messageLiteral (part : Runner.MessagePart) : Runner.WriteRecord → Bool
  | record => record.request.target == .message part && record.request.stage == .literal

private def manualBytes (turns : List RuntimeTurn) : List UInt8 :=
  acceptedBytes <| turns.flatMap fun turn =>
    (writesDelta turn).filter fun record => record.request.target == .human

def checkBusyReconciliation (evidence : BusyReconciliation) : Except String Unit := do
  let runtime := evidence.runtime
  let transaction := evidence.transaction
  checkCommitBusy transaction
  checkRuntime runtime
  unless runtime.scenario.owner.database == transaction.database do
    throw "commit observation refers to a different runner database"
  let replayed ← replayTurns (← initialRunner runtime) runtime.turns
  let some busy := replayed[evidence.busyTurn]? | throw "missing busy commit turn"
  let some released := replayed[evidence.releaseTurn]? | throw "missing first turn after reader release"
  unless evidence.busyTurn + 1 < evidence.releaseTurn do throw "missing pending retry interval"
  let [(request, pending, 0)] := accountRequests busy | throw "busy turn must issue one zero-wait accounting request"
  unless request == evidence.request &&
      busy.turn.replies.contains ⟨request, .account pending 0, .accounting transaction.commit⟩ do
    throw "busy commit is not the response to the observed accounting request"
  let busyJournal := journalDelta busy
  let some rolledBack := busyJournal.find? (·.action == .account pending (.accounting transaction.commit)) |
    throw "busy commit did not reach the runner accounting journal"
  let prior := busy.after.messages.takeWhile (·.action != rolledBack.action)
  unless prior.any (·.action == .reserve pending.reservation .committed) &&
      busyJournal.any (·.action == .complete pending) &&
      rolledBack.beforeRows == rolledBack.afterRows && busy.after.pending == some pending do
    throw "busy commit did not preserve the completed literal's durable reservation"
  let part : Runner.MessagePart := ⟨⟨transaction.database, pending.reservation.recipient⟩,
    pending.reservation.id, pending.reservation.written.toNat + 1⟩
  let literal := busy.after.writes.filter (messageLiteral part)
  unless !(acceptedBytes literal).isEmpty && Runner.countAttempts (· == .message part) literal == 1 do
    throw "busy commit must follow one accepted message literal"
  let waiting := (replayed.drop (evidence.busyTurn + 1)).take (evidence.releaseTurn - evidence.busyTurn - 1)
  let mut dueTurns := 0
  for turn in waiting do
    unless turn.before.pending == some pending && turn.after.pending == some pending &&
        !(turn.effects.any automaticMessageWrite) do
      throw "pending reconciliation changed authority or emitted duplicate message bytes"
    let due := (Runner.entryDue turn.before turn.turn).regular
    let accounts := accountRequests turn
    if due then
      let [(id, retry, 0)] := accounts | throw "regular pending turn must have one zero-wait account"
      unless retry == pending &&
          turn.turn.replies.contains ⟨id, .account pending 0, .accounting transaction.commit⟩ do
        throw "pending retry did not account for the same completed part while the reader held the database"
      dueTurns := dueTurns + 1
    else unless accounts.isEmpty do throw "accounting ran before the regular deadline"
  unless dueTurns > 1 do throw "missing repeated regular zero-wait retries"
  unless released.before.pending == some pending &&
      (Runner.entryDue released.before released.turn).regular do
    throw "reader release did not resume the pending accounting at a regular deadline"
  let [(afterRelease, settled, 0)] := accountRequests released |
    throw "reader release must lead to one zero-wait accounting request"
  unless settled == pending &&
      released.turn.replies.contains ⟨afterRelease, .account pending 0, .accounting (.committed true)⟩ do
    throw "reader release did not confirm the original accounting request"
  let finalJournal := replayed.flatMap journalDelta
  let [committed] := finalJournal.filter (·.action == .account pending (.accounting (.committed true))) |
    throw "completed part must be accounted exactly once"
  let updated ← (Queue.complete committed.beforeRows pending.reservation pending.completedAt).mapError reprStr
  unless updated == committed.afterRows do throw "committed row or original completion timestamp differs"
  let forwarded := manualBytes waiting
  match evidence.branch with
  | .untouchedDraft =>
    unless pending.reservation.written + 1 == pending.reservation.total && forwarded.isEmpty do
      throw "untouched draft replay requires an unchanged final-part draft while accounting is pending"
  | .submittedIntermediate =>
    unless pending.reservation.written + 1 < pending.reservation.total && forwarded.contains 13 do
      throw "multipart replay requires an actual manual Enter while its intermediate part is pending"
    let some row := rolledBack.beforeRows.find? (·.id == pending.reservation.id) |
      throw "multipart replay is missing the reserved row"
    unless waiting.any (fun turn => turn.after.outer.verifiedSubmit.isSome &&
        (Runner.inspectEditor turn.after).header row.id row.sender == .matching) do
      throw "matching header was not witnessed after verified manual submission"
    let some firstPlan := busy.after.frozen | throw "multipart replay did not retain its plan while busy"
    unless released.after.frozen.any (fun frozen => frozen.plan == firstPlan.plan) do
      throw "reader release did not retain the original multipart plan"
    let nextPart := { part with part := part.part + 1 }
    let afterReleaseWrites := (replayed.drop evidence.releaseTurn).flatMap writesDelta
    unless !(acceptedBytes (afterReleaseWrites.filter (messageLiteral nextPart))).isEmpty do
      throw "verified clearance did not resume the frozen multipart continuation"

def checkBusyReconciliationSuite (cases : List BusyReconciliation) : Except String Unit := do
  for role in [Runner.Role.member, .director] do
    for branch in [RetryBranch.untouchedDraft, .submittedIntermediate] do
      let [evidence] := cases.filter (fun entry => entry.runtime.scenario.role == role && entry.branch == branch) |
        throw s!"expected exactly one busy reconciliation replay for {repr role}, {repr branch}"
      checkBusyReconciliation evidence

inductive OutputFormat where
  | text | json
  deriving DecidableEq, Repr

inductive ExceptionalDelivery where
  | accountingPending | fenced
  deriving DecidableEq, Repr

inductive ReconciliationScenario where
  | coincidentDeadlines | firstOccupiedInspection | draftRelease | emptyQueueRelease
  | resizeInvalidation | observationInvalidation | earlierExplicitPriority | frozenMultipart
  | busyCommit (branch : RetryBranch) | liveProbesWhilePending | visibleHeaderAfterManualEnter
  | permanentAccountingFailure | ownerMismatch | reservationMismatch | failedZeroByteRelease
  | manualClearanceWithDraftRedraw | liveRetirement | recoveryRetirement | laterQueuedRows
  deriving DecidableEq, Repr

inductive DiagnosticScenario where
  | healthyDuring (state : ExceptionalDelivery) | originalDatabaseRecovery | rootRuntimeNull
  | directorBeforeMembers | firstMemberSameNamespace | liveOverFreshPendingSample
  | freshSampleAfterProbeFailure | staleSampleAfterProbeFailure | defaultMacOSContendedDatabase
  | concurrentClients | stalledClientThroughOccupiedDeadline | identityMismatch | unchangedAttachment
  | priorReleaseGuard | priorReleaseDoctor | priorReleaseSetup | newReleaseAccepts (state : ExceptionalDelivery)
  deriving DecidableEq, Repr

inductive DeliveryComparison where
  | reconciliation (role : Runner.Role) (scenario : ReconciliationScenario)
  | diagnosticOutput (role : Runner.Role) (format : OutputFormat) (scenario : DiagnosticScenario)
  | diagnosticExchange (scenario : DiagnosticScenario)
  deriving DecidableEq, Repr

inductive ComparedObservation where
  | turnDeadlines | editorFrame | manualSubmission | paneResize | observationHealth
  | originalBinding | orderedRequests | acceptedChildBytes | durableRows | frozenParts
  | transactionPhases | rollbackAutocommit | retirementTimestamps | laterRowIdentity
  | exitCodeAndStreams | recoveryArguments | rootRuntime | namespace
  | probeRequestAndReply | sampleAge | concurrentConnectionState | attachmentIdentity
  | databasePath | releaseIdentity | databaseSchema
  deriving DecidableEq, Repr

private def reconciliationObservations : ReconciliationScenario → List ComparedObservation
  | .coincidentDeadlines | .firstOccupiedInspection => [.turnDeadlines, .editorFrame]
  | .draftRelease | .emptyQueueRelease => [.turnDeadlines, .editorFrame]
  | .resizeInvalidation => [.paneResize, .editorFrame]
  | .observationInvalidation => [.observationHealth, .editorFrame]
  | .earlierExplicitPriority => [.turnDeadlines]
  | .frozenMultipart => [.frozenParts, .editorFrame]
  | .busyCommit branch =>
    [.transactionPhases, .rollbackAutocommit, .turnDeadlines, .observationHealth] ++
    match branch with
    | .untouchedDraft => [.editorFrame]
    | .submittedIntermediate => [.manualSubmission, .editorFrame, .frozenParts]
  | .liveProbesWhilePending => [.probeRequestAndReply, .observationHealth]
  | .visibleHeaderAfterManualEnter => [.manualSubmission, .editorFrame]
  | .permanentAccountingFailure | .failedZeroByteRelease => [.transactionPhases]
  | .ownerMismatch | .reservationMismatch => [.originalBinding, .transactionPhases]
  | .manualClearanceWithDraftRedraw => [.manualSubmission, .editorFrame]
  | .liveRetirement | .recoveryRetirement => [.originalBinding, .retirementTimestamps]
  | .laterQueuedRows => [.laterRowIdentity]

private def diagnosticObservations : DiagnosticScenario → List ComparedObservation
  | .healthyDuring _ => [.probeRequestAndReply, .observationHealth]
  | .originalDatabaseRecovery => [.databasePath, .recoveryArguments]
  | .rootRuntimeNull => [.rootRuntime]
  | .directorBeforeMembers | .firstMemberSameNamespace => [.namespace, .probeRequestAndReply, .durableRows]
  | .liveOverFreshPendingSample | .freshSampleAfterProbeFailure | .staleSampleAfterProbeFailure =>
    [.probeRequestAndReply, .sampleAge]
  | .defaultMacOSContendedDatabase => [.databasePath, .probeRequestAndReply, .transactionPhases]
  | .concurrentClients => [.concurrentConnectionState, .probeRequestAndReply]
  | .stalledClientThroughOccupiedDeadline => [.concurrentConnectionState, .turnDeadlines, .editorFrame]
  | .identityMismatch => [.probeRequestAndReply, .originalBinding]
  | .unchangedAttachment => [.attachmentIdentity]
  | .priorReleaseGuard | .priorReleaseDoctor | .priorReleaseSetup | .newReleaseAccepts _ =>
    [.exitCodeAndStreams, .releaseIdentity, .databaseSchema, .durableRows]

def DeliveryComparison.observables : DeliveryComparison → List ComparedObservation
  | .reconciliation _ scenario =>
    [.orderedRequests, .acceptedChildBytes, .durableRows] ++ reconciliationObservations scenario
  | .diagnosticOutput _ _ scenario =>
    [.exitCodeAndStreams, .orderedRequests] ++ diagnosticObservations scenario
  | .diagnosticExchange scenario =>
    .orderedRequests :: diagnosticObservations scenario

def requiredDeliveryComparisons : List DeliveryComparison :=
  let roles := [Runner.Role.member, .director]
  let formats := [OutputFormat.text, .json]
  let runtime := roles.flatMap fun role => ([
    .coincidentDeadlines, .firstOccupiedInspection, .draftRelease, .emptyQueueRelease,
    .resizeInvalidation, .observationInvalidation, .earlierExplicitPriority, .frozenMultipart,
    .busyCommit .untouchedDraft, .busyCommit .submittedIntermediate, .liveProbesWhilePending,
    .visibleHeaderAfterManualEnter, .permanentAccountingFailure, .ownerMismatch, .reservationMismatch,
    .failedZeroByteRelease, .manualClearanceWithDraftRedraw, .liveRetirement, .recoveryRetirement,
    .laterQueuedRows] : List ReconciliationScenario).map (.reconciliation role)
  let output := roles.flatMap fun role => formats.flatMap fun format =>
    ([.healthyDuring .accountingPending, .healthyDuring .fenced, .originalDatabaseRecovery] :
      List DiagnosticScenario).map (.diagnosticOutput role format)
  let exchange := ([.directorBeforeMembers, .firstMemberSameNamespace, .liveOverFreshPendingSample,
    .freshSampleAfterProbeFailure, .staleSampleAfterProbeFailure, .defaultMacOSContendedDatabase,
    .concurrentClients, .stalledClientThroughOccupiedDeadline, .identityMismatch, .unchangedAttachment,
    .priorReleaseGuard, .priorReleaseDoctor, .priorReleaseSetup, .newReleaseAccepts .accountingPending,
    .newReleaseAccepts .fenced] : List DiagnosticScenario).map DeliveryComparison.diagnosticExchange
  runtime ++ output ++ [.diagnosticOutput .director .json .rootRuntimeNull] ++ exchange

attribute [spec_entry] CommitBusy checkCommitBusy CliBytes checkCliBytes CliComparison checkCliExchange RetryBranch RuntimeComparison
  checkRuntime BusyReconciliation checkBusyReconciliation checkBusyReconciliationSuite
  OutputFormat ExceptionalDelivery ReconciliationScenario DiagnosticScenario DeliveryComparison ComparedObservation
  DeliveryComparison.observables requiredDeliveryComparisons

end Evidence
