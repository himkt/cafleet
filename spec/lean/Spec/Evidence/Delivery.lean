import Spec.Cli
import Spec.Runner.Multipart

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

private def compareCliBytes (argv : List ByteArray) (host : Cli.HostEvidence)
    (expected : CliBytes) : Except String Cli.Transition :=
  Cli.compareOutput argv host {
    exitCode := expected.exitCode
    stdout := expected.stdout
    stderr := expected.stderr
  }

def checkCliBytes (argv : List ByteArray) (host : Cli.HostEvidence)
    (expected : CliBytes) : Except String Unit :=
  (compareCliBytes argv host expected).map fun _ => ()

structure CliComparison where
  argv : List ByteArray
  host : Cli.HostEvidence
  expected : CliBytes
  requests : List (String × List String)

def checkCliExchange (evidence : CliComparison) : Except String Unit := do
  let actual ← compareCliBytes evidence.argv evidence.host evidence.expected
  let requests := actual.effects.filterMap fun
    | .request operation arguments => some (operation, arguments)
    | _ => none
  unless requests == evidence.requests do throw "ordered CLI host requests or arguments differ"

structure CliWriterObservation where
  attempted : ByteArray
  acceptedCount : Nat
  remaining : ByteArray
  writer : Formatting.WriteResult
  observed : CliBytes

@[spec_entry] def checkCliWriter (result : Formatting.Result) (status : Nat) (diagnostics : String)
    (evidence : CliWriterObservation) : Except String Unit := do
  let bytes ← Formatting.render result
  unless evidence.attempted.data == bytes.data do throw "attempted CLI output bytes differ"
  let count := evidence.acceptedCount
  unless count ≤ bytes.size do throw "CLI writer accepted more bytes than attempted"
  unless evidence.observed.stdout.data == (bytes.extract 0 count).data do
    throw "accepted CLI output prefix differs"
  unless evidence.remaining.data == (bytes.extract count bytes.size).data do
    throw "remaining CLI output suffix differs"
  if let .written := evidence.writer then
    unless count == bytes.size do throw "successful CLI write left bytes unwritten"
  let completion := Formatting.finish status diagnostics evidence.writer
  unless evidence.observed.exitCode == completion.exitCode do throw "CLI writer exit status differs"
  unless evidence.observed.stderr.data == completion.stderr.toUTF8.data do
    throw "CLI writer stderr bytes differ"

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

private def checkRuntimeTrace (evidence : RuntimeComparison) :
    Except String (List Runner.Planning.Execution) := do
  let initial ← initialRunner evidence
  let ((final, effects, _), trace) ← Runner.Checked.runWithTrace initial evidence.turns
  let runner := final.planning.runner
  let actual : Runner.Observation := ⟨effects, runner.visible, runner.status⟩
  unless actual == evidence.outcome do throw "runner observation differs from checked execution"
  unless acceptedBytes evidence.outcome.visible.writes == evidence.childBytes do
    throw "accepted child bytes differ from the checked writes"
  return trace

def checkRuntime (evidence : RuntimeComparison) : Except String Unit :=
  (checkRuntimeTrace evidence).map fun _ => ()

structure BusyReconciliation where
  runtime : RuntimeComparison
  transaction : CommitBusy
  request : Runner.RequestId
  branch : RetryBranch
  busyTurn : Nat
  releaseTurn : Nat

private def accountRequests (turn : Runner.Planning.Execution) :
    List (Runner.RequestId × Runner.Accounting × Nat) :=
  turn.effects.filterMap fun
    | .request id (.account pending waitMs) => some (id, pending, waitMs)
    | _ => none

private def journalDelta (turn : Runner.Planning.Execution) : List Runner.MessageMicrostep :=
  turn.after.messages.drop turn.before.messages.length

private def writesDelta (turn : Runner.Planning.Execution) : List Runner.WriteRecord :=
  turn.after.writes.drop turn.before.writes.length

private def rolledBackBusy : Runner.AccountingObservation :=
  .failure .commit .busy false (.succeeded true)

