import Spec.Runner
import Spec.Runner.QueueLemmas

namespace Runner

def messageTarget (key : RecipientKey) (id : Int) (part : Nat) : WriteTarget → Bool
  | .message actual => actual == ⟨key, id, part⟩
  | _ => false

private def attemptIdentity (record : WriteRecord) : Nat × Nat :=
  (record.requestId.invocation, record.request.attempt)

private def effectiveIdentifiers (target : WriteTarget → Bool) (records : List WriteRecord) : List (Nat × Nat) :=
  records.filterMap fun record =>
    if target record.request.target && record.possiblyEffective then some (attemptIdentity record) else none

def messageAttemptSeen (part : MessagePart) (before : List WriteRecord) (record : WriteRecord) : Bool :=
  (effectiveIdentifiers (messageTarget part.recipient part.message part.part) before).contains (attemptIdentity record)

def firstMessageEffect (key : RecipientKey) (before : List WriteRecord) (record : WriteRecord) :
    Option (Int × Nat) := do
  let .message part := record.request.target | none
  if part.recipient != key || !record.possiblyEffective then none
  else if messageAttemptSeen part before record then none
  else some (part.message, part.part)

theorem firstMessageEffect_of_target (part : MessagePart) (before : List WriteRecord) (record : WriteRecord)
    (target : record.request.target = .message part) :
    firstMessageEffect part.recipient before record =
      if record.possiblyEffective && !messageAttemptSeen part before record then some (part.message, part.part)
      else none := by
  simp [firstMessageEffect, target]
  cases record.possiblyEffective <;> cases messageAttemptSeen part before record <;> rfl

private theorem count_append (target : WriteTarget → Bool) (before : List WriteRecord) (record : WriteRecord) :
    countAttempts target (before ++ [record]) = countAttempts target before +
      if target record.request.target && record.possiblyEffective &&
        !(effectiveIdentifiers target before).contains (attemptIdentity record) then 1 else 0 := by
  change (effectiveIdentifiers target (before ++ [record])).eraseDups.length =
    (effectiveIdentifiers target before).eraseDups.length + _
  have appended : effectiveIdentifiers target (before ++ [record]) =
      effectiveIdentifiers target before ++ effectiveIdentifiers target [record] := by
    simp [effectiveIdentifiers, List.filterMap_append]
  rw [appended, List.eraseDups_append, List.length_append]
  by_cases counted : (target record.request.target && record.possiblyEffective) = true
  · have one : effectiveIdentifiers target [record] = [attemptIdentity record] := by
      simp only [effectiveIdentifiers, List.filterMap_cons, counted, ite_true, List.filterMap_nil]
    rw [one]
    by_cases earlier : (attemptIdentity record) ∈ effectiveIdentifiers target before <;>
      simp [List.cons_removeAll, List.contains_eq_mem, earlier, counted, List.eraseDups_cons]
  · have notCounted : (target record.request.target && record.possiblyEffective) = false := by
      cases h : (target record.request.target && record.possiblyEffective) <;> simp_all
    have zero : effectiveIdentifiers target [record] = [] := by
      simp only [effectiveIdentifiers, List.filterMap_cons, notCounted, Bool.false_eq_true, ite_false, List.filterMap_nil]
    simp [zero, notCounted]

theorem message_count_append (key : RecipientKey) (id : Int) (part : Nat)
    (before : List WriteRecord) (record : WriteRecord) :
    countAttempts (messageTarget key id part) (before ++ [record]) =
      countAttempts (messageTarget key id part) before +
        if firstMessageEffect key before record = some (id, part) then 1 else 0 := by
  rw [count_append]
  cases target : record.request.target with
  | ordinary _ _ | permission _ _ | human => simp [firstMessageEffect, messageTarget, target]
  | message actual =>
    cases actual with
    | mk recipient message index =>
      by_cases owner : recipient = key
      · subst recipient
        by_cases sameId : message = id
        · subst message
          by_cases samePart : index = part
          · subst index
            by_cases maybeIO : record.possiblyEffective
            · simp [firstMessageEffect, messageAttemptSeen, messageTarget, target, maybeIO]
            · simp [firstMessageEffect, messageTarget, target, maybeIO]
          · simp [firstMessageEffect, messageTarget, target, samePart]
        · simp [firstMessageEffect, messageTarget, target, sameId]
      · simp [firstMessageEffect, messageTarget, target, owner]

structure MessageView where
  rows : Messaging.Rows
  live : Messaging.Live

def MessageView.ofRows (historyTimestamps : List String) (shift : Int) (clock : String → Int)
    (key : RecipientKey) (rows : List Storage.MessageRow) (live : Messaging.Live) : MessageView :=
  ⟨Queue.rankedRows historyTimestamps shift clock key.recipient rows, live⟩

structure MessageProjection where
  key : RecipientKey
  creationTimestamps : List String
  ownerGenerations : List Lifecycle.Ownership
  creationShift : Int
  reservationTime : String → Int
  completionTime : String → Int

def messageTimestampDomain (key : RecipientKey) (history : List MessageMicrostep) : List String :=
  history.flatMap fun move =>
    if move.owner.database != key.database then []
    else ((move.beforeRows ++ move.afterRows).filter (·.recipient == key.recipient)).map (·.createdAt)

theorem messageTimestamp_covered (key : RecipientKey) {history : List MessageMicrostep}
    {move : MessageMicrostep} (step : move ∈ history) (database : move.owner.database = key.database)
    {row : Storage.MessageRow} (member : row ∈ move.beforeRows ∨ row ∈ move.afterRows)
    (recipient : row.recipient = key.recipient) : row.createdAt ∈ messageTimestampDomain key history := by
  apply List.mem_flatMap.mpr
  refine ⟨move, step, ?_⟩
  have included : row.createdAt ∈
      (((move.beforeRows ++ move.afterRows).filter (·.recipient == key.recipient)).map (·.createdAt)) :=
    List.mem_map.mpr ⟨row, List.mem_filter.mpr ⟨List.mem_append.mpr member, by simp [recipient]⟩, rfl⟩
  simpa [database] using included

def MessageProjection.owner (projection : MessageProjection) (actual : Lifecycle.Ownership) : Nat :=
  projection.ownerGenerations.eraseDups.idxOf actual

def MessageProjection.phase (projection : MessageProjection) (owner : Lifecycle.Ownership) :
    MessagePhase → Messaging.Live
  | .idle => .idle (projection.owner owner)
  | .reserved reservation => .planned (reservation.plan (projection.owner owner) projection.reservationTime)
  | .writing reservation => .writing (reservation.plan (projection.owner owner) projection.reservationTime)
  | .pending accounting => .pending
      (accounting.reservation.plan (projection.owner accounting.owner) projection.reservationTime)
      (projection.completionTime accounting.completedAt)
  | .fenced => .fenced
  | .down => .down

def MessageProjection.view (projection : MessageProjection) (state : State) : MessageView :=
  if projection.key.database = state.scenario.owner.database then
    let live := if projection.key.recipient = state.scenario.recipient then
      projection.phase state.scenario.owner state.messagePhase else .idle 0
    MessageView.ofRows projection.creationTimestamps projection.creationShift projection.reservationTime
      projection.key state.queued live
  else ⟨fun _ => none, .idle 0⟩

