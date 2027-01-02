import Spec.Runner
import Spec.Runner.QueueLemmas

namespace Runner

structure MessageView where
  rows : Messaging.Rows
  live : Messaging.Live

def MessageView.ofRows (key : RecipientKey) (rows : List Storage.MessageRow) (live : Messaging.Live) : MessageView :=
  ⟨Queue.projectedRows key.recipient rows, live⟩

structure MessageProjection where
  key : RecipientKey
  ownerGenerations : List Lifecycle.Ownership

def MessageProjection.owner (projection : MessageProjection) (actual : Lifecycle.Ownership) : Nat :=
  projection.ownerGenerations.eraseDups.idxOf actual

def MessageProjection.phase (projection : MessageProjection) (owner : Lifecycle.Ownership) :
    MessagePhase → Messaging.Live
  | .idle => .idle (projection.owner owner)
  | .reserved reservation => .planned (reservation.plan (projection.owner owner))
  | .writing reservation => .writing (reservation.plan (projection.owner owner))
  | .pending accounting => .pending
      (accounting.reservation.plan (projection.owner accounting.owner))
      accounting.completedAt
  | .fenced => .fenced
  | .down => .down

def MessageProjection.view (projection : MessageProjection) (state : State) : MessageView :=
  if projection.key.database = state.scenario.owner.database then
    let live := if projection.key.recipient = state.scenario.recipient then
      projection.phase state.scenario.owner state.messagePhase else .idle 0
    MessageView.ofRows
      projection.key state.queued live
  else ⟨fun _ => none, .idle 0⟩

theorem MessageProjection.view_local (projection : MessageProjection) (state : State)
    (database : projection.key.database = state.scenario.owner.database) :
    projection.view state = MessageView.ofRows projection.key state.queued
      (if projection.key.recipient = state.scenario.recipient then
        projection.phase state.scenario.owner state.messagePhase else .idle 0) := by
  simp only [MessageProjection.view, ite_eq_left database]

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
    return .insert row.id.toNat row.createdAt .confirmed
  guard (move.recipient == projection.key.recipient)
  let owner := projection.owner move.owner
  let plan := fun (r : Queue.Reservation) => r.plan owner
  match move.action with
  | .insert _ => none
  | .reserve r result => return .reserve (plan r) (← result.messageAck)
  | .write record =>
    match move.firstEffect with
    | some id => return .write id.toNat
    | none =>
      if let .writing _ := move.beforePhase then
        if record.request.stage == .literal && record.possiblyEffective then return .suffix
      none
  | .complete accounting =>
    let p := plan accounting.reservation
    return .complete p.id
  | .account accounting response =>
    match response.accountingDecision with
    | .retry => some .contention
    | .committed | .committedWithoutReply =>
      if move.rowsChanged then
        return .account (plan accounting.reservation)
          (if response.accountingDecision == .committed then .confirmed else .lost)
      if move.afterPhase == .fenced then some (.fence .ambiguousCommit) else none
    | .fenced _ why =>
      if move.afterPhase == .fenced then some (.fence why.messageFailure) else none
  | .release _ result =>
    if move.rowsChanged then return .release (← result.messageAck)
    if move.afterPhase == .fenced then some (.fence .failedRelease) else none
  | .interrupt _ _ result =>
    if move.rowsChanged then return .interrupted (← result.messageAck)
    if move.afterPhase == .fenced then some (.fence .ambiguousCommit) else none
  | .fence => if move.afterPhase == .fenced then some (.fence .ownerMismatch) else none
  | .crash => some .crash
  | .retire =>
    if move.rowsChanged then some (.retire .confirmed)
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
      (noAttempt : ∀ id, event ≠ .write id) :
      MessageMove key before records (some event) after records
  | idleRecord (noAttempt : firstMessageEffect key records record = none) :
      MessageMove key view records none view (records ++ [record])
  | firstWrite {before after : MessageView} {records : List WriteRecord}
      {record : WriteRecord} {id : Int} (positive : 0 < id)
      (first : firstMessageEffect key records record = some id)
      (edge : Messaging.Step key.recipient.toNat before.rows before.live (.write id.toNat) after.rows after.live) :
      MessageMove key before records (some (.write id.toNat)) after (records ++ [record])
  | laterWrite {before after : MessageView} (noAttempt : firstMessageEffect key records record = none)
      (edge : Messaging.Step key.recipient.toNat before.rows before.live .suffix after.rows after.live) :
      MessageMove key before records (some .suffix) after (records ++ [record])

