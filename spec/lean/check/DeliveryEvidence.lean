import Spec.Evidence.Delivery
import Spec.Evidence.DeliveryDiagnostics
import Spec.Evidence.DeliveryExternal
import Spec.Screens.Raw
import Spec.Wire

open Lean (Json)
open Evidence
open Evidence.Screens (allowed atField closed nullable)

private def array (decode : Json → Except String α) (value : Json) : Except String (List α) := do
  (← value.getArr?).toList.mapM decode

private abbrev bytes := DeliveryExternal.bytes

private def occurrence (value : Json) : Except String Occurrence := do
  return ⟨← atField value "monotonic_ms" Json.getNat?, ← atField value "ordinal" Json.getNat?⟩

private def boundary (value : Json) : Except String Occurrence := do
  closed value ["monotonic_ms", "ordinal"]
  occurrence value

private def row (value : Json) : Except String Storage.MessageRow := do
  closed value ["id", "sender", "recipient", "created_at", "status", "status_timestamp",
    "text", "preview_total", "preview_written", "preview_reserved_at"]
  let observed : Storage.MessageRow := ⟨← atField value "id" Json.getInt?, ← atField value "sender" Json.getInt?,
    ← atField value "recipient" Json.getInt?, ← atField value "created_at" Json.getStr?,
    ← atField value "status" Json.getStr?, ← atField value "status_timestamp" Json.getStr?,
    ← atField value "text" Json.getStr?, ← atField value "preview_total" Json.getInt?,
    ← atField value "preview_written" Json.getInt?,
    ← atField value "preview_reserved_at" (nullable Json.getStr?)⟩
  let _ ← (Storage.status observed.status).mapError fun cause => s!"invalid durable message status: {repr cause}"
  unless Storage.previewConstraint observed do throw "invalid durable preview reservation"
  return observed

private def phase (value : Json) : Except String (Occurrence × AccountingPhase) := do
  let fields := ["monotonic_ms", "ordinal", "kind"]
  let occurred ← occurrence value
  let kind ← atField value "kind" Json.getStr?
  let result ← match kind with
    | "begin" => do
      closed value (fields ++ ["wait_ms"])
      pure (.begin (← atField value "wait_ms" Json.getNat?))
    | "update" => do
      closed value (fields ++ ["rows"])
      pure (.update (← atField value "rows" Json.getNat?))
    | "commit_busy" => do
      closed value (fields ++ ["autocommit"])
      pure (.commitBusy (← atField value "autocommit" Json.getBool?))
    | "rollback" => do
      closed value (fields ++ ["autocommit"])
      pure (.rollback (← atField value "autocommit" Json.getBool?))
    | "committed" => do
      closed value fields
      pure .committed
    | _ => throw s!"unexpected accounting phase {repr kind}"
  return (occurred, result)

private def account (value : Json) : Except String AccountAttempt := do
  closed value ["recipient", "id", "total", "written", "reserved_at", "attempted_at", "completed_at", "phases"]
  let reservation : Queue.Reservation := ⟨← atField value "recipient" Json.getInt?,
    ← atField value "id" Json.getInt?, ← atField value "total" Json.getInt?,
    ← atField value "written" Json.getInt?, ← atField value "reserved_at" Json.getStr?⟩
  return ⟨reservation, ← atField value "attempted_at" Json.getStr?, ← atField value "completed_at" Json.getStr?,
    ← atField value "phases" (array phase)⟩

private def write (value : Json) (extra : List String := []) : Except String BusyWrite := do
  closed value (["target", "bytes_hex", "accepted", "result"] ++ extra)
  let target ← atField value "target" (allowed ["human", "literal", "submit"])
  let kind : BusyWriteKind := if target == "human" then .human
    else if target == "literal" then .literal else .submit
  let accepted ← atField value "accepted" Json.getNat?
  let result ← atField value "result" Json.getStr?
  let outcome : Runner.WriteResult ← match result with
    | "accepted" => pure (.accepted accepted)
    | "no_io" => do
      unless accepted == 0 do throw "zero-I/O attempt accepted bytes"
      pure .noIO
    | "possible_io" => do
      unless accepted == 0 do throw "unknown write result claims accepted bytes"
      pure .possibleIO
    | "failed" => do
      unless accepted == 0 do throw "failed write claims accepted bytes"
      pure .failed
    | _ => throw s!"unexpected PTY result {repr result}"
  let literal ← atField value "bytes_hex" bytes
  unless !literal.isEmpty && accepted ≤ literal.length do throw "invalid attempted or accepted bytes"
  return ⟨kind, literal, outcome⟩

private def turn (value : Json) : Except String BusyTurn := do
  closed value ["monotonic_ms", "ordinal", "regular_deadline_ms", "pending_before",
    "pending_after", "screen_seq", "editor", "matching_header", "verified_submit_seq",
    "cleared", "healthy", "pty_attempts", "accounts"]
  return {
    occurred := ← occurrence value
    regularDeadline := ← atField value "regular_deadline_ms" Json.getNat?
    pendingBefore := ← atField value "pending_before" Json.getBool?
    pendingAfter := ← atField value "pending_after" Json.getBool?
    screenSeq := ← atField value "screen_seq" Json.getNat?
    editor := ← atField value "editor" Json.getStr?
    matchingHeader := ← atField value "matching_header" Json.getBool?
    verifiedSubmitSeq := ← atField value "verified_submit_seq" (nullable Json.getNat?)
    cleared := ← atField value "cleared" Json.getBool?
    healthy := ← atField value "healthy" Json.getBool?
    attempts := ← atField value "pty_attempts" (array write)
    accounts := ← atField value "accounts" (array account) }

private def trace (filename : String) (value : Json) : Except String BusyTrace := do
  closed value ["id", "role", "branch", "file_backed", "journal_mode", "writer", "reader",
    "reader_locked", "reader_unlocked", "durable_before", "durable_after", "completed_at",
    "turns", "child_bytes_hex", "initial_hex", "continuation_hex"]
  let role ← atField value "role" (allowed ["member", "director"])
  let branch ← atField value "branch" (allowed ["untouched_draft", "submitted_intermediate"])
  let id ← atField value "id" Json.getStr?
  unless id == s!"{role}_{branch}" && filename == id ++ ".jsonl" do
    throw "busy replay ID, filename, role or branch differs"
  return {
    role := if role == "member" then .member else .director
    branch := if branch == "untouched_draft" then .untouchedDraft else .submittedIntermediate
    fileBacked := ← atField value "file_backed" Json.getBool?
    journalMode := ← atField value "journal_mode" Json.getStr?
    writer := ← atField value "writer" Json.getNat?
    reader := ← atField value "reader" Json.getNat?
    readerLocked := ← atField value "reader_locked" boundary
    readerUnlocked := ← atField value "reader_unlocked" boundary
    durableBefore := ← atField value "durable_before" row
    durableAfter := ← atField value "durable_after" row
    completedAt := ← atField value "completed_at" Json.getStr?
    turns := ← atField value "turns" (array turn)
    childBytes := ← atField value "child_bytes_hex" bytes
    initial := ← atField value "initial_hex" bytes
    continuation := ← atField value "continuation_hex" (nullable bytes) }