private structure RetryTurn where
  due : Bool
  pendingBefore : Bool
  pendingAfter : Bool
  accounts : List (Queue.Reservation × String × Nat × Runner.AccountingObservation)
  automaticWrite : Bool

private def checkRetries (reservation : Queue.Reservation) (completedAt : String)
    (waiting : List RetryTurn) (settled : RetryTurn) (before after : List Storage.MessageRow) :
    Except String Unit := do
  unless (waiting.filter (·.due)).length ≥ 2 && settled.due do
    throw "expected repeated regular retries and settlement at a regular deadline"
  for turn in waiting ++ [settled] do
    unless turn.pendingBefore && !turn.automaticWrite do
      throw "pending reconciliation changed authority or emitted duplicate message bytes"
    let result := if turn.pendingAfter then rolledBackBusy else .committed true
    let expected := if turn.due then [(reservation, completedAt, 0, result)] else []
    unless turn.accounts == expected do
      throw "retry changed the pending account, zero wait, or due outcome"
  unless waiting.all (·.pendingAfter) && !settled.pendingAfter do
    throw "settlement must commit the pending account exactly once"
  let updated ← (Queue.complete before reservation completedAt).mapError reprStr
  unless updated == after do throw "committed row or original completion timestamp differs"

private def runnerRetry (pending : Runner.Accounting) (turn : Runner.Planning.Execution) :
    Except String RetryTurn := do
  let accounts ← (accountRequests turn).mapM fun (id, account, waitMs) => do
    let some ⟨_, _, .accounting result⟩ := turn.turn.replies.find?
        (fun reply => reply.id == id && reply.request == .account account waitMs) |
      throw "retry is missing its accounting reply"
    unless account.owner == pending.owner do throw "retry changed accounting ownership"
    return (account.reservation, account.completedAt, waitMs, result)
  unless turn.after.pending.all (· == pending) do throw "retry replaced pending accounting"
  return ⟨(Runner.entryDue turn.before turn.turn).regular, turn.before.pending == some pending,
    turn.after.pending.isSome, accounts, turn.effects.any Runner.WriteBoundary.notificationEffect⟩

private def messageLiteral (part : Runner.MessagePart) : Runner.WriteRecord → Bool
  | record => record.request.target == .message part && record.request.stage == .literal

private def manualBytes (turns : List Runner.Planning.Execution) : List UInt8 :=
  acceptedBytes <| turns.flatMap fun turn =>
    (writesDelta turn).filter fun record => record.request.target == .human

def checkBusyReconciliation (evidence : BusyReconciliation) : Except String Unit := do
  let runtime := evidence.runtime
  let transaction := evidence.transaction
  checkCommitBusy transaction
  let replayed ← checkRuntimeTrace runtime
  unless runtime.scenario.owner.database == transaction.database do
    throw "commit observation refers to a different runner database"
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
  let finalJournal := replayed.flatMap journalDelta
  let [committed] := finalJournal.filter (·.action == .account pending (.accounting (.committed true))) |
    throw "completed part must be accounted exactly once"
  unless (journalDelta released).any (·.action == committed.action) do throw "account settlement occurred outside the release turn"
  checkRetries pending.reservation pending.completedAt (← waiting.mapM (runnerRetry pending))
    (← runnerRetry pending released) committed.beforeRows committed.afterRows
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
    let header := s!"[cafleet #{row.id} from #{row.sender}]"
    unless waiting.any (fun turn =>
      let editor := Runner.inspectEditor turn.after
      let first := editor.editor.bind (Detector.extract editor.backend editor.screen)
      turn.after.outer.verifiedSubmit.isSome && editor.verifiedChat &&
        match first.bind (fun content => content.visibleItems.head?) with
        | some (Detector.TextItem.text text) => text == header || text.startsWith (header ++ " ")
        | _ => false) do
      throw "matching header was not witnessed after verified manual submission"
    let some firstPlan := busy.after.frozen | throw "multipart replay did not retain its plan while busy"
    unless released.after.frozen.any (fun frozen => frozen.plan == firstPlan.plan) do
      throw "reader release did not retain the original multipart plan"
    let nextPart := { part with part := part.part + 1 }
    let afterReleaseWrites := (replayed.drop evidence.releaseTurn).flatMap writesDelta
    unless !(acceptedBytes (afterReleaseWrites.filter (messageLiteral nextPart))).isEmpty do
      throw "verified clearance did not resume the frozen multipart continuation"