theorem MessageProjection.view_local (projection : MessageProjection) (state : State)
    (database : projection.key.database = state.scenario.owner.database) :
    projection.view state = MessageView.ofRows projection.creationTimestamps projection.creationShift
      projection.reservationTime projection.key state.queued
      (if projection.key.recipient = state.scenario.recipient then
        projection.phase state.scenario.owner state.messagePhase else .idle 0) := by
  simp only [MessageProjection.view, ite_eq_left database]

def MessageProjection.microstepView (projection : MessageProjection) (move : MessageMicrostep)
    (destination : Bool) : MessageView :=
  let active := projection.key.recipient == move.recipient
  let owner := if destination then move.afterOwner else move.owner
  let phase := if destination then move.afterPhase else move.beforePhase
  let live := if active then projection.phase owner phase else .idle 0
  let rows := if destination then move.afterRows else move.beforeRows
  MessageView.ofRows projection.creationTimestamps projection.creationShift projection.reservationTime
    projection.key rows live

private def TransactionResult.messageAck : TransactionResult → Option Messaging.Ack
  | .committed => some .confirmed
  | .lostReply true => some .lost
  | _ => none

def AccountingFailure.messageFailure : AccountingFailure → Messaging.Failure
  | .permanent => .permanent
  | .ambiguousCommit => .ambiguousCommit
  | .rollbackFailure => .rollbackFailure

def MessageProjection.eventsAt (projection : MessageProjection)
    (move : MessageMicrostep) : Option Messaging.Event := do
  guard (move.owner.database == projection.key.database)
  if let .insert row := move.action then
    guard (row.recipient == projection.key.recipient)
    return .insert row.id.toNat (Queue.rank projection.creationTimestamps projection.creationShift row.createdAt) .confirmed
  guard (move.recipient == projection.key.recipient)
  let owner := projection.owner move.owner
  let plan := fun (r : Queue.Reservation) => r.plan owner projection.reservationTime
  match move.action with
  | .insert _ => none
  | .reserve r result => return .reserve (plan r) (← result.messageAck)
  | .write record =>
    match firstMessageEffect projection.key move.priorWrites record with
    | some (id, part) => return .write id.toNat part
    | none =>
      if let .writing _ := move.beforePhase then
        if record.request.stage == .literal && record.possiblyEffective then return .suffix
      none
  | .complete accounting =>
    let p := plan accounting.reservation
    return .complete p.id p.part
  | .account accounting response =>
    match response.accountingDecision with
    | .retry => some .contention
    | .committed | .committedWithoutReply =>
      if move.beforeRows != move.afterRows then
        return .account (plan accounting.reservation)
          (if response.accountingDecision == .committed then .confirmed else .lost)
      if move.afterPhase == .fenced then some (.fence .ambiguousCommit) else none
    | .fenced _ why =>
      if move.afterPhase == .fenced then some (.fence why.messageFailure) else none
  | .release _ result =>
    if move.beforeRows != move.afterRows then return .release (← result.messageAck)
    if move.afterPhase == .fenced then some (.fence .failedRelease) else none
  | .interrupt _ _ result =>
    if move.beforeRows != move.afterRows then return .interrupted (← result.messageAck)
    if move.afterPhase == .fenced then some (.fence .ambiguousCommit) else none
  | .fence => if move.afterPhase == .fenced then some (.fence .ownerMismatch) else none
  | .crash => some .crash
  | .retire =>
    if move.beforeRows != move.afterRows then some (.retire .confirmed)
    else if move.afterPhase == .down then some .crash else none
  | .restart => some .restart

def MessageProjection.events (projection : MessageProjection) (state : State) : List Messaging.Event :=
  state.messages.reverse.filterMap projection.eventsAt

theorem MessageProjection.events_append (projection : MessageProjection) (before after : State)
    (messages : List MessageMicrostep) (messagePrefix : after.messages = before.messages ++ messages) :
    projection.events after = messages.reverse.filterMap projection.eventsAt ++ projection.events before := by
  unfold MessageProjection.events
  rw [messagePrefix, List.reverse_append, List.filterMap_append]

inductive MessageMove (key : RecipientKey) :
    MessageView → List WriteRecord → Option Messaging.Event → MessageView → List WriteRecord → Prop where
  | stutter : MessageMove key view records none view records
  | quiet {before after : MessageView}
      (edge : Messaging.Step key.recipient.toNat before.rows before.live event after.rows after.live)
      (noAttempt : ∀ id part, event ≠ .write id part) :
      MessageMove key before records (some event) after records
  | idleRecord (noAttempt : firstMessageEffect key records record = none) :
      MessageMove key view records none view (records ++ [record])
  | firstWrite {before after : MessageView} {records : List WriteRecord}
      {record : WriteRecord} {id : Int} {part : Nat} (positive : 0 < id)
      (first : firstMessageEffect key records record = some (id, part))
      (edge : Messaging.Step key.recipient.toNat before.rows before.live (.write id.toNat part) after.rows after.live) :
      MessageMove key before records (some (.write id.toNat part)) after (records ++ [record])
  | laterWrite {before after : MessageView} (noAttempt : firstMessageEffect key records record = none)
      (edge : Messaging.Step key.recipient.toNat before.rows before.live .suffix after.rows after.live) :
      MessageMove key before records (some .suffix) after (records ++ [record])