private def decode (filename contents : String)
    (parse : String → Json → Except String α) : Except String α := do
  let [line, ""] := contents.splitOn "\n" | throw "expected one complete JSONL record"
  parse filename (← Wire.parse line)

private def expectRejection (result : Except String α) (reason : String) : Except String Unit :=
  match result with
  | .error cause => unless cause.endsWith reason do throw s!"expected {reason}, got {cause}"
  | .ok _ => throw s!"accepted mutation: {reason}"

private def checkMutations (cases : List BusyTrace) : Except String Unit := do
  let some baseline := cases.find? (·.branch == .untouchedDraft) |
    throw "missing untouched draft for paired negative controls"
  let firstWrite := baseline.turns.findIdx (fun turn => !turn.attempts.isEmpty)
  let some firstTurn := baseline.turns[firstWrite]? | throw "missing write for paired negative control"
  let some original := firstTurn.attempts.head? | throw "missing original PTY attempt"
  let zeroAttempt := { original with result := .noIO }
  let extraWrite := baseline.turns.modify firstWrite fun turn =>
    { turn with attempts := turn.attempts ++ [zeroAttempt] }
  let settled := baseline.turns.findIdx fun turn =>
    turn.accounts.any fun account => account.phases.any (·.2 == .committed)
  let earlyDeadline := baseline.turns.modify settled fun turn =>
    { turn with regularDeadline := turn.regularDeadline - 1 }
  let changedEditor := baseline.turns.modify settled fun turn =>
    { turn with editor := turn.editor ++ " " }
  let initialAccount := baseline.turns.findIdx (fun turn => !turn.accounts.isEmpty)
  let collapsedAttemptTime := baseline.turns.modify initialAccount fun turn =>
    { turn with accounts := turn.accounts.map fun account =>
        { account with attemptedAt := account.reservation.reservedAt } }
  let changedAttemptTime := baseline.turns.modify settled fun turn =>
    { turn with accounts := turn.accounts.map fun account => { account with attemptedAt := account.completedAt } }
  for (mutated, reason) in [
      (extraWrite, "literal attempt made no progress"),
      (earlyDeadline, "retry changed the regular deadline or pending accounting"),
      (changedEditor, "untouched final draft or its child bytes changed during accounting"),
      (collapsedAttemptTime, "PTY attempt timestamp must fall between reservation and completion"),
      (changedAttemptTime, "retry changed the original PTY attempt timestamp")] do
    let suite := cases.map fun evidence =>
      if evidence.comparison == baseline.comparison then { baseline with turns := mutated } else evidence
    expectRejection (checkBusyReconciliationSuite suite) reason
  let some submitted := cases.find? (fun trace => trace.role == .member && trace.branch == .submittedIntermediate) |
    throw "missing member submitted-intermediate trace for editor mutations"
  let continuation := submitted.turns.findIdx (fun turn => !turn.pendingBefore &&
    turn.attempts.any (·.kind == .literal) && turn.verifiedSubmitSeq.isSome)
  let some _ := submitted.turns[continuation]? | throw "missing continuation turn for editor mutations"
  let wrongEditors := submitted.turns.map fun turn => { turn with editor := "draft" }
  let unhealthyIssue := submitted.turns.modify continuation fun turn => { turn with healthy := false }
  let invalidatedClearance := submitted.turns.modify (continuation - 2) fun turn => { turn with editor := "draft" }
  for (mutated, reason) in [
      (wrongEditors, "missing verified submit with matching header"),
      (unhealthyIssue, "continuation requires a fresh empty editor through the write boundary"),
      (invalidatedClearance, "continuation requires a fresh empty editor through the write boundary")] do
    let suite := cases.map fun evidence =>
      if evidence.comparison == submitted.comparison then { submitted with turns := mutated } else evidence
    expectRejection (checkBusyReconciliationSuite suite) reason

private abbrev Coverage := DeliveryComparison × List ComparedObservation

private def reconciliation (name : String) : Except String ReconciliationScenario :=
  match name with
  | "coincident_deadlines" => .ok .coincidentDeadlines
  | "first_occupied_inspection" => .ok .firstOccupiedInspection
  | "draft_release" => .ok .draftRelease
  | "empty_queue_release" => .ok .emptyQueueRelease
  | "resize_invalidation" => .ok .resizeInvalidation
  | "observation_invalidation" => .ok .observationInvalidation
  | "earlier_explicit_priority" => .ok .earlierExplicitPriority
  | "frozen_multipart" => .ok .frozenMultipart
  | "live_probes_while_pending" => .ok .liveProbesWhilePending
  | "visible_header_after_manual_enter" => .ok .visibleHeaderAfterManualEnter
  | "permanent_accounting_failure" => .ok .permanentAccountingFailure
  | "owner_mismatch" => .ok .ownerMismatch
  | "reservation_mismatch" => .ok .reservationMismatch
  | "failed_zero_byte_release" => .ok .failedZeroByteRelease
  | "manual_clearance_with_draft_redraw" => .ok .manualClearanceWithDraftRedraw
  | "live_retirement" => .ok .liveRetirement
  | "recovery_retirement" => .ok .recoveryRetirement
  | "later_queued_rows" => .ok .laterQueuedRows
  | _ => .error s!"unknown reconciliation scenario {repr name}"

private def reconciliationField : ComparedObservation → Except String String
  | .turnDeadlines => .ok "turn_deadlines"
  | .editorFrame => .ok "editor_frame"
  | .manualSubmission => .ok "manual_submission"
  | .paneResize => .ok "pane_resize"
  | .observationHealth => .ok "observation_health"
  | .originalBinding => .ok "original_binding"
  | .frozenParts => .ok "frozen_parts"
  | .transactionPhases => .ok "transaction_phases"
  | .retirementTimestamps => .ok "retirement_timestamps"
  | .laterRowIdentity => .ok "later_row_identity"
  | .probeRequestAndReply => .ok "probe_request_and_reply"
  | field => .error s!"unmapped reconciliation observation {repr field}"

private structure Request where
  ordinal : Nat
  kind : String
  detail : Json

private def request (value : Json) : Except String Request := do
  closed value ["ordinal", "kind", "detail"]
  let kind ← atField value "kind" Json.getStr?
  let detail ← value.getObjVal? "detail"
  unless !kind.trimAscii.isEmpty && detail != .null do throw "missing host request detail"
  return ⟨← atField value "ordinal" Json.getNat?, kind, detail⟩

private def attempt (value : Json) : Except String (Nat × BusyWrite) :=
  return (← atField value "ordinal" Json.getNat?, ← write value ["ordinal"])

private def strictlyOrdered (values : List Nat) : Bool :=
  (values.zip values.tail).all fun (first, second) => first < second

private def rowOrder (rows : List Storage.MessageRow) : Bool :=
  rows.all (fun row => row.id > 0 && row.sender > 0 && row.recipient > 0) &&
    (rows.zip rows.tail).all fun (first, second) => first.id < second.id