def checkSubmittedIntermediate : Except String Unit := do
  let fixture := Runner.Multipart.scenarioCase true
  let (registrations, turns) ← Runner.Multipart.submittedIntermediate
  let childBytes := fixture.observation.visible.writes.flatMap (·.request.bytes)
  let runtime : RuntimeComparison := ⟨fixture.scenario, registrations, turns, fixture.observation, childBytes⟩
  let transaction : CommitBusy := ⟨fixture.scenario.owner.database, true, true, 1, 2,
    0, 1, 2, 3, 4, 5, 6, 1, rolledBackBusy⟩
  checkBusyReconciliation ⟨runtime, transaction, ⟨1, 2⟩, .submittedIntermediate, 0, 6⟩

structure Occurrence where
  monotonicMs : Nat
  ordinal : Nat
  deriving DecidableEq, Repr

private def Occurrence.before (first second : Occurrence) : Bool :=
  first.ordinal < second.ordinal && first.monotonicMs ≤ second.monotonicMs

inductive AccountingPhase where
  | begin (waitMs : Nat)
  | update (rows : Nat)
  | commitBusy (autocommit : Bool)
  | rollback (autocommit : Bool)
  | committed
  deriving DecidableEq, Repr

structure AccountAttempt where
  reservation : Queue.Reservation
  attemptedAt : String
  completedAt : String
  phases : List (Occurrence × AccountingPhase)
  deriving DecidableEq, Repr

inductive BusyWriteKind where
  | human | literal | submit
  deriving DecidableEq, Repr

structure BusyWrite where
  kind : BusyWriteKind
  bytes : List UInt8
  result : Runner.WriteResult
  deriving DecidableEq, Repr

structure BusyTurn where
  occurred : Occurrence
  regularDeadline : Nat
  pendingBefore : Bool
  pendingAfter : Bool
  screenSeq : Nat
  editor : String
  matchingHeader : Bool
  verifiedSubmitSeq : Option Nat
  cleared : Bool
  healthy : Bool
  attempts : List BusyWrite
  accounts : List AccountAttempt
  deriving DecidableEq, Repr

structure BusyTrace where
  role : Runner.Role
  branch : RetryBranch
  fileBacked : Bool
  journalMode : String
  writer : Nat
  reader : Nat
  readerLocked : Occurrence
  readerUnlocked : Occurrence
  durableBefore : Storage.MessageRow
  durableAfter : Storage.MessageRow
  completedAt : String
  turns : List BusyTurn
  childBytes : List UInt8
  initial : List UInt8
  continuation : Option (List UInt8)
  deriving DecidableEq, Repr

private def ordered (positions : List Occurrence) : Bool :=
  (positions.zip positions.tail).all fun (first, second) => first.before second

private def acceptedBusyBytes (write : BusyWrite) : List UInt8 :=
  match write.result with
  | .accepted count => write.bytes.take count
  | _ => []

private def hasBusyHeader (role : Runner.Role) (row : Storage.MessageRow) (screen : String) : Bool :=
  let prompt := if role == .member then "Synthetic input: " else "› "
  let expected := s!"{prompt}[cafleet #{row.id} from #{row.sender}] "
  (screen.splitOn "\n").any (·.startsWith expected)

private def emptyBusyEditor (role : Runner.Role) (screen : String) : Bool :=
  let lines := (screen.splitOn "\n").filter (!·.trimAscii.isEmpty)
  match role, lines with
  | .member, ["Synthetic state", "State end"] => true
  | .director, [top, "› Ask Codex", bottom, footer] =>
    !top.isEmpty && top == bottom && top.toList.all (· == '─') && footer.startsWith "  GPT-"
  | _, _ => false