inductive MessageSegment (key : RecipientKey) (start : MessageView) (writes : List WriteRecord) :
    List Messaging.Event → MessageView → List WriteRecord → Prop where
  | empty : MessageSegment key start writes [] start writes
  | next {event : Option Messaging.Event}
      (previousPrefix : MessageSegment key start writes history before records)
      (move : MessageMove key before records event after records') :
      MessageSegment key start writes (event.toList ++ history) after records'

theorem MessageSegment.concat {key : RecipientKey} {before middle after : MessageView}
    {beforeWrites middleWrites afterWrites : List WriteRecord} {firstEvents laterEvents : List Messaging.Event}
    (first : MessageSegment key before beforeWrites firstEvents middle middleWrites)
    (later : MessageSegment key middle middleWrites laterEvents after afterWrites) :
    MessageSegment key before beforeWrites (laterEvents ++ firstEvents) after afterWrites := by
  induction later with
  | empty => exact first
  | next _ move induction => simpa only [List.append_assoc] using induction.next move

theorem MessageMove.insert (key : RecipientKey)
    (rows : List Storage.MessageRow) (row : Storage.MessageRow) (live : Messaging.Live) (records : List WriteRecord)
    (recipient : row.recipient = key.recipient) (positive : 0 < row.id)
    (fresh : ∀ old ∈ rows, old.id ≠ row.id) (queued : row.status = "queued") (unreserved : row.previewReservedAt = none) :
    MessageMove key (MessageView.ofRows key rows live) records
      (some (.insert row.id.toNat row.createdAt .confirmed))
      (MessageView.ofRows key (rows ++ [row]) live) records := by
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [← recipient, Queue.projected_insert rows row positive fresh queued unreserved]
    apply Messaging.Step.insert
    apply Queue.projected_missing
    have cast := Int.toNat_of_nonneg (Int.le_of_lt positive)
    simpa only [cast] using fresh
  · intro id impossible
    nomatch impossible

theorem MessageMove.insertOther (key : RecipientKey) (rows : List Storage.MessageRow) (row : Storage.MessageRow)
    (live : Messaging.Live) (records : List WriteRecord) (other : row.recipient ≠ key.recipient) :
    MessageMove key (MessageView.ofRows key rows live) records none
      (MessageView.ofRows key (rows ++ [row]) live) records := by
  unfold MessageView.ofRows
  rw [Queue.projected_insert_other rows row other]
  exact .stutter

theorem MessageMove.reserve (key : RecipientKey) (owner : Nat) (records : List WriteRecord)
    (r : Queue.Reservation) (observation : Messaging.Observation) (ack : Messaging.Ack)
    {rows after : List Storage.MessageRow} (target : r.recipient = key.recipient)
    (owns : observation.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (committed : Queue.reserve rows r = .ok after) :
    MessageMove key (MessageView.ofRows key rows (.idle owner)) records
      (some (.reserve (r.plan owner) ack))
      (MessageView.ofRows key after (ack.resume (.planned (r.plan owner)))) records := by
  obtain ⟨timestamp, head, empty, installed⟩ :=
    Queue.reserve_projects owner r snapshot committed
  apply MessageMove.quiet
  · simp only [MessageView.ofRows, ← target]
    rw [installed]
    exact .reserve (t := timestamp) head empty rfl owns
  · intro id impossible
    nomatch impossible

private theorem reservationMatches (key : RecipientKey) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    {rows : List Storage.MessageRow} (target : r.recipient = key.recipient)
    (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (validated : Queue.validate rows r = .ok ()) :
    ∃ timestamp, Messaging.Matches key.recipient.toNat
      (Queue.projectedRows key.recipient rows) (r.plan owner) timestamp obs := by
  obtain ⟨time, head, row⟩ := Queue.validate_projects owner r snapshot validated
  exact ⟨time, congrArg Int.toNat target, owns, target ▸ row, target ▸ head⟩

def RequestAuthority.messageObservation (authority : RequestAuthority) (projection : MessageProjection) :
    Messaging.Observation :=
  ⟨projection.owner authority.owner, authority.observedOwner == .verified authority.owner,
    authority.paneLocked, false, false⟩

theorem RequestAuthority.matches_after_inserts (projection : MessageProjection) (authority : RequestAuthority)
    (checked : ValidatedPreview authority.owner authority.observedOwner authority.paneLocked) (before : State)
    (previousPrefix : ∃ inserted, before.queued = checked.rows ++ inserted)
    (target : checked.reservation.recipient = projection.key.recipient) :
    ∃ timestamp, Messaging.Matches projection.key.recipient.toNat
      (Queue.projectedRows projection.key.recipient before.queued)
      (checked.reservation.plan (projection.owner authority.owner))
      timestamp (authority.messageObservation projection) := by
  obtain ⟨inserted, sameRows⟩ := previousPrefix
  have validated : Queue.validate before.queued checked.reservation = .ok () := by
    rw [sameRows]
    exact Queue.validate_append inserted checked.reservation checked.validated
  have owns : (authority.messageObservation projection).owns (projection.owner authority.owner) := by
    simp [RequestAuthority.messageObservation, Messaging.Observation.owns, checked.verified, checked.exclusive]
  exact reservationMatches projection.key (projection.owner authority.owner) checked.reservation (authority.messageObservation projection)
    target owns (before.queueSnapshot _) validated

theorem MessageMove.complete (key : RecipientKey) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (completedAt : String) {rows : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (validated : Queue.validate rows r = .ok ()) :
    MessageMove key (MessageView.ofRows key rows (.writing (r.plan owner))) records
      (some (.complete r.id.toNat))
      (MessageView.ofRows key rows (.pending (r.plan owner) completedAt)) records := by
  obtain ⟨_, matched⟩ := reservationMatches key owner r obs target owns snapshot validated
  exact .quiet (.complete matched) (by intro id impossible; nomatch impossible)

theorem MessageMove.account (key : RecipientKey) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (completedAt : String) (ack : Messaging.Ack)
    {rows after : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (validated : Queue.validate rows r = .ok ()) (committed : Queue.complete rows r completedAt = .ok after) :
    let plan := r.plan owner
    MessageMove key (MessageView.ofRows key rows (.pending plan completedAt)) records
      (some (.account plan ack)) (MessageView.ofRows key after (ack.resume (.idle owner))) records := by
  obtain ⟨time, matched⟩ := reservationMatches key owner r obs target owns snapshot validated
  obtain ⟨storedCreation, previous, replaced⟩ := Queue.complete_projects owner r completedAt snapshot committed
  have equality := congrArg Messaging.Row.createdAt (Option.some.inj (matched.row.symm.trans (target ▸ previous)))
  change time = storedCreation at equality
  subst storedCreation
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [target] at replaced
    rw [replaced]
    exact .final matched
  · intro id impossible
    nomatch impossible

theorem MessageMove.retire (key : RecipientKey) (obs : Messaging.Observation) (ack : Messaging.Ack)
    (live : Messaging.Live) {rows after : List Storage.MessageRow} {records : List WriteRecord}
    {id : Int} {attempt : Option Queue.Attempt} (verified : obs.ownerVerified = true)
    (exclusive : obs.exclusive = true) (snapshot : Queue.Snapshot rows key.recipient)
    (committed : Queue.retire rows key.recipient attempt = .ok (after, some id)) :
    MessageMove key (MessageView.ofRows key rows live) records (some (.retire ack))
      (MessageView.ofRows key after .down) records := by
  obtain ⟨_, _, selected, retired⟩ := Queue.retire_projects snapshot committed
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [retired]
    exact .retire verified exclusive selected
  · intro i impossible
    nomatch impossible

theorem MessageMove.release (key : RecipientKey) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (ack : Messaging.Ack) {rows after : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (zero : obs.zeroBytes = true)
    (snapshot : Queue.Snapshot rows r.recipient)
    (validated : Queue.validate rows r = .ok ()) (committed : Queue.release rows r = .ok after) :
    MessageMove key (MessageView.ofRows key rows (.planned (r.plan owner))) records
      (some (.release ack)) (MessageView.ofRows key after (ack.resume (.idle owner))) records := by
  obtain ⟨time, matched⟩ := reservationMatches key owner r obs target owns snapshot validated
  obtain ⟨storedCreation, previous, replaced⟩ := Queue.stop_projects owner r none snapshot committed
  have equality := congrArg Messaging.Row.createdAt (Option.some.inj (matched.row.symm.trans (target ▸ previous)))
  change time = storedCreation at equality
  subst storedCreation
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [target] at replaced
    rw [replaced]
    exact .release matched zero
  · intro message impossible
    nomatch impossible

theorem MessageMove.interrupt (key : RecipientKey) (owner : Nat) (r : Queue.Reservation) (obs : Messaging.Observation)
    (attemptedAt : String) (ack : Messaging.Ack)
    {rows after : List Storage.MessageRow} {records : List WriteRecord}
    (target : r.recipient = key.recipient) (owns : obs.owns owner) (snapshot : Queue.Snapshot rows r.recipient)
    (validated : Queue.validate rows r = .ok ()) (committed : Queue.uncertain rows r attemptedAt = .ok after) :
    MessageMove key (MessageView.ofRows key rows (.writing (r.plan owner))) records
      (some (.interrupted ack)) (MessageView.ofRows key after (ack.resume (.idle owner))) records := by
  obtain ⟨time, matched⟩ := reservationMatches key owner r obs target owns snapshot validated
  obtain ⟨storedCreation, previous, replaced⟩ := Queue.stop_projects owner r (some attemptedAt) snapshot committed
  have equality := congrArg Messaging.Row.createdAt (Option.some.inj (matched.row.symm.trans (target ▸ previous)))
  change time = storedCreation at equality
  subst storedCreation
  apply MessageMove.quiet
  · simp only [MessageView.ofRows]
    rw [target] at replaced
    rw [replaced]
    exact .interrupted matched
  · intro message impossible
    nomatch impossible

theorem MessageMove.restart (key : RecipientKey) (owner : Nat) (obs : Messaging.Observation) (rows : List Storage.MessageRow)
    (records : List WriteRecord) (owns : obs.owns owner)
    (clean : ∀ row ∈ Messaging.sqlQueue key.recipient rows, row.previewReservedAt = none) :
    MessageMove key (MessageView.ofRows key rows .down) records (some .restart)
      (MessageView.ofRows key rows (.idle owner)) records := by
  exact .quiet (.restart owns (Queue.clean_projects rows key.recipient clean))
    (by intro id impossible; nomatch impossible)

theorem MessageMove.contention (key : RecipientKey) (rows : Messaging.Rows) (plan : Messaging.Plan)
    (completedAt : String) (records : List WriteRecord) (observation : Messaging.Observation)
    (rolledBack : observation.rollbackConfirmed = true) :
    let view : MessageView := ⟨rows, .pending plan completedAt⟩
    MessageMove key view records (some .contention) view records := by
  exact .quiet (.contention rolledBack) (by intro id impossible; nomatch impossible)

theorem messaging_projection {key : RecipientKey} {history : List Messaging.Event}
    {view : MessageView} {records : List WriteRecord} {owner : Nat}
    (segment : MessageSegment key ⟨fun _ => none, .idle owner⟩ [] history view records) :
    Messaging.Reachable key.recipient.toNat history view.rows view.live := by
  induction segment with
  | empty => exact .initial
  | next _ transition reachable =>
    cases transition with
    | stutter | idleRecord => exact reachable
    | quiet edge _ | firstWrite _ _ edge | laterWrite _ edge => exact reachable.step edge

private theorem attempts_cons_quiet (event : Messaging.Event) (history : List Messaging.Event) (id : Nat)
    (quiet : ∀ i, event ≠ .write i) :
    Messaging.attempts id (event :: history) = Messaging.attempts id history := by
  cases event <;> try rfl
  exact False.elim (quiet _ rfl)

theorem messaging_attempt_count {key : RecipientKey} {history : List Messaging.Event}
    {view : MessageView} {records : List WriteRecord} {owner : Nat}
    (segment : MessageSegment key ⟨fun _ => none, .idle owner⟩ [] history view records)
    (id : Int) (positive : 0 < id) :
    countAttempts (messageTarget key id) records = Messaging.attempts id.toNat history := by
  induction segment with
  | empty => rfl
  | next _ transition count =>
    cases transition with
    | stutter => exact count
    | quiet _ quiet => simpa [attempts_cons_quiet _ _ _ quiet] using count
    | idleRecord none | laterWrite none _ => rw [message_count_append, none]; simpa [Messaging.attempts] using count
    | @firstWrite _ _ _ _ writtenId writtenPositive first _ =>
      rw [message_count_append, first, count]
      have same : id.toNat = writtenId.toNat ↔ id = writtenId := by omega
      simp only [Option.toList_some, List.singleton_append, Messaging.attempts,
        Option.some.injEq, same]
      by_cases equal : id = writtenId
      · subst writtenId
        simp
      · simp [equal, Ne.symm equal]

def MessageProjection.Valid (projection : MessageProjection) (state : State) : Prop :=
  ∃ owner, MessageSegment projection.key ⟨fun _ => none, .idle owner⟩ []
    (projection.events state) (projection.view state) state.writes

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
  obtain ⟨_, _, rfl⟩ := create_eq created
  unfold MessageProjection.Valid MessageProjection.view
  dsimp only
  split
  · split
    · exact ⟨projection.owner scenario.owner, .empty⟩
    · exact ⟨0, .empty⟩
  · exact ⟨0, .empty⟩

theorem MessageProjection.Advance.valid {projection : MessageProjection} {before after : State}
    (advance : projection.Advance before after) (prior : projection.Valid before) : projection.Valid after := by
  obtain ⟨suffix, events, moves⟩ := advance.advanceSegment
  unfold MessageProjection.Valid
  rw [events]
  obtain ⟨owner, prefixMoves⟩ := prior
  exact ⟨owner, prefixMoves.concat moves⟩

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
    (committed : Queue.reserve before.queued r = .ok after.queued) (persisted : result.didCommit = true) :
    projection.Advance before (journal before after turn (.reserve r result) (.reserved persisted committed)) := by
  let rowEffect : MessageRows before.queued (.reserve r result) after.queued := .reserved persisted committed
  apply journal_advance projection before after turn (.reserve r result) rowEffect sameMessages
  let owner := projection.owner before.scenario.owner
  let observation : Messaging.Observation := ⟨owner, turn.owner == .verified before.scenario.owner,
    turn.paneLocked, false, false⟩
  have owns : observation.owns owner := by simp [observation, Messaging.Observation.owns, verified, locked]
  have reserved := MessageMove.reserve projection.key owner before.writes r observation
    (if result = .committed then .confirmed else .lost) (recipient.trans localRecipient) owns
    (before.queueSnapshot _) committed
  cases result with
  | rolledBack | contention | failed => simp [TransactionResult.didCommit] at persisted
  | committed =>
    simpa [MessageProjection.view, MessageProjection.phase, MessageProjection.eventsAt, messageMicrostep,
      TransactionResult.messageAck, guard, database, localRecipient, sameScenario, sameWrites,
      idle, phase, owner, Messaging.Ack.resume] using reserved
  | lostReply durable =>
    cases durable with
    | false => simp [TransactionResult.didCommit] at persisted
    | true =>
      simpa [MessageProjection.view, MessageProjection.phase, MessageProjection.eventsAt, messageMicrostep,
        TransactionResult.messageAck, guard, database, localRecipient, sameScenario, sameWrites,
        idle, phase, owner, Messaging.Ack.resume] using reserved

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
    exact .quiet .crash (by intro id impossible; nomatch impossible)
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
  · obtain ⟨entry, messages, action, owner, rows, positive, queued, noReservation, fresh⟩ := inserted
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
          (.insert row.id.toNat row.createdAt .confirmed) := by
        simp [MessageProjection.eventsAt, owner, database, action, target, guard]
      rw [event]
      exact MessageSegment.empty.next (MessageMove.insert projection.key state.queued row _ state.writes target positive fresh queued noReservation)
    · have event : projection.eventsAt entry = none := by
        simp [MessageProjection.eventsAt, owner, database, action, target, guard]
      rw [event]
      exact MessageSegment.empty.next (MessageMove.insertOther projection.key state.queued row _ state.writes target)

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

theorem recordWrite_stutter (projection : MessageProjection) (state : State) (id : RequestId)
    (request : WriteRequest) (result : WriteResult)
    (sameAttempt : firstMessageEffect projection.key state.writes ⟨id, request, result⟩ = none) :
    let recorded := recordWrite state id request result
    MessageMove projection.key (projection.view state) state.writes none
      (projection.view recorded.1) recorded.1.writes := by
  exact .idleRecord sameAttempt

theorem MessageSegment.foreignRecords (key : RecipientKey) (view : MessageView)
    (before added : List WriteRecord)
    (foreign : ∀ record ∈ added, ∀ notificationDestination, record.request.target = .message notificationDestination → notificationDestination.key ≠ key) :
    MessageSegment key view before [] view (before ++ added) := by
  induction added generalizing before with
  | nil => simpa only [List.append_nil] using (MessageSegment.empty (key := key) (start := view) (writes := before))
  | cons record rest induction =>
    have skipped : firstMessageEffect key before record = none := by
      cases destination : record.request.target with
      | message notificationDestination => simp [firstMessageEffect, destination, foreign record List.mem_cons_self notificationDestination destination]
      | ordinary _ _ | permission _ _ | human => simp [firstMessageEffect, destination]
    let first := MessageSegment.empty.next (MessageMove.idleRecord (view := view) skipped)
    have later := induction (before ++ [record]) (fun item member => foreign item (List.mem_cons_of_mem _ member))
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
    apply MessageSegment.foreignRecords
    intro record member addressed target
    exact False.elim (unrelated record member addressed target)

theorem MessageProjection.Advance.foreign {projection : MessageProjection} {before after : State}
    (beforeForeign : projection.key.database ≠ before.scenario.owner.database)
    (afterForeign : projection.key.database ≠ after.scenario.owner.database)
    (messages : List MessageMicrostep) (messagePrefix : after.messages = before.messages ++ messages)
    (unrelatedMessages : ∀ entry ∈ messages, entry.owner.database ≠ projection.key.database)
    (writes : List WriteRecord) (writePrefix : after.writes = before.writes ++ writes)
    (unrelatedWrites : ∀ record ∈ writes, ∀ notificationDestination, record.request.target = .message notificationDestination →
      notificationDestination.key.database ≠ projection.key.database) : projection.Advance before after := by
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
    intro record member notificationDestination target same
    exact unrelatedWrites record member notificationDestination target (congrArg RecipientKey.database same)

attribute [spec_entry] MessageView.ofRows
  RequestAuthority.messageObservation RequestAuthority.matches_after_inserts
  MessageProjection.view MessageProjection.view_local
  MessageProjection.eventsAt MessageProjection.events
  MessageProjection.events_append
  MessageSegment MessageSegment.concat MessageProjection.Valid MessageProjection.Advance
  MessageProjection.Advance.refl MessageProjection.Advance.trans MessageProjection.Advance.unrelated
  MessageProjection.Advance.frame MessageProjection.Advance.foreign
  MessageProjection.initial MessageProjection.Advance.valid
  insertMessage_advance insertMessages_advance journal_advance crashJournal_advance reserveJournal_advance
  recordWrite_stutter
  MessageMove MessageMove.insert MessageMove.insertOther MessageMove.reserve
  MessageMove.complete MessageMove.account MessageMove.release MessageMove.interrupt MessageMove.retire
  MessageMove.restart MessageMove.contention
  messaging_projection messaging_attempt_count

#print axioms messaging_projection
#print axioms messaging_attempt_count
end Runner