private def checkRetirement (takeover : Bool) (observed : Json) (before after : List Storage.MessageRow) :
    Except String Unit := do
  closed observed ["reserved_at", "attempted_at", "status_timestamp", "rows_at_retirement"] ["created_at"]
  let rows ← atField observed "rows_at_retirement" (array row)
  let [reserved] := rows.filter (·.previewReservedAt.isSome) |
    throw "expected one reserved row at retirement"
  let reservedAt ← atField observed "reserved_at" Screens.nonblank
  let attemptedAt ← atField observed "attempted_at" (nullable Screens.nonblank)
  let statusAt ← atField observed "status_timestamp" Screens.nonblank
  unless rowOrder rows && reserved.previewReservedAt == some reservedAt do
    throw "retirement reservation differs from the row snapshot"
  unless attemptedAt.isNone == takeover && attemptedAt != some reservedAt do
    throw "live retirement must use a distinct attempt time and takeover must discard it"
  let some reservationTime := Timestamp.parse reservedAt | throw "invalid retirement reservation time"
  if let some attempted := attemptedAt then
    let some attemptTime := Timestamp.parse attempted | throw "invalid retirement attempt time"
    unless reservationTime < attemptTime do throw "attempt time must follow the recorded reservation"
  if let .ok created := observed.getObjVal? "created_at" then
    unless created == .str reserved.createdAt do throw "retired message creation time differs"
  let reservation : Queue.Reservation :=
    ⟨reserved.recipient, reserved.id, reserved.previewTotal, reserved.previewWritten, reservedAt⟩
  let expectedRows ← if before.any (Queue.matchesReservation reservation) then pure before
    else (Queue.reserve before reservation).mapError (·.message)
  unless rows == expectedRows do
    throw "retirement snapshot omits or changes rows beyond the observed reservation"
  (Queue.validate rows reservation).mapError (·.message)
  let attempt := attemptedAt.map fun stamp => (⟨reservation, stamp⟩ : Queue.Attempt)
  let (expected, retiredId) ← (Queue.retire rows reserved.recipient attempt).mapError (·.message)
  unless retiredId == some reserved.id && statusAt == attemptedAt.getD reservedAt &&
      expected.all after.contains do
    throw "retired row or its unchanged neighbors differ from Queue.retire"

private def frameSize (value : Json) : Except String (Nat × Nat) := do
  let rows ← atField value "rows" Json.getNat?
  let cols ← atField value "cols" Json.getNat?
  unless rows > 0 && cols > 0 do throw "editor frame has empty dimensions"
  return (rows, cols)

private def sizePair (value : Json) : Except String (Nat × Nat) := do
  let [rows, cols] ← array Json.getNat? value | throw "expected two dimensions"
  return (rows, cols)

private def checkResize (role : Runner.Role) (observed frames : Json) : Except String Unit := do
  let snapshots ← array frameSize frames
  let first :: rest := snapshots | throw "missing editor frames across resize"
  let (before, after) ← match role with
    | .member => do
      closed observed ["old_cols", "new_cols", "generation"]
      let generation ← atField observed "generation" Json.getNat?
      let sequences ← array (fun frame => atField frame "screen_seq" Json.getNat?) frames
      let old ← atField observed "old_cols" Json.getNat?
      let new ← atField observed "new_cols" Json.getNat?
      let some firstSeq := sequences.head? | throw "missing pre-resize frame sequence"
      unless firstSeq < generation && sequences.any (generation < ·) do
        throw "resize generation does not fall between the observed frames"
      pure ((first.1, old), [(first.1, new)])
    | .director => do
      closed observed ["before", "observed"]
      pure (← atField observed "before" sizePair, ← atField observed "observed" (array sizePair))
  unless first == before && !after.isEmpty && after.all (fun size => size != before && rest.contains size) do
    throw "observed editor dimensions do not reflect the recorded resize"

private def checkLaterRows (role : Runner.Role) (observed : Json)
    (before after : List Storage.MessageRow) : Except String Unit := do
  match role with
  | .member =>
    closed observed ["id", "sender", "recipient", "created_at", "status_timestamp", "text"]
    let id ← atField observed "id" Json.getInt?
    let sender ← atField observed "sender" Json.getInt?
    let recipient ← atField observed "recipient" Json.getInt?
    let created ← atField observed "created_at" Json.getStr?
    let stamp ← atField observed "status_timestamp" Json.getStr?
    let text ← atField observed "text" Json.getStr?
    unless before.all (·.id < id) && after.contains ⟨id, sender, recipient, created, "sent", stamp, text, 0, 0, none⟩ &&
        before.any (fun row => row.recipient == recipient && row.status == "queued" &&
          after.any (fun next => next.id == row.id && next.status == "sent")) do
      throw "later queued delivery differs from its observed row or preceding head"
  | .director =>
    closed observed ["second", "third", "original_second", "original_third"]
    let second ← atField observed "second" Json.getInt?
    let third ← atField observed "third" Json.getInt?
    let originalSecond ← atField observed "original_second" Json.getInt?
    let originalThird ← atField observed "original_third" Json.getInt?
    let sent := fun id => after.any (fun row => row.id == id && row.status == "sent")
    unless second == originalSecond && third == originalThird && second < third &&
        before.any (fun row => row.id == second && row.status == "queued") &&
        before.all (·.id < third) && sent second && sent third do
      throw "later Director deliveries differ from the queued row identities"

private def nondecreasing (values : List Nat) : Bool :=
  (values.zip values.tail).all fun (first, second) => first ≤ second

private def frameList (value : Json) : Except String (List Json) := do
  match value.getArr? with
  | .ok values =>
    if values.isEmpty then throw "missing editor frames" else pure values.toList
  | .error _ =>
    if let .ok redraw := value.getObjVal? "redraw" then
      closed value ["redraw", "turns"]
      let turns ← atField value "turns" (array fun turn => turn.getObjVal? "after")
      unless turns.contains redraw do throw "redraw frame is absent from the observed turns"
      pure turns
    else pure [value]

private def verifiedSubmit (value : Json) : Except String (Nat × Nat) := do
  let [generation, watermark] ← array Json.getNat? value | throw "expected submission generation and watermark"
  unless generation > 0 && watermark > 0 do throw "invalid verified submission watermark"
  return (generation, watermark)

private def checkFrame (role : Runner.Role) (value : Json) : Except String Nat := do
  let (rows, cols) ← frameSize value
  let sequence ← atField value "screen_seq" Json.getNat?
  match role with
  | .member =>
    closed value ["screen_seq", "rows", "cols", "painted_cols", "text", "cursor"]
    let (cursorRow, cursorCol) ← atField value "cursor" sizePair
    let painted ← atField value "painted_cols" Json.getNat?
    let _ ← atField value "text" Json.getStr?
    unless cursorRow ≤ rows && cursorCol ≤ cols && painted > 0 do
      throw "editor cursor or painted width differs from the recorded frame"
  | .director =>
    closed value ["now", "inbox_due_in_ms", "draft_due_in_ms", "screen_seq", "rows", "cols",
      "editor", "screen_current", "verified_submit", "delivery_state", "reason", "message_id",
      "binding", "child_bytes"]
    let now ← atField value "now" Json.getStr?
    let draft ← atField value "draft_due_in_ms" (nullable Json.getNat?)
    let _ ← atField value "inbox_due_in_ms" Json.getNat?
    let _ ← atField value "editor" Json.getStr?
    let _ ← atField value "screen_current" Json.getBool?
    let _ ← atField value "child_bytes" Json.getNat?
    let _ ← atField value "delivery_state" (allowed ["ready", "held", "unavailable"])
    let _ ← atField value "reason" Screens.nonblank
    let _ ← atField value "message_id" (nullable Json.getNat?)
    let submitted ← atField value "verified_submit" (nullable verifiedSubmit)
    unless (Timestamp.parse now).isSome && draft.all (· ≤ 50) && submitted.all (·.2 ≤ sequence) do
      throw "Director frame clock, draft deadline or submission watermark differs"
  return sequence