private def checkLiteralAttempts (literal : List UInt8) (writes : List BusyWrite) :
    Except String Unit := do
  unless !literal.isEmpty && !writes.isEmpty do throw "missing frozen literal or PTY write attempt"
  let accepted := writes.flatMap acceptedBusyBytes
  let framed := Detector.pasteOpen.data.toList ++ literal ++ Detector.pasteClose.data.toList
  unless accepted == literal || accepted == framed do
    throw "accepted PTY prefixes differ from the frozen literal or its paste framing"
  let mut remaining := accepted
  for write in writes do
    let .accepted count := write.result | throw "literal attempt made no progress"
    unless write.kind == .literal && count > 0 && count ≤ write.bytes.length &&
        write.bytes == remaining.take write.bytes.length do
      throw "literal write attempt differs from the next frozen byte prefix"
    remaining := remaining.drop count

private def observedAccount (lower : Occurrence) (upper : Option Occurrence)
    (unlock : Occurrence) (attempt : AccountAttempt) :
    Except String (Queue.Reservation × String × Nat × Runner.AccountingObservation) := do
  let positions := attempt.phases.map Prod.fst
  unless ordered positions && positions.all (fun occurred => lower.before occurred && upper.all occurred.before) do
    throw "accounting phases are outside their observed runner turn or out of order"
  let (waitMs, result, commits) ← match attempt.phases.map Prod.snd with
    | [.begin waitMs, .update 1, .committed] => pure (waitMs, Runner.AccountingObservation.committed true, true)
    | [.begin waitMs, .update 1, .commitBusy false, .rollback true] => pure (waitMs, rolledBackBusy, false)
    | _ => throw "accounting phases must show one update and a confirmed commit or rollback"
  unless positions.all (if commits then unlock.before else (·.before unlock)) do
    throw "accounting phases disagree with reader unlock chronology"
  return (attempt.reservation, attempt.completedAt, waitMs, result)