inductive MessageJournal (key : RecipientKey) : List Messaging.Event → MessageView → List WriteRecord → Prop where
  | initial (owner : Nat) : MessageJournal key [] ⟨fun _ => none, .idle owner⟩ []
  | append {event : Option Messaging.Event} (previous : MessageJournal key history before records)
      (transition : MessageMove key before records event after records') :
      MessageJournal key (event.toList ++ history) after records'

inductive MessageSegment (key : RecipientKey) :
    MessageView → List WriteRecord → List Messaging.Event → MessageView → List WriteRecord → Prop where
  | empty : MessageSegment key view records [] view records
  | next {event : Option Messaging.Event}
      (previousPrefix : MessageSegment key start writes history before records)
      (move : MessageMove key before records event after records') :
      MessageSegment key start writes (event.toList ++ history) after records'

theorem MessageJournal.appendSegment {key : RecipientKey} {history suffix : List Messaging.Event}
    {start finish : MessageView} {before after : List WriteRecord}
    (journal : MessageJournal key history start before)
    (segment : MessageSegment key start before suffix finish after) :
    MessageJournal key (suffix ++ history) finish after := by
  induction segment with
  | empty => exact journal
  | next _ move induction => simpa only [List.append_assoc] using induction.append move

theorem MessageSegment.concat {key : RecipientKey} {before middle after : MessageView}
    {beforeWrites middleWrites afterWrites : List WriteRecord} {firstEvents laterEvents : List Messaging.Event}
    (first : MessageSegment key before beforeWrites firstEvents middle middleWrites)
    (later : MessageSegment key middle middleWrites laterEvents after afterWrites) :
    MessageSegment key before beforeWrites (laterEvents ++ firstEvents) after afterWrites := by
  induction later with
  | empty => exact first
  | next _ move induction => simpa only [List.append_assoc] using induction.next move

theorem MessageMove.insert (key : RecipientKey) (history : List String) (shift : Int) (clock : String → Int)
    (rows : List Storage.MessageRow) (row : Storage.MessageRow) (live : Messaging.Live) (records : List WriteRecord)
    (recipient : row.recipient = key.recipient) (positive : 0 < row.id)
    (fresh : ∀ old ∈ rows, old.id ≠ row.id) (queued : row.status = "queued") (unreserved : row.previewTotal = 0) :
    MessageMove key (MessageView.ofRows history shift clock key rows live) records
      (some (.insert row.id.toNat (Queue.rank history shift row.createdAt) .confirmed))
      (MessageView.ofRows history shift clock key (rows ++ [row]) live) records := by
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [← recipient, Queue.ranked_insert history shift clock rows row positive fresh queued unreserved]
    apply Messaging.Step.insert
    apply Queue.ranked_missing
    have cast := Int.toNat_of_nonneg (Int.le_of_lt positive)
    simpa only [cast] using fresh
  · intro id part impossible
    nomatch impossible

theorem MessageMove.insertOther (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (rows : List Storage.MessageRow) (row : Storage.MessageRow)
    (live : Messaging.Live) (records : List WriteRecord) (other : row.recipient ≠ key.recipient) :
    MessageMove key (MessageView.ofRows history shift clock key rows live) records none
      (MessageView.ofRows history shift clock key (rows ++ [row]) live) records := by
  unfold MessageView.ofRows
  rw [Queue.ranked_insert_other history shift clock rows row other]
  exact .stutter

theorem MessageMove.reserve (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (records : List WriteRecord)
    (r : Queue.Reservation) (observation : Messaging.Observation) (ack : Messaging.Ack)
    {rows after : List Storage.MessageRow} (target : r.recipient = key.recipient)
    (owns : observation.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (committed : Queue.reserve rows r = .ok after) :
    MessageMove key (MessageView.ofRows history shift clock key rows (.idle owner)) records
      (some (.reserve (r.plan owner clock) ack))
      (MessageView.ofRows history shift clock key after (ack.resume (.planned (r.plan owner clock)))) records := by
  obtain ⟨timestamp, head, empty, total, zero, installed⟩ :=
    Queue.reserve_projects history shift clock owner r snapshot covered committed
  apply MessageMove.quiet
  · simp only [MessageView.ofRows, ← target]
    rw [installed]
    exact .reserve (t := timestamp) head empty rfl owns total zero
  · intro id part impossible
    nomatch impossible

theorem MessageProjection.reserve_move (projection : MessageProjection) (move : MessageMicrostep)
    (writes : List WriteRecord) (r : Queue.Reservation) (result : TransactionResult)
    (action : move.action = .reserve r result) (database : move.owner.database = projection.key.database)
    (localRecipient : move.recipient = projection.key.recipient) (recipient : r.recipient = move.recipient)
    (sameOwner : move.afterOwner = move.owner) (idle : move.beforePhase = .idle)
    (phase : move.afterPhase = if result = .committed then .reserved r else .fenced)
    (verified : move.observedOwner = .verified move.owner) (locked : move.paneLocked = true)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient move.beforeRows, row.createdAt ∈ projection.creationTimestamps)
    (committed : Queue.reserve move.beforeRows r = .ok move.afterRows)
    (persisted : result.didCommit = true) :
    MessageMove projection.key (projection.microstepView move false) writes (projection.eventsAt move)
      (projection.microstepView move true) writes := by
  let owner := projection.owner move.owner
  let observation : Messaging.Observation := ⟨owner, move.observedOwner == .verified move.owner, move.paneLocked, false, false⟩
  have owns : observation.owns owner := by simp [observation, Messaging.Observation.owns, verified, locked]
  have target := recipient.trans localRecipient
  have stable := move.beforeSnapshot r.recipient
  cases result with
  | rolledBack | contention | failed => simp [TransactionResult.didCommit] at persisted
  | committed =>
    have reserved := MessageMove.reserve projection.key projection.creationTimestamps projection.creationShift
      projection.reservationTime owner writes r observation .confirmed target owns stable covered committed
    simpa [MessageProjection.microstepView, MessageProjection.phase, MessageProjection.eventsAt,
      TransactionResult.messageAck, guard, action, database, localRecipient,
      sameOwner, idle, phase, owner, Messaging.Ack.resume] using reserved
  | lostReply durable =>
    cases durable with
    | false => simp [TransactionResult.didCommit] at persisted
    | true =>
      have reserved := MessageMove.reserve projection.key projection.creationTimestamps projection.creationShift
        projection.reservationTime owner writes r observation .lost target owns stable covered committed
      simpa [MessageProjection.microstepView, MessageProjection.phase, MessageProjection.eventsAt,
        TransactionResult.messageAck, guard, action, database, localRecipient,
        sameOwner, idle, phase, owner, Messaging.Ack.resume] using reserved

private theorem reservationMatches (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    {rows : List Storage.MessageRow} (target : r.recipient = key.recipient)
    (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) :
    ∃ timestamp, Messaging.Matches key.recipient.toNat
      (Queue.rankedRows history shift clock key.recipient rows) (r.plan owner clock) timestamp obs := by
  obtain ⟨time, head, row⟩ := Queue.validate_projects history shift clock owner r snapshot covered validated
  exact ⟨time, congrArg Int.toNat target, owns, target ▸ row, target ▸ head⟩

def RequestAuthority.messageObservation (authority : RequestAuthority) (projection : MessageProjection) :
    Messaging.Observation :=
  ⟨projection.owner authority.owner, authority.observedOwner == .verified authority.owner,
    authority.paneLocked, false, false⟩

theorem RequestAuthority.matches_after_inserts (projection : MessageProjection) (authority : RequestAuthority)
    (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked) {move : MessageMicrostep}
    (previousPrefix : ∃ inserted, move.beforeRows = checked.rows ++ inserted)
    (target : checked.reservation.recipient = projection.key.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue checked.reservation.recipient move.beforeRows,
      row.createdAt ∈ projection.creationTimestamps) :
    ∃ timestamp, Messaging.Matches projection.key.recipient.toNat
      (Queue.rankedRows projection.creationTimestamps projection.creationShift projection.reservationTime
        projection.key.recipient move.beforeRows)
      (checked.reservation.plan (projection.owner authority.owner) projection.reservationTime)
      timestamp (authority.messageObservation projection) := by
  obtain ⟨inserted, sameRows⟩ := previousPrefix
  have validated : Queue.validate move.beforeRows checked.reservation = .ok () := by
    rw [sameRows]
    exact Queue.validate_append inserted checked.reservation checked.validated
  have owns : (authority.messageObservation projection).owns (projection.owner authority.owner) := by
    simp [RequestAuthority.messageObservation, Messaging.Observation.owns, checked.verified, checked.exclusive]
  exact reservationMatches projection.key projection.creationTimestamps projection.creationShift
    projection.reservationTime (projection.owner authority.owner) checked.reservation (authority.messageObservation projection)
    target owns (move.beforeSnapshot _) covered validated

theorem MessageMove.writeFirst (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    {rows : List Storage.MessageRow} {records : List WriteRecord} {record : WriteRecord}
    (target : r.recipient = key.recipient) (positive : 0 < r.id)
    (first : firstMessageEffect key records record = some (r.id, (r.plan owner clock).part))
    (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) :
    MessageMove key (MessageView.ofRows history shift clock key rows (.planned (r.plan owner clock))) records
      (some (.write r.id.toNat (r.plan owner clock).part))
      (MessageView.ofRows history shift clock key rows (.writing (r.plan owner clock))) (records ++ [record]) := by
  obtain ⟨_, matched⟩ := reservationMatches key history shift clock owner r obs target owns snapshot covered validated
  exact .firstWrite positive first (.write matched)

theorem MessageProjection.first_write_move (projection : MessageProjection) (move : MessageMicrostep)
    (writes : List WriteRecord) (record : WriteRecord) (authority : RequestAuthority)
    (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked)
    (action : move.action = .write record) (owner : authority.owner = move.owner)
    (database : move.owner.database = projection.key.database)
    (recipient : move.recipient = projection.key.recipient) (sameOwner : move.afterOwner = move.owner)
    (target : checked.reservation.recipient = projection.key.recipient) (positive : 0 < checked.reservation.id)
    (beforePhase : move.beforePhase = .reserved checked.reservation)
    (afterPhase : move.afterPhase = .writing checked.reservation) (sameRows : move.afterRows = move.beforeRows)
    (earlierRows : ∃ inserted, move.beforeRows = checked.rows ++ inserted)
    (covered : ∀ row ∈ Messaging.sqlQueue checked.reservation.recipient move.beforeRows,
      row.createdAt ∈ projection.creationTimestamps)
    (stamp : move.priorWrites = writes)
    (first : firstMessageEffect projection.key writes record = some (checked.reservation.id,
      (checked.reservation.plan (projection.owner move.owner) projection.reservationTime).part)) :
    MessageMove projection.key (projection.microstepView move false) writes
      (projection.eventsAt move) (projection.microstepView move true) (writes ++ [record]) := by
  have matchedAuthority : ∃ timestamp, Messaging.Matches projection.key.recipient.toNat
      (Queue.rankedRows projection.creationTimestamps projection.creationShift projection.reservationTime
        projection.key.recipient move.beforeRows)
      (checked.reservation.plan (projection.owner move.owner) projection.reservationTime)
      timestamp (authority.messageObservation projection) := by
    rw [← owner]
    exact authority.matches_after_inserts projection checked earlierRows target covered
  obtain ⟨_, matched⟩ := matchedAuthority
  have event : projection.eventsAt move = some (.write checked.reservation.id.toNat
      (checked.reservation.plan (projection.owner move.owner) projection.reservationTime).part) := by
    simp [MessageProjection.eventsAt, stamp, action, database, recipient, first, guard]
  rw [event]
  simp [MessageProjection.microstepView, recipient, sameOwner, beforePhase, afterPhase, sameRows,
    MessageProjection.phase, MessageView.ofRows]
  exact .firstWrite positive first (.write matched)

theorem MessageMove.writeSuffix (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    {rows : List Storage.MessageRow} {records : List WriteRecord} {record : WriteRecord}
    (target : r.recipient = key.recipient) (sameAttempt : firstMessageEffect key records record = none)
    (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) :
    let view := MessageView.ofRows history shift clock key rows (.writing (r.plan owner clock))
    MessageMove key view records (some .suffix) view (records ++ [record]) := by
  obtain ⟨_, matched⟩ := reservationMatches key history shift clock owner r obs target owns snapshot covered validated
  exact .laterWrite sameAttempt (.suffix matched)

theorem MessageMove.complete (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (completedAt : Int) {rows : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) :
    MessageMove key (MessageView.ofRows history shift clock key rows (.writing (r.plan owner clock))) records
      (some (.complete r.id.toNat (r.plan owner clock).part))
      (MessageView.ofRows history shift clock key rows (.pending (r.plan owner clock) completedAt)) records := by
  obtain ⟨_, matched⟩ := reservationMatches key history shift clock owner r obs target owns snapshot covered validated
  exact .quiet (.complete matched) (by intro id part impossible; nomatch impossible)

theorem MessageMove.account (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (wallStamp : String) (completedAt : Int) (ack : Messaging.Ack)
    {rows after : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) (committed : Queue.complete rows r wallStamp = .ok after) :
    let plan := r.plan owner clock
    let next := if plan.part = plan.reservation.total then .idle owner else .planned plan.next
    MessageMove key (MessageView.ofRows history shift clock key rows (.pending plan completedAt)) records
      (some (.account plan ack)) (MessageView.ofRows history shift clock key after (ack.resume next)) records := by
  obtain ⟨time, matched⟩ := reservationMatches key history shift clock owner r obs target owns snapshot covered validated
  obtain ⟨rank, previous, outcome⟩ := Queue.complete_projects history shift clock owner r wallStamp snapshot committed
  have equality := congrArg Messaging.Row.createdAt (Option.some.inj (matched.row.symm.trans (target ▸ previous)))
  change time = rank at equality
  subst rank
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rcases outcome with ⟨final, replaced⟩ | ⟨more, replaced⟩
    · rw [target] at replaced
      rw [replaced, ite_eq_left final]
      exact .final matched final
    · rw [target] at replaced
      rw [replaced, ite_eq_right (Nat.ne_of_lt more)]
      exact .intermediate matched more
  · intro id part impossible
    nomatch impossible

theorem MessageMove.retire (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (obs : Messaging.Observation) (ack : Messaging.Ack)
    (live : Messaging.Live) {rows after : List Storage.MessageRow} {records : List WriteRecord}
    {id : Int} {attempt : Option Queue.Attempt} (verified : obs.ownerVerified = true)
    (exclusive : obs.exclusive = true) (snapshot : Queue.Snapshot rows key.recipient)
    (committed : Queue.retire rows key.recipient attempt = .ok (after, some id)) :
    MessageMove key (MessageView.ofRows history shift clock key rows live) records (some (.retire ack))
      (MessageView.ofRows history shift clock key after .down) records := by
  obtain ⟨_, _, selected, retired⟩ := Queue.retire_projects history shift clock snapshot committed
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [retired]
    exact .retire verified exclusive selected
  · intro i part impossible
    nomatch impossible

theorem MessageProjection.retire_move (projection : MessageProjection) (move : MessageMicrostep)
    (writes : List WriteRecord) (action : move.action = .retire)
    (database : move.owner.database = projection.key.database)
    (recipient : move.recipient = projection.key.recipient) (down : move.afterPhase = .down)
    (authorized : move.observedOwner = .verified move.owner ∨
      Lifecycle.verifiedTerminated move.owner.process move.priorOwner = true)
    {attempt : Option Queue.Attempt} {id : Int}
    (committed : Queue.retire move.beforeRows move.recipient attempt = .ok (move.afterRows, some id))
    (updated : move.beforeRows ≠ move.afterRows) :
    MessageMove projection.key (projection.microstepView move false) writes (projection.eventsAt move)
      (projection.microstepView move true) writes := by
  let retirementAuthorized := move.observedOwner == .verified move.owner ||
    Lifecycle.verifiedTerminated move.owner.process move.priorOwner
  let observation : Messaging.Observation := ⟨projection.owner move.owner,
    retirementAuthorized, retirementAuthorized, false, false⟩
  have verified : observation.ownerVerified = true := by
    rcases authorized with valid | terminated <;> simp [observation, retirementAuthorized, *]
  rw [recipient] at committed
  have retired := MessageMove.retire projection.key projection.creationTimestamps projection.creationShift
    projection.reservationTime observation .confirmed (projection.phase move.owner move.beforePhase)
    (records := writes) verified verified (move.beforeSnapshot _) committed
  simpa [MessageProjection.microstepView, MessageProjection.phase, MessageProjection.eventsAt,
    guard, action, database, recipient, updated, down] using retired

theorem MessageMove.release (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (ack : Messaging.Ack) {rows after : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (zero : obs.zeroBytes = true)
    (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) (committed : Queue.release rows r = .ok after) :
    MessageMove key (MessageView.ofRows history shift clock key rows (.planned (r.plan owner clock))) records
      (some (.release ack)) (MessageView.ofRows history shift clock key after (ack.resume (.idle owner))) records := by
  obtain ⟨time, matched⟩ := reservationMatches key history shift clock owner r obs target owns snapshot covered validated
  obtain ⟨rank, previous, fresh, replaced⟩ := Queue.stop_projects history shift clock owner r none snapshot committed
  have equality := congrArg Messaging.Row.createdAt (Option.some.inj (matched.row.symm.trans (target ▸ previous)))
  change time = rank at equality
  subst rank
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [target] at replaced
    rw [replaced]
    exact .release matched zero (fresh rfl)
  · intro message part impossible
    nomatch impossible

theorem MessageMove.interrupt (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (attemptedAt : String) (ack : Messaging.Ack)
    {rows after : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient rows, row.createdAt ∈ history)
    (validated : Queue.validate rows r = .ok ()) (committed : Queue.uncertain rows r attemptedAt = .ok after) :
    MessageMove key (MessageView.ofRows history shift clock key rows (.writing (r.plan owner clock))) records
      (some (.interrupted ack)) (MessageView.ofRows history shift clock key after (ack.resume (.idle owner))) records := by
  obtain ⟨time, matched⟩ := reservationMatches key history shift clock owner r obs target owns snapshot covered validated
  obtain ⟨rank, previous, _, replaced⟩ := Queue.stop_projects history shift clock owner r (some attemptedAt) snapshot committed
  have equality := congrArg Messaging.Row.createdAt (Option.some.inj (matched.row.symm.trans (target ▸ previous)))
  change time = rank at equality
  subst rank
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [target] at replaced
    rw [replaced]
    exact .interrupted matched
  · intro message part impossible
    nomatch impossible

theorem MessageMove.restart (key : RecipientKey) (history : List String) (shift : Int)
    (clock : String → Int) (owner : Nat) (obs : Messaging.Observation) (rows : List Storage.MessageRow)
    (records : List WriteRecord) (owns : obs.owns owner)
    (clean : ∀ row ∈ Messaging.sqlQueue key.recipient rows, row.previewTotal ≤ 0) :
    MessageMove key (MessageView.ofRows history shift clock key rows .down) records (some .restart)
      (MessageView.ofRows history shift clock key rows (.idle owner)) records := by
  exact .quiet (.restart owns (Queue.clean_projects history shift clock rows key.recipient clean))
    (by intro id part impossible; nomatch impossible)

theorem MessageMove.contention (key : RecipientKey) (rows : Messaging.Rows) (plan : Messaging.Plan)
    (completedAt : Int) (records : List WriteRecord) (observation : Messaging.Observation)
    (rolledBack : observation.rollbackConfirmed = true) :
    let view : MessageView := ⟨rows, .pending plan completedAt⟩
    MessageMove key view records (some .contention) view records := by
  exact .quiet (.contention rolledBack) (by intro id part impossible; nomatch impossible)

theorem MessageProjection.account_move (projection : MessageProjection) (move : MessageMicrostep)
    (writes : List WriteRecord) (pending : Accounting) (ack : Messaging.Ack) (reply : Response)
    (action : move.action = .account pending reply)
    (decision : reply.accountingDecision = match ack with
      | .confirmed => .committed | .lost => .committedWithoutReply)
    (database : move.owner.database = projection.key.database)
    (localRecipient : move.recipient = projection.key.recipient)
    (recipient : pending.reservation.recipient = projection.key.recipient)
    (owner : pending.owner = move.owner) (sameOwner : move.afterOwner = move.owner)
    (beforePhase : move.beforePhase = .pending pending)
    (afterPhase : move.afterPhase = match ack with
      | .lost => .fenced
      | .confirmed => if (pending.reservation.written + 1).toNat = pending.reservation.total.toNat then .idle
        else .reserved { pending.reservation with written := pending.reservation.written + 1 })
    (observed : move.observedOwner = .verified pending.owner)
    (snapshot : Queue.Snapshot move.beforeRows pending.reservation.recipient)
    (covered : ∀ row ∈ Messaging.sqlQueue pending.reservation.recipient move.beforeRows,
      row.createdAt ∈ projection.creationTimestamps)
    (validated : Queue.validate move.beforeRows pending.reservation = .ok ())
    (committed : Queue.complete move.beforeRows pending.reservation pending.completedAt = .ok move.afterRows)
    (updated : move.beforeRows ≠ move.afterRows) :
    MessageMove projection.key (projection.microstepView move false) writes (projection.eventsAt move)
      (projection.microstepView move true) writes := by
  let projectedOwner := projection.owner move.owner
  let observation : Messaging.Observation := ⟨projectedOwner, move.observedOwner == .verified pending.owner,
    move.observedOwner == .verified pending.owner, false, false⟩
  have owns : observation.owns projectedOwner := by
    simp [Messaging.Observation.owns, observation, observed]
  have accounted := MessageMove.account projection.key projection.creationTimestamps projection.creationShift
    projection.reservationTime projectedOwner pending.reservation observation pending.completedAt
    (projection.completionTime pending.completedAt) ack (records := writes) recipient owns snapshot covered validated committed
  cases ack with
  | lost =>
    simpa [MessageProjection.microstepView, MessageProjection.phase, MessageProjection.eventsAt,
      guard, action, database, localRecipient, owner, sameOwner, beforePhase,
      afterPhase, updated, decision, Messaging.Ack.resume, projectedOwner] using accounted
  | confirmed =>
    obtain ⟨_, _, _, progress, _⟩ := Queue.validated_reservation validated
    have nextPart : (pending.reservation.written + 1).toNat = pending.reservation.written.toNat + 1 := by omega
    by_cases final : pending.reservation.written.toNat + 1 = pending.reservation.total.toNat <;>
    simpa [MessageProjection.microstepView, MessageProjection.phase, MessageProjection.eventsAt,
      guard, action, database, localRecipient, owner, sameOwner, beforePhase,
      afterPhase, updated, decision, Messaging.Ack.resume, projectedOwner, Queue.Reservation.plan,
      Messaging.Plan.part, Messaging.Plan.next, nextPart, final] using accounted

theorem messaging_projection {key : RecipientKey} {history : List Messaging.Event}
    {view : MessageView} {records : List WriteRecord} (journal : MessageJournal key history view records) :
    Messaging.Reachable key.recipient.toNat history view.rows view.live := by
  induction journal with
  | initial => exact .initial
  | append _ transition reachable =>
    cases transition with
    | stutter | idleRecord => exact reachable
    | quiet edge _ | firstWrite _ _ edge | laterWrite _ edge => exact reachable.step edge

private theorem attempts_cons_quiet (event : Messaging.Event) (history : List Messaging.Event) (id part : Nat)
    (quiet : ∀ i n, event ≠ .write i n) :
    Messaging.attempts id part (event :: history) = Messaging.attempts id part history := by
  cases event <;> try rfl
  exact False.elim (quiet _ _ rfl)

theorem messaging_attempt_count {key : RecipientKey} {history : List Messaging.Event}
    {view : MessageView} {records : List WriteRecord} (journal : MessageJournal key history view records)
    (id : Int) (positive : 0 < id) (part : Nat) :
    countAttempts (messageTarget key id part) records = Messaging.attempts id.toNat part history := by
  induction journal with
  | initial => rfl
  | append _ transition count =>
    cases transition with
    | stutter => exact count
    | quiet _ quiet => simpa [attempts_cons_quiet _ _ _ _ quiet] using count
    | idleRecord none | laterWrite none _ => rw [message_count_append, none]; simpa [Messaging.attempts] using count
    | @firstWrite _ _ _ _ writtenId writtenPart writtenPositive first _ =>
      rw [message_count_append, first, count]
      have same : id.toNat = writtenId.toNat ↔ id = writtenId := by omega
      simp only [Option.toList_some, List.singleton_append, Messaging.attempts,
        Option.some.injEq, Prod.mk.injEq, same]
      by_cases equal : id = writtenId ∧ part = writtenPart
      · rcases equal with ⟨rfl, rfl⟩
        simp
      · have reverse : ¬(writtenId = id ∧ writtenPart = part) := fun h => equal ⟨h.1.symm, h.2.symm⟩
        simp [equal, reverse]

theorem at_most_one_message_attempt {key : RecipientKey} {history : List Messaging.Event}
    {view : MessageView} {records : List WriteRecord} (journal : MessageJournal key history view records)
    (id : Int) (positive : 0 < id) (part : Nat) : countAttempts (messageTarget key id part) records ≤ 1 := by
  rw [messaging_attempt_count journal id positive part]
  exact Messaging.at_most_one_attempt (messaging_projection journal) id.toNat part

theorem insertMessage_projects (projection : MessageProjection) (state : State) (turn : Turn)
    (row : Storage.MessageRow) (database : projection.key.database = state.scenario.owner.database) :
    let next := (insertMessage state turn row).1
    ∃ event, MessageMove projection.key (projection.view state) state.writes event
      (projection.view next) state.writes := by
  dsimp only
  obtain ⟨scenario, phase, _, rejected | inserted⟩ := insertMessage_journal state turn row
  · unfold MessageProjection.view
    rw [scenario, phase, rejected.2]
    exact ⟨none, .stutter⟩
  · obtain ⟨_, _, _, _, _, _, rows, positive, queued, noReservation, fresh⟩ := inserted
    unfold MessageProjection.view
    rw [scenario, phase, rows]
    simp only [ite_eq_left database]
    by_cases target : row.recipient = projection.key.recipient
    · exact ⟨_, MessageMove.insert projection.key projection.creationTimestamps projection.creationShift
        projection.reservationTime state.queued row _ state.writes target positive fresh queued noReservation⟩
    · exact ⟨none, MessageMove.insertOther projection.key projection.creationTimestamps projection.creationShift
        projection.reservationTime state.queued row _ state.writes target⟩

theorem create_projects (projection : MessageProjection) {scenario : Scenario} {state : State}
    (created : create scenario = .ok state) :
    MessageJournal projection.key [] (projection.view state) state.writes := by
  obtain ⟨identity, rows, writes, _, phase⟩ := create_message_fields created
  unfold MessageProjection.view
  rw [identity, rows, writes, phase]
  split
  · split
    · exact .initial (projection.owner scenario.owner)
    · exact .initial 0
  · exact .initial 0

def MessageProjection.Valid (projection : MessageProjection) (state : State) : Prop :=
  MessageJournal projection.key (projection.events state) (projection.view state) state.writes

structure MessageProjection.Advance (projection : MessageProjection) (before after : State) : Prop where
  advanceSegment : ∃ suffix, projection.events after = suffix ++ projection.events before ∧
    MessageSegment projection.key (projection.view before) before.writes suffix (projection.view after) after.writes

theorem MessageProjection.Advance.refl (projection : MessageProjection) (state : State) :
    projection.Advance state state := ⟨[], rfl, .empty⟩

theorem MessageProjection.Advance.frame (projection : MessageProjection) {before after : State}
    (scenario : after.scenario = before.scenario) (queued : after.queued = before.queued)
    (phase : after.messagePhase = before.messagePhase) (messages : after.messages = before.messages)
    (writes : after.writes = before.writes) : projection.Advance before after := by
  refine ⟨[], ?_, ?_⟩
  · simp [MessageProjection.events, messages]
  · unfold MessageProjection.view
    rw [scenario, queued, phase, writes]
    exact .empty

theorem MessageProjection.Advance.trans {projection : MessageProjection} {before middle after : State}
    (first : projection.Advance before middle) (later : projection.Advance middle after) :
    projection.Advance before after := by
  obtain ⟨firstEvents, firstPrefix, firstSegment⟩ := first.advanceSegment
  obtain ⟨laterEvents, laterPrefix, laterSegment⟩ := later.advanceSegment
  refine ⟨laterEvents ++ firstEvents, ?_, firstSegment.concat laterSegment⟩
  rw [laterPrefix, firstPrefix, List.append_assoc]

theorem MessageProjection.initial (projection : MessageProjection) {scenario : Scenario} {state : State}
    (created : create scenario = .ok state) : projection.Valid state := by
  have empty := (create_message_fields created).2.2.2.1
  unfold MessageProjection.Valid MessageProjection.events
  rw [empty]
  exact create_projects projection created

theorem MessageProjection.Advance.valid {projection : MessageProjection} {before after : State}
    (advance : projection.Advance before after) (prior : projection.Valid before) : projection.Valid after := by
  obtain ⟨suffix, events, moves⟩ := advance.advanceSegment
  unfold MessageProjection.Valid
  rw [events]
  exact MessageJournal.appendSegment prior moves

theorem journal_advance (projection : MessageProjection) (before after : State) (turn : Turn)
    (action : MessageAction) (rowEffect : MessageRows before.queued action after.queued)
    (sameMessages : after.messages = before.messages)
    (move : MessageMove projection.key (projection.view before) before.writes
      (projection.eventsAt (messageMicrostep before after turn action rowEffect)) (projection.view after) after.writes) :
    projection.Advance before (journal before after turn action rowEffect) := by
  let entry := messageMicrostep before after turn action rowEffect
  let event := projection.eventsAt entry
  have messages : (journal before after turn action rowEffect).messages = before.messages ++ [entry] := by
    simp [journal, sameMessages, entry]
  have events := projection.events_append before (journal before after turn action rowEffect) [entry] messages
  refine ⟨event.toList, ?_, ?_⟩
  · rw [events]
    change [entry].reverse.filterMap (projection.eventsAt) ++ _ = _
    cases result : projection.eventsAt entry <;> simp [event, result, Option.toList]
  · change MessageSegment projection.key (projection.view before) before.writes
      (projection.eventsAt (messageMicrostep before after turn action rowEffect)).toList
      (projection.view after) after.writes
    simpa only [List.append_nil] using MessageSegment.empty.next move

theorem reserveJournal_advance (projection : MessageProjection) (before after : State) (turn : Turn)
    (r : Queue.Reservation) (result : TransactionResult)
    (sameScenario : after.scenario = before.scenario) (sameMessages : after.messages = before.messages)
    (sameWrites : after.writes = before.writes)
    (database : before.scenario.owner.database = projection.key.database)
    (localRecipient : before.scenario.recipient = projection.key.recipient)
    (recipient : r.recipient = before.scenario.recipient) (idle : before.messagePhase = .idle)
    (phase : after.messagePhase = if result = .committed then .reserved r else .fenced)
    (verified : turn.owner = .verified before.scenario.owner) (locked : turn.paneLocked = true)
    (covered : ∀ row ∈ Messaging.sqlQueue r.recipient before.queued, row.createdAt ∈ projection.creationTimestamps)
    (committed : Queue.reserve before.queued r = .ok after.queued) (persisted : result.didCommit = true) :
    projection.Advance before (journal before after turn (.reserve r result) (.reserved persisted committed)) := by
  let rowEffect : MessageRows before.queued (.reserve r result) after.queued := .reserved persisted committed
  let entry := messageMicrostep before after turn (.reserve r result) rowEffect
  have moved := projection.reserve_move entry before.writes r result rfl database localRecipient recipient
    (congrArg Scenario.owner sameScenario) idle phase verified locked covered committed persisted
  apply journal_advance projection before after turn (.reserve r result) rowEffect sameMessages
  simpa [entry, MessageProjection.microstepView, MessageProjection.view, messageMicrostep, sameWrites,
    localRecipient, sameScenario, database] using moved

theorem crashJournal_advance (projection : MessageProjection) (before after : State) (turn : Turn)
    (database : projection.key.database = before.scenario.owner.database)
    (sameScenario : after.scenario = before.scenario) (sameQueue : after.queued = before.queued)
    (sameMessages : after.messages = before.messages) (sameWrites : after.writes = before.writes)
    (down : after.messagePhase = .down) :
    projection.Advance before (journalCrash before after turn sameQueue) := by
  unfold journalCrash
  have rowsEffect : MessageRows before.queued .crash after.queued := by rw [sameQueue]; exact .unchanged
  apply journal_advance projection before after turn .crash rowsEffect sameMessages
  unfold MessageProjection.view
  rw [sameScenario, sameQueue, sameWrites, down]
  simp only [ite_eq_left database]
  by_cases active : projection.key.recipient = before.scenario.recipient
  · have event : projection.eventsAt (messageMicrostep before after turn .crash rowsEffect) = some .crash := by
      simp [MessageProjection.eventsAt, messageMicrostep, database, active, guard]
    simp only [event, ite_eq_left active, MessageProjection.phase]
    exact .quiet .crash (by intro id part impossible; nomatch impossible)
  · have event : projection.eventsAt (messageMicrostep before after turn .crash rowsEffect) = none := by
      have inverse : before.scenario.recipient ≠ projection.key.recipient := Ne.symm active
      simp [MessageProjection.eventsAt, messageMicrostep, database, inverse, guard]
    simp only [event, ite_eq_right active]
    exact .stutter

theorem insertMessage_advance (projection : MessageProjection) (state : State) (turn : Turn)
    (row : Storage.MessageRow) (database : projection.key.database = state.scenario.owner.database) :
    projection.Advance state (insertMessage state turn row).1 := by
  obtain ⟨scenario, phase, writes, rejected | inserted⟩ := insertMessage_journal state turn row
  · refine ⟨[], ?_, ?_⟩
    · simp [MessageProjection.events, rejected.1]
    · unfold MessageProjection.view
      rw [scenario, phase, writes, rejected.2]
      exact .empty
  · obtain ⟨entry, messages, action, _, _, owner, rows, positive, queued, noReservation, fresh⟩ := inserted
    have suffix : projection.events (insertMessage state turn row).1 =
        (projection.eventsAt entry).toList ++ projection.events state := by
      simp [MessageProjection.events, messages, Option.toList, List.filterMap_cons]
      cases projection.eventsAt entry <;> rfl
    refine ⟨(projection.eventsAt entry).toList, suffix, ?_⟩
    unfold MessageProjection.view
    rw [scenario, phase, writes, rows]
    simp only [ite_eq_left database]
    by_cases target : row.recipient = projection.key.recipient
    · have event : projection.eventsAt entry = some
          (.insert row.id.toNat (Queue.rank projection.creationTimestamps projection.creationShift row.createdAt) .confirmed) := by
        simp [MessageProjection.eventsAt, owner, database, action, target, guard]
      rw [event]
      exact MessageSegment.empty.next (MessageMove.insert projection.key projection.creationTimestamps
        projection.creationShift projection.reservationTime state.queued row _ state.writes target positive fresh queued noReservation)
    · have event : projection.eventsAt entry = none := by
        simp [MessageProjection.eventsAt, owner, database, action, target, guard]
      rw [event]
      exact MessageSegment.empty.next (MessageMove.insertOther projection.key projection.creationTimestamps
        projection.creationShift projection.reservationTime state.queued row _ state.writes target)

theorem insertMessages_advance (projection : MessageProjection) (turn : Turn)
    (rows : List Storage.MessageRow) (state : State) (effects : List Effect)
    (database : projection.key.database = state.scenario.owner.database) :
    let inserted := rows.foldl (fun (acc : State × List Effect) row =>
      let emitted := insertMessage acc.1 turn row
      (emitted.1, acc.2 ++ emitted.2)) (state, effects)
    projection.Advance state inserted.1 := by
  induction rows generalizing state effects with
  | nil => exact .refl _ _
  | cons row rest induction =>
    let inserted := insertMessage state turn row
    have same : inserted.1.scenario = state.scenario := (insertMessage_journal state turn row).1
    have nextDatabase : projection.key.database = inserted.1.scenario.owner.database := by rw [same]; exact database
    exact (insertMessage_advance projection state turn row database).trans
      (induction inserted.1 (effects ++ inserted.2) nextDatabase)

theorem MessageProjection.reachable_of_advance (projection : MessageProjection)
    {turns : List Turn} {effects : List Effect} {state : State}
    (reachable : Reachable turns effects state)
    (advance : ∀ {before turn emitted after}, step before turn emitted after →
      projection.Valid before → projection.Advance before after) : projection.Valid state := by
  induction reachable with
  | initial created => exact projection.initial created
  | extend _ transition previous => exact (advance transition previous).valid previous

theorem recordWrite_stutter (projection : MessageProjection) (state : State) (id : RequestId)
    (request : WriteRequest) (result : WriteResult)
    (sameAttempt : firstMessageEffect projection.key state.writes ⟨id, request, result⟩ = none) :
    let recorded := recordWrite state id request result
    MessageMove projection.key (projection.view state) state.writes none
      (projection.view recorded.1) recorded.1.writes := by
  exact .idleRecord sameAttempt

theorem MessageSegment.unrelatedRecords (key : RecipientKey) (view : MessageView)
    (before added : List WriteRecord)
    (unrelated : ∀ record ∈ added, ∀ addressed, record.request.target ≠ .message addressed) :
    MessageSegment key view before [] view (before ++ added) := by
  induction added generalizing before with
  | nil => simpa only [List.append_nil] using (MessageSegment.empty (key := key) (view := view) (records := before))
  | cons record rest induction =>
    have skipped : firstMessageEffect key before record = none := by
      cases destination : record.request.target with
      | message addressed => exact False.elim (unrelated record List.mem_cons_self addressed destination)
      | ordinary _ _ | permission _ _ | human => simp [firstMessageEffect, destination]
    let first := MessageSegment.empty.next (MessageMove.idleRecord (view := view) skipped)
    have later := induction (before ++ [record]) (fun item member => unrelated item (List.mem_cons_of_mem _ member))
    have combined : MessageSegment key view before [] view ((before ++ [record]) ++ rest) := first.concat later
    simpa only [List.append_assoc, List.singleton_append] using combined

theorem MessageProjection.Advance.unrelated {projection : MessageProjection} {before after : State}
    (same : projection.view after = projection.view before) (messages : after.messages = before.messages)
    (writes : List WriteRecord) (previousPrefix : after.writes = before.writes ++ writes)
    (unrelated : ∀ record ∈ writes, ∀ addressed, record.request.target ≠ .message addressed) :
    projection.Advance before after := by
  refine ⟨[], ?_, ?_⟩
  · exact projection.events_append before after [] (by simpa using messages)
  · rw [same, previousPrefix]
    exact MessageSegment.unrelatedRecords projection.key (projection.view before) before.writes writes unrelated

theorem MessageSegment.foreignRecords (key : RecipientKey) (view : MessageView)
    (before added : List WriteRecord)
    (foreign : ∀ record ∈ added, ∀ part, record.request.target = .message part → part.recipient ≠ key) :
    MessageSegment key view before [] view (before ++ added) := by
  induction added generalizing before with
  | nil => simpa only [List.append_nil] using (MessageSegment.empty (key := key) (view := view) (records := before))
  | cons record rest induction =>
    have skipped : firstMessageEffect key before record = none := by
      cases destination : record.request.target with
      | message part => simp [firstMessageEffect, destination, foreign record List.mem_cons_self part destination]
      | ordinary _ _ | permission _ _ | human => simp [firstMessageEffect, destination]
    let first := MessageSegment.empty.next (MessageMove.idleRecord (view := view) skipped)
    have later := induction (before ++ [record]) (fun item member => foreign item (List.mem_cons_of_mem _ member))
    have combined : MessageSegment key view before [] view ((before ++ [record]) ++ rest) := first.concat later
    simpa only [List.append_assoc, List.singleton_append] using combined

theorem MessageProjection.Advance.foreign {projection : MessageProjection} {before after : State}
    (beforeForeign : projection.key.database ≠ before.scenario.owner.database)
    (afterForeign : projection.key.database ≠ after.scenario.owner.database)
    (messages : List MessageMicrostep) (messagePrefix : after.messages = before.messages ++ messages)
    (unrelatedMessages : ∀ entry ∈ messages, entry.owner.database ≠ projection.key.database)
    (writes : List WriteRecord) (writePrefix : after.writes = before.writes ++ writes)
    (unrelatedWrites : ∀ record ∈ writes, ∀ part, record.request.target = .message part →
      part.recipient.database ≠ projection.key.database) : projection.Advance before after := by
  refine ⟨[], ?_, ?_⟩
  · rw [projection.events_append before after messages messagePrefix, List.nil_append]
    have erased : messages.reverse.filterMap projection.eventsAt = [] := by
      apply List.filterMap_eq_nil_iff.mpr
      intro entry member
      simp [MessageProjection.eventsAt, guard, unrelatedMessages entry (List.mem_reverse.mp member)]
    rw [erased, List.nil_append]
  · rw [writePrefix]
    simp only [MessageProjection.view, ite_eq_right beforeForeign, ite_eq_right afterForeign]
    apply MessageSegment.foreignRecords
    intro record member part target same
    exact unrelatedWrites record member part target (congrArg RecipientKey.database same)

attribute [spec_entry] messageTarget firstMessageEffect messageAttemptSeen message_count_append MessageView.ofRows
  RequestAuthority.messageObservation RequestAuthority.matches_after_inserts
  MessageProjection.view MessageProjection.view_local messageTimestampDomain messageTimestamp_covered create_projects
  MessageProjection.microstepView MessageProjection.eventsAt MessageProjection.events
  MessageProjection.events_append
  MessageSegment MessageJournal.appendSegment MessageSegment.concat MessageProjection.Valid MessageProjection.Advance
  MessageProjection.Advance.refl MessageProjection.Advance.trans MessageProjection.Advance.unrelated
  MessageProjection.Advance.frame MessageProjection.Advance.foreign
  MessageProjection.initial MessageProjection.Advance.valid MessageProjection.reachable_of_advance
  insertMessage_advance insertMessages_advance journal_advance crashJournal_advance reserveJournal_advance
  insertMessage_projects recordWrite_stutter MessageSegment.unrelatedRecords
  MessageMove MessageMove.insert MessageMove.insertOther MessageMove.reserve MessageMove.writeFirst MessageMove.writeSuffix
  MessageProjection.reserve_move MessageProjection.first_write_move MessageProjection.account_move
  MessageProjection.retire_move
  MessageMove.complete MessageMove.account MessageMove.release MessageMove.interrupt MessageMove.retire
  MessageMove.restart MessageMove.contention MessageJournal
  messaging_projection messaging_attempt_count at_most_one_message_attempt

#print axioms messaging_projection
#print axioms messaging_attempt_count
#print axioms at_most_one_message_attempt

end Runner

attribute [guide_entry] Runner.messageAttemptSeen Runner.MessageView.ofRows
  Runner.MessageProjection.view Runner.messaging_projection Runner.messaging_attempt_count
  Runner.at_most_one_message_attempt Runner.MessageMove.account Runner.MessageMove.release
  Runner.MessageMove Runner.MessageMove.reserve Runner.MessageMove.writeFirst
  Runner.MessageMove.retire Runner.MessageProjection.Advance.frame Runner.MessageSegment
  Runner.MessageJournal.appendSegment Runner.MessageProjection.Advance
  Runner.MessageProjection.reachable_of_advance Runner.MessageJournal