private def checkFrames (role : Runner.Role) (value : Json) : Except String Unit := do
  let frames ← frameList value
  let sequences ← frames.mapM (checkFrame role)
  unless nondecreasing sequences do throw "editor frames are out of sequence"

private structure DirectorTurn where
  before : Json
  after : Json

private def directorTurn (value : Json) : Except String DirectorTurn := do
  closed value ["before", "after", "error"]
  let before ← value.getObjVal? "before"
  let after ← value.getObjVal? "after"
  let beforeSeq ← checkFrame .director before
  let afterSeq ← checkFrame .director after
  let bytesBefore ← atField before "child_bytes" Json.getNat?
  let bytesAfter ← atField after "child_bytes" Json.getNat?
  let _ ← atField value "error" (nullable Screens.nonblank)
  unless beforeSeq ≤ afterSeq && bytesBefore ≤ bytesAfter do
    throw "Director turn rewound screen or child bytes"
  return ⟨before, after⟩

private def checkManualSubmission (role : Runner.Role) (scenario : ReconciliationScenario)
    (observed frames : Json) (writes : List BusyWrite) (child : List UInt8) : Except String Unit := do
  let enters := writes.filter (fun write => write.kind == .human && write.bytes == [13] &&
    write.result == .accepted 1)
  unless enters.length == 1 do throw "manual submission requires exactly one accepted human Enter"
  let snapshots ← frameList frames
  let frameText := fun (frame : Json) => atField frame (if role == .member then "text" else "editor") Json.getStr?
  match role with
  | .member =>
    let watermark ← if let .ok submitted := observed.getObjVal? "verified_submit" then do
      closed observed ["verified_submit", "submitted_bytes_hex"]
      let literal ← atField observed "submitted_bytes_hex" bytes
      unless literal.getLast? == some 13 && child.take literal.length == literal do
        throw "submitted draft bytes differ from the accepted child prefix through Enter"
      pure (← verifiedSubmit submitted).2
    else do
      closed observed ["generation", "watermark"]
      let generation ← atField observed "generation" Json.getNat?
      let watermark ← atField observed "watermark" Json.getNat?
      unless generation > 0 && watermark > 0 do throw "invalid manual submission watermark"
      pure watermark
    let newer ← snapshots.filterM fun frame => do
      return watermark < (← atField frame "screen_seq" Json.getNat?)
    let contents ← newer.mapM frameText
    let expected := if scenario == .visibleHeaderAfterManualEnter then "[cafleet #" else "draft"
    unless contents.any (fun text => (text.splitOn expected).length > 1) do
      throw "member editor lacks a newer frame with the visible header or redrawn draft"
  | .director =>
    let turns ← array directorTurn observed
    let mut watermark := none
    for turn in turns do
      let before ← atField turn.before "verified_submit" (nullable verifiedSubmit)
      let after ← atField turn.after "verified_submit" (nullable verifiedSubmit)
      if let (none, some (_, submittedAt)) := (before, after) then
        let sequence ← atField turn.before "screen_seq" Json.getNat?
        let oldBytes ← atField turn.before "child_bytes" Json.getNat?
        let newBytes ← atField turn.after "child_bytes" Json.getNat?
        let reason ← atField turn.after "reason" Json.getStr?
        unless watermark.isNone && submittedAt == sequence && newBytes == oldBytes + 1 &&
            reason == "accounting_pending" do
          throw "Director manual Enter differs from its pending-account submission watermark"
        watermark := some submittedAt
    let some submittedAt := watermark | throw "Director turns omit the verified submission transition"
    let newer ← snapshots.filterM fun frame => do
      return submittedAt < (← atField frame "screen_seq" Json.getNat?)
    let contents ← newer.mapM frameText
    let expected := if scenario == .visibleHeaderAfterManualEnter then "[cafleet #" else "draft"
    unless contents.any (fun text => (text.splitOn expected).length > 1) do
      throw "Director editor lacks a newer frame with the visible header or redrawn draft"

private def deadlines (value : Json) : Except String (Nat × Option Nat) := do
  let [inbox, draft] ← array pure value | throw "expected inbox and draft deadlines"
  return (← inbox.getNat?, ← nullable Json.getNat? draft)

private def deadlineSample (value : Json) : Except String (Nat × (Nat × Option Nat)) := do
  closed value ["monotonic_ms", "deadline_ms"]
  return (← atField value "monotonic_ms" Json.getNat?, ← atField value "deadline_ms" deadlines)

private def checkMemberDeadlines (scenario : ReconciliationScenario) (observed : Json) : Except String Unit := do
  match scenario with
  | .coincidentDeadlines =>
    closed observed ["deadline_ms", "evaluation_ms"]
    let evaluation ← atField observed "evaluation_ms" Json.getNat?
    let deadline ← atField observed "deadline_ms" deadlines
    unless deadline == (evaluation, some evaluation) do
      throw "member evaluation did not coincide with both deadlines"
  | .draftRelease =>
    closed observed ["before_ms", "after_ms", "released_ms"]
    let old ← atField observed "before_ms" deadlines
    let new ← atField observed "after_ms" deadlines
    let released ← atField observed "released_ms" Json.getNat?
    unless old.2.any (· < old.1) && old.1 < released && released < new.1 && new.2.isNone do
      throw "member draft release did not clear its expedited wake"
  | .earlierExplicitPriority =>
    closed observed ["release_ms", "preview_wakes_ms", "final_ms"]
    let released ← atField observed "release_ms" Json.getNat?
    let wake ← atField observed "preview_wakes_ms" deadlines
    let completed ← atField observed "final_ms" Json.getNat?
    unless released < wake.1 && wake.1 < completed && wake.2.isNone do
      throw "explicit release did not precede the member preview wake"
  | .firstOccupiedInspection | .emptyQueueRelease =>
    let samples ← array deadlineSample observed
    let first :: occupied :: tail := samples | throw "missing member queue inspection deadlines"
    unless strictlyOrdered (samples.map Prod.fst) && first.2.1 ≤ first.1 && first.2.2.isNone &&
        occupied.2.1 > occupied.1 && occupied.2.2 == some occupied.1 &&
        tail.all (fun (now, wake) => wake.1 == occupied.2.1 && wake.2.all (· == now)) do
      throw "member draft inspection advanced or displaced the regular inbox deadline"
    if scenario == .emptyQueueRelease then
      unless tail.any (fun (now, wake) => now < wake.1 && wake.2.isNone) do
        throw "released empty draft retained an early inspection deadline"
  | _ => throw "unexpected member deadline scenario"