private def checkBusyTrace (trace : BusyTrace) : Except String Unit := do
  unless trace.fileBacked && ["delete", "truncate", "persist"].contains trace.journalMode &&
      trace.writer != trace.reader do
    throw "busy-commit trace requires separate connections to a file-backed rollback journal"
  unless trace.readerLocked.before trace.readerUnlocked && ordered (trace.turns.map (·.occurred)) do
    throw "runner turns or reader events are out of occurrence order"
  let before := trace.durableBefore
  let some reservedAt := before.previewReservedAt | throw "missing durable reservation timestamp"
  let reservation : Queue.Reservation :=
    ⟨before.recipient, before.id, before.previewTotal, before.previewWritten, reservedAt⟩
  let some reservedTime := Timestamp.parse reservedAt | throw "invalid reservation timestamp"
  let some completeTime := Timestamp.parse trace.completedAt | throw "invalid original completion timestamp"
  let firstIndex := trace.turns.findIdx (fun turn => !turn.accounts.isEmpty)
  let some first := trace.turns[firstIndex]? | throw "missing initial busy commit"
  let writes := trace.turns.flatMap (·.attempts)
  unless writes.flatMap acceptedBusyBytes == trace.childBytes do
    throw "accepted child bytes differ from recorded PTY attempts"
  let initial := (trace.turns.take (firstIndex + 1)).flatMap (·.attempts)
  checkLiteralAttempts trace.initial initial
  unless first.pendingAfter do
    throw "initial literal did not enter accounting pending under the reader lock"
  let [firstAccount] := first.accounts | throw "initial busy turn must issue one account"
  unless firstAccount.reservation == reservation && firstAccount.completedAt == trace.completedAt do
    throw "initial account differs from the durable reservation or original completion timestamp"
  let some attemptTime := Timestamp.parse firstAccount.attemptedAt | throw "invalid original PTY attempt timestamp"
  unless reservedTime < attemptTime && attemptTime < completeTime do
    throw "PTY attempt timestamp must fall between reservation and completion"
  let initialAccount ← observedAccount first.occurred (trace.turns[firstIndex + 1]?.map (·.occurred))
    trace.readerUnlocked firstAccount
  unless initialAccount == (reservation, trace.completedAt, 0, rolledBackBusy) do
    throw "initial accounting must show a zero-wait busy commit and rollback"
  unless firstAccount.phases.any (fun (occurred, phase) =>
      phase == .commitBusy false && trace.readerLocked.before occurred) do
    throw "reader did not hold its transaction at the initial busy commit"
  let later := trace.turns.drop (firstIndex + 1)
  let settleIndex := later.findIdx (fun turn =>
    trace.readerUnlocked.before turn.occurred && turn.regularDeadline ≤ turn.occurred.monotonicMs)
  let some settled := later[settleIndex]? | throw "missing first due turn after reader unlock"
  let waiting := later.take settleIndex
  let resumed := later.drop (settleIndex + 1)
  let mut retries : Array RetryTurn := #[]
  let mut nextDeadline := first.regularDeadline
  if nextDeadline ≤ first.occurred.monotonicMs then
    nextDeadline := first.occurred.monotonicMs + 250
  for (turn, index) in (waiting ++ [settled]).zipIdx do
    let next := later[index + 1]?.map (·.occurred)
    unless turn.regularDeadline == nextDeadline do
      throw "retry changed the regular deadline or pending accounting"
    let due := nextDeadline ≤ turn.occurred.monotonicMs
    let accounts ← turn.accounts.mapM fun attempt => do
      unless attempt.attemptedAt == firstAccount.attemptedAt do
        throw "retry changed the original PTY attempt timestamp"
      observedAccount turn.occurred next trace.readerUnlocked attempt
    if due then nextDeadline := turn.occurred.monotonicMs + 250
    retries := retries.push ⟨due, turn.pendingBefore, turn.pendingAfter, accounts,
      turn.attempts.any (·.kind != .human)⟩
  let some settlement := retries.back? | throw "missing settlement after busy retries"
  checkRetries reservation trace.completedAt retries.toList.dropLast settlement [before] [trace.durableAfter]
  unless settled.attempts.isEmpty do throw "accounting-only settlement issued a PTY write"
  unless resumed.all (fun turn => turn.accounts.all (·.reservation != reservation)) do
    throw "original pending account was settled more than once"
  let manual := waiting.flatMap (·.attempts)
  let after := resumed.flatMap (·.attempts)
  match trace.branch with
  | .untouchedDraft =>
    let painted := (waiting ++ [settled]).dropWhile (!·.matchingHeader)
    let observed :: _ := painted | throw "missing matching header in the untouched draft"
    unless reservation.written + 1 == reservation.total && manual.isEmpty && after.isEmpty &&
        trace.continuation.isNone &&
        hasBusyHeader trace.role before observed.editor &&
        painted.all (fun turn => turn.healthy && turn.matchingHeader && turn.editor == observed.editor) do
      throw "untouched final draft or its child bytes changed during accounting"
  | .submittedIntermediate =>
    let [enter] := manual | throw "expected one manual Enter PTY attempt"
    unless reservation.written + 1 < reservation.total && enter.bytes == [13] &&
        enter.result == .accepted 1 do
      throw "intermediate draft did not receive exactly one manual Enter"
    let entered := waiting.findIdx (fun turn => !turn.attempts.isEmpty)
    let submitted := waiting.findIdx (fun turn =>
      turn.healthy && turn.matchingHeader && turn.verifiedSubmitSeq.isSome &&
        hasBusyHeader trace.role before turn.editor)
    let some witnessed := waiting[submitted]? | throw "missing verified submit with matching header"
    let some watermark := witnessed.verifiedSubmitSeq | throw "missing submission watermark"
    let beforeResume := (waiting.drop (submitted + 1)) ++ [settled]
    let next := resumed.findIdx (fun turn => !turn.attempts.isEmpty)
    let some continued := resumed[next]? | throw "missing frozen continuation"
    unless entered ≤ submitted && watermark ≤ witnessed.screenSeq do
      throw "verified submission preceded Enter or has a future watermark"
    let eligible := fun (turn : BusyTurn) => turn.healthy && turn.cleared && !turn.matchingHeader &&
      turn.screenSeq > watermark && emptyBusyEditor trace.role turn.editor
    let mut clearance := none
    let mut invalidatedAt := watermark
    for turn in beforeResume ++ resumed.take next do
      if eligible turn then
        clearance := if invalidatedAt < turn.screenSeq then some turn.screenSeq else none
      else
        invalidatedAt := max invalidatedAt turn.screenSeq
        clearance := none
    unless clearance.any (· ≤ continued.screenSeq) && eligible continued do
      throw "continuation requires a fresh empty editor through the write boundary"
    let some continuation := trace.continuation | throw "missing frozen continuation bytes"
    checkLiteralAttempts continuation after
    unless settled.occurred.before continued.occurred do
      throw "continuation did not resume its frozen bytes on a later turn"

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

