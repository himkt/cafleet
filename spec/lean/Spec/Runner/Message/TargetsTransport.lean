import Spec.Runner.Message.TargetsNotification

namespace Runner.Message.Targets

private theorem abandonOutstandingStepLocal {key : RecipientKey} {state : State}
    {turn : Turn} {entry : RequestId × Request}
    (safe : At key state) (entryLocal : RequestLocal key entry.2) :
    At key (abandonOutstandingStep turn state entry) := by
  obtain ⟨id, operation⟩ := entry
  cases operation <;> try exact safe
  case ptyWrite write =>
    have recorded : At key (recordWrite state id write .possibleIO).1 :=
      recordWriteLocal safe entryLocal
    unfold abandonOutstandingStep
    dsimp only
    split <;> try exact recorded
    refine ⟨recorded.awaiting, recorded.closing, ?_, recorded.enter, recorded.occupied, recorded.writes,
      recorded.frozen⟩
    intro active present
    change (state.notification.map _) = some active at present
    cases previous : state.notification with
    | none => simp [previous] at present
    | some old =>
      have oldLocal := safe.notification old previous
      rw [previous] at present
      simp only [Option.map_some, Option.some.injEq] at present
      split at present <;> cases present <;> exact oldLocal

theorem abandonOutstandingLocal {key : RecipientKey} {state : State} {turn : Turn}
    (safe : At key state) : At key (abandonOutstanding state turn) := by
  have fold (entries : List (RequestId × Request)) (current : State)
      (currentLocal : At key current) (entriesLocal : ∀ entry ∈ entries, RequestLocal key entry.2) :
      At key (entries.foldl (abandonOutstandingStep turn) current) := by
    induction entries generalizing current with
    | nil => exact currentLocal
    | cons entry rest ih =>
      exact ih _ (abandonOutstandingStepLocal currentLocal (entriesLocal entry (.head _)))
        (fun entry found => entriesLocal entry (.tail _ found))
  exact fold state.awaiting {state with awaiting := []}
    ⟨by simp, safe.closing, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩ safe.awaiting

private theorem reopenLocal {key : RecipientKey} {state : State} {turn : Turn}
    (safe : At key state) : At key (reopen state turn).1 := by
  unfold reopen
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  have abandoned := abandonOutstandingLocal (turn := turn) safe
  have cleared (next : State) (awaiting : next.awaiting = []) (closing : next.closing = none)
      (notification : next.notification = none) (enter : next.enter = none)
      (occupied : next.occupied = none) (writes : next.writes = (abandonOutstanding state turn).writes)
      (frozen : next.frozen = none) :
      At key next := by
    refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
    · simp [awaiting]
    · simp [closing]
    · simp [notification]
    · simp [enter]
    · simp [occupied]
    · simpa only [writes] using abandoned.writes
    · simp [frozen]
  repeat' first
    | exact ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩
    | exact ⟨abandoned.awaiting, abandoned.closing, abandoned.notification, abandoned.enter,
        abandoned.occupied, abandoned.writes, abandoned.frozen⟩
    | exact cleared _ rfl rfl rfl rfl rfl rfl rfl
    | split

private theorem lateReplyLocal {key : RecipientKey} {state : State} {turn : Turn}
    {reply : Reply} {allowLiteralCompletion : Bool} (safe : At key state) :
    At key (lateReply state turn reply allowLiteralCompletion).1 := by
  unfold lateReply
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · exact safe
  rename_i absent
  have present : (reply.id, reply.request) ∈ state.awaiting := by simpa using absent
  let current := { state with awaiting := state.awaiting.filter (· != (reply.id, reply.request)) }
  have filtered : At key current := by
    refine ⟨?_, safe.closing, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩
    intro entry found
    exact safe.awaiting entry (List.mem_filter.mp found).1
  split
  · rename_i write issued
    have writeLocal : TargetLocal key write.target := by
      have issuedLocal := safe.awaiting (reply.id, reply.request) present
      simpa only [issued, RequestLocal] using issuedLocal
    have stoppedLocal (result : WriteResult) :
        At key {(recordWrite current reply.id write result).1 with transportStopped := true} := by
      have recorded := recordWriteLocal (id := reply.id) (result := result) filtered writeLocal
      exact ⟨recorded.awaiting, recorded.closing, recorded.notification, recorded.enter,
        recorded.occupied, recorded.writes, recorded.frozen⟩
    repeat' first
      | exact safe
      | exact filtered
      | exact resolveNotificationLocal filtered (safe.notification _ (by assumption)) writeLocal
      | exact resolveClosingLocal filtered (safe.closing _ (by assumption)) writeLocal
      | exact resolveEnterLocal filtered writeLocal
      | exact recordWriteLocal filtered writeLocal
      | exact humanWriteLocal (recordWriteLocal filtered writeLocal) (by assumption)
      | exact stoppedLocal _
      | split
  · exact safe

private theorem housekeepingLocal {key : RecipientKey} {state : State} {turn : Turn}
    (safe : At key state) : At key (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first
    | exact ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied, safe.writes, safe.frozen⟩
    | split

private theorem insertMessageLocal {key : RecipientKey} {state : State} {turn : Turn}
    {row : Storage.MessageRow} (safe : At key state) :
    At key (insertMessage state turn row).1 := by
  unfold insertMessage
  split <;> exact ⟨safe.awaiting, safe.closing, safe.notification, safe.enter, safe.occupied, safe.writes,
    safe.frozen⟩

private theorem foldLocal {α : Type} {key : RecipientKey}
    (items : List α) (initial : State × List Effect) (emit : State → α → State × List Effect)
    (preserves : ∀ state item, At key state → At key (emit state item).1)
    (safe : At key initial.1) :
    At key (items.foldl (fun accumulated item =>
      let emitted := emit accumulated.1 item
      (emitted.1, accumulated.2 ++ emitted.2)) initial).1 := by
  induction items generalizing initial with
  | nil => exact safe
  | cons item rest ih => exact ih _ (preserves _ item safe)

theorem prepareTransportLocal {key : RecipientKey} {state : State} {turn : Turn}
    (safe : At key state) : At key (prepareTransport state turn).1 := by
  let opened := reopen state turn
  let handled := serviceHousekeeping opened.1 turn
  let output := ingest handled.1 turn
  let initial := if observedLost output.1 turn then
    {output.1 with input := InputService.retire output.1.input} else output.1
  have handledLocal : At key handled.1 := housekeepingLocal (reopenLocal safe)
  have initialLocal : At key initial := by
    unfold initial
    split <;> exact ⟨handledLocal.awaiting, handledLocal.closing, handledLocal.notification,
      handledLocal.enter, handledLocal.occupied, handledLocal.writes, handledLocal.frozen⟩
  let inserted := turn.inserts.foldl (fun acc row =>
    let emitted := insertMessage acc.1 turn row
    (emitted.1, acc.2 ++ emitted.2)) (initial, [])
  have insertedLocal : At key inserted.1 :=
    foldLocal turn.inserts (initial, []) (fun current row => insertMessage current turn row)
      (fun _ _ currentLocal => insertMessageLocal currentLocal) initialLocal
  exact foldLocal turn.replies (inserted.1, []) (fun current reply =>
    lateReply current turn reply state.pending.isNone) (fun _ _ currentLocal => lateReplyLocal currentLocal)
    insertedLocal

attribute [spec_entry] abandonOutstandingLocal prepareTransportLocal

end Runner.Message.Targets