private def checkDirectorDeadlines (scenario : ReconciliationScenario) (observed : Json)
    (requests : List Request) (rows : List Storage.MessageRow) : Except String Unit := do
  let turns ← if scenario == .coincidentDeadlines then do
    closed observed ["entry_to_return_ms", "turns"]
    let elapsed ← atField observed "entry_to_return_ms" Json.getNat?
    let turns ← atField observed "turns" (array directorTurn)
    let [turn] := turns | throw "expected one Director turn before the coincident deadline"
    let wake ← atField turn.after "inbox_due_in_ms" Json.getNat?
    let draft ← atField turn.after "draft_due_in_ms" (nullable Json.getNat?)
    let reason ← atField turn.after "reason" Json.getStr?
    let [returned] := (requests.filter (·.kind == "director_turn")).filterMap fun request =>
      (request.detail.getObjVal? "after").toOption | throw "missing coincident Director turn result"
    let remaining ← atField returned "inbox_due_in_ms" Json.getNat?
    let childBefore ← atField turn.after "child_bytes" Json.getNat?
    let childAfter ← atField returned "child_bytes" Json.getNat?
    let pendingId ← atField turn.after "message_id" Json.getInt?
    let completed ← atField turn.after "now" Json.getStr?
    unless elapsed > 0 && remaining < wake && draft == some 0 && reason == "accounting_pending" &&
        childBefore == childAfter && rows.any (fun row => row.id == pendingId && row.status == "sent" &&
          row.statusTimestamp == completed && row.previewReservedAt.isNone) do
      throw "coincident Director turn changed child bytes or lost the original accounting timestamp"
    pure turns
  else array directorTurn observed
  let mut occupied := false
  let mut released := false
  let mut explicitWon := false
  for turn in turns do
    let before ← atField turn.before "inbox_due_in_ms" Json.getNat?
    let after ← atField turn.after "inbox_due_in_ms" Json.getNat?
    let draft ← atField turn.after "draft_due_in_ms" (nullable Json.getNat?)
    let reason ← atField turn.after "reason" Json.getStr?
    let oldBytes ← atField turn.before "child_bytes" Json.getNat?
    let newBytes ← atField turn.after "child_bytes" Json.getNat?
    if before > 0 && before == after then
      occupied := occupied || (draft.isSome && reason == "draining" && newBytes == oldBytes)
      released := released || (draft.isNone && reason == "ready" && newBytes == oldBytes)
    explicitWon := explicitWon || (reason == "composer_busy" && draft.isNone && newBytes == oldBytes + 1)
  match scenario with
  | .firstOccupiedInspection => unless occupied do throw "Director has no pre-inbox occupied inspection"
  | .draftRelease | .emptyQueueRelease =>
    unless released do throw "Director release did not clear the draft wake before the regular deadline"
  | .earlierExplicitPriority => unless explicitWon do throw "Director preview preceded explicit input"
  | .coincidentDeadlines => pure ()
  | _ => throw "unexpected Director deadline scenario"

private def checkFrozenParts (role : Runner.Role) (observed : Json) (accepted : List UInt8) :
    Except String Unit := do
  let text ← Wire.decodeUtf8 ⟨accepted.toArray⟩
  match role with
  | .member =>
    closed observed ["parts", "reserved_total", "written_early"]
    let parts ← atField observed "parts" (array Screens.nonblank)
    let total ← atField observed "reserved_total" Json.getNat?
    let early ← atField observed "written_early" Json.getNat?
    unless total == parts.length && total > 1 && early == 1 do
      throw "frozen member preview differs from the reserved multipart plan"
    let mut remaining := text
    for (part, index) in parts.zipIdx do
      unless part.endsWith s!"[{index + 1}/{total}]" do throw "frozen part suffix differs"
      let _ :: suffix := remaining.splitOn part | throw "expected frozen part in accepted child bytes"
      unless !suffix.isEmpty do throw "frozen part absent or out of order in child bytes"
      remaining := String.intercalate part suffix
  | .director =>
    closed observed ["first", "next", "accepted_next"]
    let first ← atField observed "first" Screens.nonblank
    let next ← atField observed "next" fun value => do
      Wire.decodeUtf8 ⟨(← bytes value).toArray⟩
    let continuation ← atField observed "accepted_next" Screens.nonblank
    let pasteStart := "\x1b[200~"
    let pasteEnd := "\x1b[201~"
    unless first != next && continuation == pasteStart ++ next ++ pasteEnd do
      throw "Director continuation differs from the frozen next part"
    let _ :: rest := text.splitOn (pasteStart ++ first ++ pasteEnd) | throw "missing Director first part"
    unless rest.any (fun chunk => (chunk.splitOn continuation).length > 1) do
      throw "frozen Director parts are absent or out of order in child bytes"

private def checkPendingProbe (role : Runner.Role) (probe health : Json) (requests : List Request)
    (attemptOrdinals : List Nat) (rows : List Storage.MessageRow) : Except String Unit := do
  let extra := if role == .member then ["request_hex", "reply_hex"] else []
  closed probe (["request", "reply"] ++ extra)
  let request ← probe.getObjVal? "request"
  let reply ← probe.getObjVal? "reply"
  let operation := if role == .member then "health" else "message_delivery_status"
  let [call] := requests.filter (·.kind == operation) | throw "expected one ordered live status request"
  unless call.detail == request && !attemptOrdinals.isEmpty && attemptOrdinals.all (· < call.ordinal) do
    throw "live status request differs from the recorded exchange or preceded the pending write"
  let (recipient, messageId) ← match role with
    | .member => do
      let frame := fun value => do pure (⟨(← bytes value).toArray⟩ : ByteArray)
      let sentFrame ← atField probe "request_hex" frame
      let replyFrame ← atField probe "reply_hex" frame
      let sent ← ControlFrame.decodeRequest sentFrame
      unless sent.kind == "health" do throw "expected member health probe"
      let .result decoded ← ControlFrame.decodeReply sent replyFrame |
        throw "expected member health response"
      let sentProjection ← Wire.parse (← Wire.encode (.obj sent.fields))
      let (replyBody, _) ← ControlFrame.splitFrame replyFrame
      let replyProjection ← Wire.decodeUtf8 replyBody >>= Wire.parse
      let result ← Wire.parse (← Wire.encode decoded)
      let observation ← result.getObjVal? "observation"
      let delivery ← result.getObjVal? "message_delivery"
      let _ ← atField delivery "state" (allowed ["accounting_pending"])
      unless request == sentProjection && reply == replyProjection && observation == health do
        throw "member pending health request, reply or observation differs"
      let id ← atField delivery "message_id" Json.getInt?
      pure (Int.ofNat sent.identity.memberId, id)
    | .director => do
      closed request ["op", "identity"]
      let _ ← checkFrame .director health
      let _ ← atField request "op" (allowed ["message_delivery_status"])
      let identity ← atField request "identity" DeliveryExternal.decodeDirectorIdentity
      let delivery ← DirectorStatus.decodeReply identity (← Wire.parseOrdered reply.compress)
      let some id := delivery.message | throw "held Director delivery has no message ID"
      unless delivery.state == .held && delivery.reason == "accounting_pending" &&
          (← health.getObjVal? "message_id") == (← reply.getObjVal? "message_id") &&
          (← health.getObjVal? "reason") == (← reply.getObjVal? "reason") do
        throw "Director live probe and local delivery observation disagree"
      pure (identity.director, id)
  unless rows.any (fun row => row.recipient == recipient && row.id == messageId && row.status == "queued" &&
      row.previewTotal > 0 && row.previewReservedAt.isSome) do
    throw "live pending probe does not identify the queued reserved row"