private def checkDeliveryInventory (expected : List DeliveryComparison)
    (checked : List (DeliveryComparison × List ComparedObservation)) : Except String Unit := do
  for (comparison, fields) in checked do
    unless expected.contains comparison do throw s!"unexpected delivery comparison {repr comparison}"
    unless fields.length == fields.eraseDups.length &&
        fields.all comparison.observables.contains &&
        comparison.observables.all fields.contains do
      throw s!"delivery observation fields differ for {repr comparison}"
  for comparison in expected do
    unless (checked.filter (·.1 == comparison)).length == 1 do
      throw s!"expected exactly one checked delivery comparison for {repr comparison}"

def DeliveryComparison.requiresExternal : DeliveryComparison → Bool
  | .diagnosticExchange .defaultMacOSContendedDatabase
  | .diagnosticExchange .priorReleaseGuard
  | .diagnosticExchange .priorReleaseDoctor
  | .diagnosticExchange .priorReleaseSetup
  | .diagnosticExchange (.newReleaseAccepts _) => true
  | _ => false

def checkLocalDeliveryComparisons
    (checked : List (DeliveryComparison × List ComparedObservation)) : Except String Unit :=
  checkDeliveryInventory (requiredDeliveryComparisons.filter (!·.requiresExternal)) checked

def BusyTrace.comparison (trace : BusyTrace) : DeliveryComparison :=
  .reconciliation trace.role (.busyCommit trace.branch)

def checkBusyReconciliationSuite (cases : List BusyTrace) : Except String Unit := do
  let expected := requiredDeliveryComparisons.filter fun
    | .reconciliation _ (.busyCommit _) => true
    | _ => false
  let checked ← cases.mapM fun trace => do
    let comparison := trace.comparison
    (checkBusyTrace trace).mapError fun cause => s!"{repr comparison}: {cause}"
    return (comparison, comparison.observables)
  checkDeliveryInventory expected checked

attribute [spec_entry] CommitBusy checkCommitBusy CliBytes checkCliBytes CliComparison checkCliExchange RetryBranch RuntimeComparison
  checkRuntime BusyReconciliation checkBusyReconciliation checkBusyReconciliationSuite
  OutputFormat ExceptionalDelivery ReconciliationScenario DiagnosticScenario DeliveryComparison ComparedObservation
  DeliveryComparison.observables requiredDeliveryComparisons
  DeliveryComparison.requiresExternal checkLocalDeliveryComparisons

end Evidence

attribute [guide_entry] Evidence.requiredDeliveryComparisons Evidence.checkCliBytes
  Evidence.checkCliExchange Evidence.checkRuntime Evidence.checkCommitBusy
  Evidence.checkBusyReconciliation Evidence.checkBusyReconciliationSuite