private def checkObservationInvalidation (role : Runner.Role) (health frames : Json) : Except String Unit := do
  match role with
  | .member =>
    closed health ["visibility", "eligibility", "retained_draft", "gap_count"]
    let _ ← atField health "visibility" (allowed ["NotVisible"])
    let _ ← atField health "eligibility" (allowed ["Hold(Unknown)"])
    let retained ← atField health "retained_draft" Json.getBool?
    let _ ← atField health "gap_count" Json.getNat?
    unless !retained do throw "unknown member observation retained the old draft"
  | .director =>
    let observed ← array Json.getBool? health
    let frames ← frameList frames
    let frameHealth ← frames.mapM (fun frame => atField frame "screen_current" Json.getBool?)
    let reasons ← frames.mapM (fun frame => atField frame "reason" Json.getStr?)
    unless observed == frameHealth && reasons.contains "composer_busy" do
      throw "Director observation health differs from the captured composer frames"

private def reservationProgress (value : Json) : Except String (Int × Int × String) := do
  let [total, written, stamp] ← array pure value | throw "expected reservation total, written and timestamp"
  let total ← total.getInt?
  let written ← written.getInt?
  let stamp ← Screens.nonblank stamp
  unless total > 0 && 0 ≤ written && written < total && (Timestamp.parse stamp).isSome do
    throw "invalid observed reservation progress"
  return (total, written, stamp)

private def progressOf (row : Storage.MessageRow) : Option (Int × Int × String) :=
  row.previewReservedAt.map fun stamp => (row.previewTotal, row.previewWritten, stamp)

private def positiveField (record : Json) (field : String) : Except String Int := do
  let id ← atField record field Json.getInt?
  unless id > 0 do throw s!"{field}: expected a positive identity"
  return id

private def checkOriginalBinding (role : Runner.Role) (scenario : ReconciliationScenario) (binding : Json)
    (after : List Storage.MessageRow) : Except String Unit := do
  match role with
  | .member =>
    let _ ← positiveField binding "run_id"
    if scenario == .reservationMismatch then
      closed binding ["run_id", "owner_epoch", "message_id", "retained", "attempted_against"]
      let _ ← positiveField binding "owner_epoch"
      let id ← positiveField binding "message_id"
      let retained ← atField binding "retained" reservationProgress
      let changed ← atField binding "attempted_against" reservationProgress
      unless retained != changed && after.any (fun row => row.id == id && progressOf row == some changed) do
        throw "member reservation mismatch did not preserve the changed reservation"
    else
      closed binding ["run_id", "owner_before", "owner_after", "owner_pid", "database"] ["message_id"]
      let old ← positiveField binding "owner_before"
      let new ← positiveField binding "owner_after"
      let _ ← positiveField binding "owner_pid"
      let db ← binding.getObjVal? "database"
      closed db ["canonical_path", "instance_id", "device", "inode"]
      let path ← atField db "canonical_path" Json.getStr?
      let _ ← atField db "instance_id" Screens.nonblank
      let _ ← atField db "device" Json.getNat?
      let _ ← atField db "inode" Json.getNat?
      unless path.startsWith "/" && (old == new) == (scenario == .liveRetirement) do
        throw "member original database or ownership transition differs"
      if scenario == .recoveryRetirement then
        let id ← positiveField binding "message_id"
        unless after.any (fun row => row.id == id && row.status == "uncertain") do
          throw "member recovered message identity differs from the retired row"
  | .director =>
    closed binding ["fleet_id", "director_id", "pane"] ["fenced"]
    let _ ← positiveField binding "fleet_id"
    let id ← positiveField binding "director_id"
    let _ ← atField binding "pane" Screens.nonblank
    unless after.any (·.recipient == id) do throw "Director original binding has no corresponding rows"
    if scenario == .ownerMismatch then
      unless ← atField binding "fenced" Json.getBool? do
        throw "Director owner mismatch did not fence delivery"

private def checkTransactions (role : Runner.Role) (scenario : ReconciliationScenario) (observed : Json)
    (requests : List Request) (attempts : List (Nat × BusyWrite)) (rows : List Storage.MessageRow) :
    Except String Unit := do
  let phases ← match role with
    | .member => array pure observed
    | .director => do
      let retained ← if scenario == .ownerMismatch then do
        closed observed ["reserved_before", "retained_after", "autocommit", "sql"]
        let prior ← atField observed "reserved_before" reservationProgress
        let retained ← atField observed "retained_after" reservationProgress
        unless prior == retained do throw "Director owner mismatch changed the reservation"
        pure retained
      else do
        closed observed ["retained", "autocommit", "turns", "sql"]
        let turns ← atField observed "turns" (array directorTurn)
        let some last := turns.getLast? | throw "missing Director turn after accounting failure"
        let _ ← atField last.after "reason" (allowed ["fenced"])
        atField observed "retained" reservationProgress
      unless (← atField observed "autocommit" Json.getBool?) &&
          rows.any (fun row => row.status == "queued" && progressOf row == some retained) do
        throw "Director rollback did not leave autocommit and the retained reservation"
      atField observed "sql" (array pure)
  let mut ordinal := []
  let mut kinds := []
  for phase in phases do
    let kind ← atField phase "kind" (allowed ["begin", "commit_attempt", "message_update_attempt",
      "message_updated", "rollback_attempt", "rollback_observed"])
    ordinal := (← atField phase "ordinal" Json.getNat?) :: ordinal
    kinds := kind :: kinds
    unless requests.any (fun request => request.kind == kind && request.detail == phase) do
      throw "transaction phase differs from the recorded host request"
  let orderedKinds := kinds.reverse
  unless strictlyOrdered ordinal.reverse && orderedKinds.contains "begin" && orderedKinds.contains "message_updated" &&
      (orderedKinds.zip orderedKinds.tail).any (· == ("rollback_attempt", "rollback_observed")) &&
      rows.any (fun row => row.status == "queued" && row.previewTotal == 1 && row.previewWritten == 0 &&
        row.previewReservedAt.isSome) do
    throw "failed transaction did not observe rollback and an unadvanced queued reservation"
  let literals := attempts.filter (fun (_, write) => write.kind == .literal)
  let some first := literals.head? | throw "missing literal attempt at the transaction boundary"
  if scenario == .failedZeroByteRelease then
    unless first.2.result == .noIO do throw "zero-byte release attempt reported accepted bytes"
  else
    unless literals.all (fun (_, write) => match write.result with
        | .accepted count => count > 0
        | _ => false) do
      throw "accounting-failure witness omitted its accepted literal prefix"

private def checkRequests (role : Runner.Role) (requests : List Request) : Except String Unit := do
  let mut observations := []
  for request in requests do
    let detail := request.detail
    match request.kind with
    | "director_turn" =>
      unless role == .director do throw "member trace contains a Director turn"
      let fields ← Screens.objectFields detail
      let [(boundary, frame)] := fields | throw "expected a single Director turn boundary"
      unless ["before", "after"].contains boundary do throw "unknown Director turn boundary"
      discard (checkFrame .director frame)
    | "health" | "message_delivery_status" =>
      unless (request.kind == "health") == (role == .member) do throw "probe belongs to a different runner role"
    | kind =>
      let common := ["kind", "ordinal", "monotonic_ms"]
      match kind with
      | "begin" | "commit_attempt" | "message_update_attempt" | "rollback_attempt" =>
        closed detail (common ++ ["sql"])
        let sql ← atField detail "sql" Screens.nonblank
        let expected := if kind == "begin" then "BEGIN " else if kind == "commit_attempt" then "COMMIT"
          else if kind == "rollback_attempt" then "ROLLBACK" else "UPDATE messages"
        unless sql.startsWith expected do throw "SQLite statement differs from its recorded request kind"
      | "message_updated" =>
        closed detail (common ++ ["id", "updated_rows"])
        let _ ← positiveField detail "id"
        discard (atField detail "updated_rows" Json.getNat?)
      | "reader_locked" =>
        closed detail (common ++ ["wall_at"])
        let stamp ← atField detail "wall_at" Screens.nonblank
        unless (Timestamp.parse stamp).isSome do throw "invalid reader lock wall timestamp"
      | "turn" | "reader_unlocked" | "rollback_observed" | "rollback_autocommit" =>
        closed detail common
      | _ => throw s!"unexpected host request kind {repr kind}"
      let label ← atField detail "kind" Json.getStr?
      let ordinal ← atField detail "ordinal" Json.getNat?
      let time ← atField detail "monotonic_ms" Json.getNat?
      unless label == kind do throw "recorded host request kind differs from its detail"
      observations := (ordinal, time) :: observations
  let ordered := observations.reverse
  let kinds := requests.map (·.kind)
  unless ["begin", "message_updated", "commit_attempt"].all kinds.contains &&
      strictlyOrdered (ordered.map Prod.fst) && nondecreasing (ordered.map Prod.snd) do
    throw "SQLite and runner requests are out of occurrence order"

private def checkNonbusyWrites (scenario : ReconciliationScenario) (writes : List BusyWrite) :
    Except String Unit := do
  let mut remaining := []
  let mut failedRelease := false
  for (write, index) in writes.zipIdx do
    match write.kind, write.result with
    | .literal, .accepted count =>
      unless count > 0 && (remaining.isEmpty || remaining == write.bytes) do
        throw "nonbusy literal did not write the next outstanding byte prefix"
      remaining := write.bytes.drop count
    | .literal, .noIO =>
      unless scenario == .failedZeroByteRelease && index == 0 do
        throw "unexpected zero-I/O nonbusy PTY attempt"
      failedRelease := true
    | .human, .accepted 1 | .submit, .accepted 1 =>
      unless remaining.isEmpty && write.bytes == [13] do
        throw "nonbusy Enter differs from its verified boundary"
    | _, _ => throw "unexpected nonbusy PTY attempt outcome"
  unless remaining.isEmpty && failedRelease == (scenario == .failedZeroByteRelease) do
    throw "nonbusy write trace omitted a literal suffix or the failed release"

private def expectedDeliveryStates (role : Runner.Role) (scenario : ReconciliationScenario) :
    Except String (List Storage.Status × Nat × Nat) :=
  match scenario with
  | .coincidentDeadlines => .ok (if role == .member then [.sent] else [.sent, .queued], 0, 0)
  | .firstOccupiedInspection | .draftRelease | .emptyQueueRelease | .laterQueuedRows =>
    .ok (if role == .member then [.sent, .sent] else [.sent, .sent, .sent], 0, 0)
  | .resizeInvalidation =>
    .ok (if role == .member then [.sent, .sent] else [.sent, .queued], 0, 0)
  | .observationInvalidation =>
    .ok (if role == .member then [.sent, .queued] else [.sent], 0, 0)
  | .earlierExplicitPriority =>
    .ok (if role == .member then [.sent, .sent] else [.sent], 0, 0)
  | .frozenMultipart | .manualClearanceWithDraftRedraw =>
    .ok (if role == .member then ([.sent, .sent], 0, 0) else ([.queued], 10, 2))
  | .visibleHeaderAfterManualEnter =>
    .ok (if role == .member then ([.queued], 3, 2) else ([.sent, .sent], 0, 0))
  | .liveProbesWhilePending => .ok (if role == .member then [.queued] else [.queued, .queued], 1, 0)
  | .permanentAccountingFailure | .ownerMismatch | .reservationMismatch | .failedZeroByteRelease =>
    .ok ([.queued, .queued], 1, 0)
  | .liveRetirement | .recoveryRetirement | .busyCommit _ => .error "expected a non-retirement delivery witness"

private def messageHeader (row : Storage.MessageRow) : String :=
  s!"[cafleet #{row.id} from #{row.sender}]"

private def checkDeliveryRows (role : Runner.Role) (scenario : ReconciliationScenario)
    (writes : List BusyWrite) (child : List UInt8) (before after : List Storage.MessageRow) : Except String Unit := do
  let some first := writes.find? (·.kind == .literal) | throw "missing first notification literal"
  let literal ← Wire.decodeUtf8 ⟨first.bytes.toArray⟩
  let literal := (literal.dropPrefix "\x1b[200~").toString
  let [head] := before.filter (fun row => literal.startsWith (messageHeader row ++ " ")) |
    throw "initial notification does not identify a stored message"
  unless Messaging.sqlHead head.recipient before == some head do
    throw "initial notification differs from the queued head"
  let (states, total, written) ← expectedDeliveryStates role scenario
  let target := after.filter (·.recipient == head.recipient)
  let some finalHead := target.find? (·.id == head.id) | throw "missing delivery head in final rows"
  unless target.map (·.status) == states.map Storage.Status.asText && finalHead.previewTotal == Int.ofNat total &&
      finalHead.previewWritten == Int.ofNat written &&
      (target.filter (·.id != head.id)).all (·.previewTotal == 0) do
    throw "durable rows differ from the scenario's delivery and reservation outcomes"
  let text ← Wire.decodeUtf8 ⟨child.toArray⟩
  unless (target.filter (·.status == "sent")).all (fun row => (text.splitOn (messageHeader row)).length > 1) &&
      (before.filter (·.recipient != head.recipient)).all after.contains do
    throw "sent rows omit their delivered bytes or unrelated recipients changed"

private def nonbusy (filename : String) (value : Json) : Except String Coverage := do
  closed value ["id", "role", "scenario", "requests", "pty_attempts", "child_bytes_hex",
    "rows_before", "rows_after", "observations"]
  let roleName ← atField value "role" (allowed ["member", "director"])
  let scenarioName ← atField value "scenario" Json.getStr?
  let role : Runner.Role := if roleName == "member" then .member else .director
  let scenario ← reconciliation scenarioName
  let comparison : DeliveryComparison := .reconciliation role scenario
  let id ← atField value "id" Json.getStr?
  unless id == s!"{roleName}_{scenarioName}" && filename == id ++ ".jsonl" do
    throw "reconciliation evidence ID, filename, role or scenario differs"
  let hostRequests ← atField value "requests" (array request)
  let requests := hostRequests.map (·.ordinal)
  let attempts ← atField value "pty_attempts" (array attempt)
  let attemptOrdinals := attempts.map Prod.fst
  let chronology := requests ++ attemptOrdinals
  unless strictlyOrdered requests && strictlyOrdered attemptOrdinals &&
      chronology.length == chronology.eraseDups.length &&
      chronology.all (· < chronology.length) do
    throw "host requests and PTY attempts are missing, duplicated or out of order"
  checkRequests role hostRequests
  let child ← atField value "child_bytes_hex" bytes
  let accepted := attempts.flatMap fun (_, attempt) =>
    match attempt.result with
    | .accepted count => attempt.bytes.take count
    | _ => []
  unless accepted == child do throw "child bytes differ from actual PTY attempts"
  let writes := attempts.map Prod.snd
  checkNonbusyWrites scenario writes
  let before ← atField value "rows_before" (array row)
  let after ← atField value "rows_after" (array row)
  unless rowOrder before && rowOrder after && before.all (fun prior =>
    after.any fun current => prior.id == current.id && prior.sender == current.sender &&
      prior.recipient == current.recipient && prior.createdAt == current.createdAt &&
      prior.text == current.text) do
    throw "durable rows omit, reorder or change an existing message identity"
  unless [.liveRetirement, .recoveryRetirement].contains scenario do
    checkDeliveryRows role scenario writes child before after
  let extra := comparison.observables.filter fun field =>
    ![ComparedObservation.orderedRequests, .acceptedChildBytes, .durableRows].contains field
  let fields ← extra.mapM reconciliationField
  let observed ← value.getObjVal? "observations"
  closed observed fields
  if let .ok frames := observed.getObjVal? "editor_frame" then
    checkFrames role frames
  if let .ok submitted := observed.getObjVal? "manual_submission" then
    checkManualSubmission role scenario submitted (← observed.getObjVal? "editor_frame") (attempts.map Prod.snd) child
  if let .ok deadlines := observed.getObjVal? "turn_deadlines" then
    match role with
    | .member => checkMemberDeadlines scenario deadlines
    | .director => checkDirectorDeadlines scenario deadlines hostRequests after
  if let .ok binding := observed.getObjVal? "original_binding" then
    checkOriginalBinding role scenario binding after
  if let .ok phases := observed.getObjVal? "transaction_phases" then
    checkTransactions role scenario phases hostRequests attempts after
  match scenario with
  | .liveRetirement | .recoveryRetirement =>
    checkRetirement (scenario == .recoveryRetirement) (← observed.getObjVal? "retirement_timestamps") before after
  | .resizeInvalidation =>
    checkResize role (← observed.getObjVal? "pane_resize") (← observed.getObjVal? "editor_frame")
  | .laterQueuedRows => checkLaterRows role (← observed.getObjVal? "later_row_identity") before after
  | .frozenMultipart => checkFrozenParts role (← observed.getObjVal? "frozen_parts") child
  | .liveProbesWhilePending =>
    checkPendingProbe role (← observed.getObjVal? "probe_request_and_reply")
      (← observed.getObjVal? "observation_health") hostRequests attemptOrdinals after
  | .observationInvalidation =>
    checkObservationInvalidation role (← observed.getObjVal? "observation_health") (← observed.getObjVal? "editor_frame")
  | _ => pure ()
  return (comparison, comparison.observables)

private def load (directory : System.FilePath) (parse : String → Json → Except String α) :
    IO (List α) := do
  let mut cases := []
  for entry in ← System.FilePath.readDir directory do
    let contents ← IO.FS.readFile entry.path
    match decode entry.fileName contents parse with
    | .ok evidence => cases := evidence :: cases
    | .error reason => throw <| IO.userError s!"{entry.fileName}: {reason}"
  return cases

private def nonbusyWithControls (filename : String) (value : Json) : Except String Coverage := do
  let coverage ← nonbusy filename value
  if coverage.1 == .reconciliation .member .draftRelease then
    let requests ← atField value "requests" Json.getArr?
    let attempts ← atField value "pty_attempts" Json.getArr?
    let extra := Json.mkObj [("target", .str "submit"), ("bytes_hex", .str "0d"),
      ("accepted", Lean.toJson (0 : Nat)), ("result", .str "no_io"),
      ("ordinal", Lean.toJson (requests.size + attempts.size))]
    let extraAttempt := value.setObjVal! "pty_attempts" (.arr (attempts.push extra))
    expectRejection (nonbusy filename extraAttempt) "unexpected nonbusy PTY attempt outcome"
    let before ← atField value "rows_before" Json.getArr?
    let after ← atField value "rows_after" Json.getArr?
    let reverted ← after.mapM fun row => do
      if (← row.getObjVal? "status") == .str "sent" then
        let id ← row.getObjVal? "id"
        let some prior := before.find? (fun original => (original.getObjVal? "id").toOption == some id) |
          throw "missing original queued row for mutation"
        pure prior
      else pure row
    let revertedRows := value.setObjVal! "rows_after" (.arr reverted)
    expectRejection (nonbusy filename revertedRows) "durable rows differ from the scenario's delivery and reservation outcomes"
  return coverage

private def checked (result : Except String α) : IO α :=
  match result with
  | .ok value => pure value
  | .error reason => throw <| IO.userError reason

private def loadBusy (directory : System.FilePath) : IO (List Coverage) := do
  let cases ← load directory trace
  checked (checkBusyReconciliationSuite cases >>= fun () => checkMutations cases)
  return cases.map fun evidence => (evidence.comparison, evidence.comparison.observables)

def main (args : List String) : IO Unit := do
  let busy :: reconciliationDir :: diagnosticDir :: external := args |
    throw <| IO.userError "expected busy, reconciliation and diagnostic evidence directories"
  let available ← loadBusy busy
  let reconciliation ← load reconciliationDir nonbusyWithControls
  let diagnostic ← DeliveryDiagnostics.loadLocal diagnosticDir
  let localCases := available ++ reconciliation ++ diagnostic
  match external with
  | [] =>
    checked (checkLocalDeliveryComparisons localCases)
    IO.println s!"Checked {localCases.length} local delivery comparisons"
  | [records, expected] =>
    let all := localCases ++ (← DeliveryExternal.load records expected)
    checked (checkRequiredDeliveryComparisons all)
    IO.println s!"Checked all {all.length} required delivery comparisons"
  | _ => throw <| IO.userError "provide both the external trace and expected identity files"
