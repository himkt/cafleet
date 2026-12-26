import Spec.Runner

namespace Runner

open Storage (MessageRow)

@[spec_entry] def insertionTimestampDomain (turns : List Turn) : List String :=
  turns.flatMap fun turn => turn.inserts.map (·.createdAt)

@[spec_entry] def recipientTimestamps (recipient : Int) (turns : List Turn) : List String :=
  turns.flatMap fun turn => (turn.inserts.filter (·.recipient == recipient)).map (·.createdAt)

theorem recipientTimestamps_of_insert {turns : List Turn} {turn : Turn} {row : MessageRow} {recipient : Int}
    (occurred : turn ∈ turns) (offered : row ∈ turn.inserts) (matching : row.recipient = recipient) :
    row.createdAt ∈ recipientTimestamps recipient turns :=
  List.mem_flatMap.mpr ⟨turn, occurred,
    List.mem_map_of_mem (List.mem_filter.mpr ⟨offered, by simp [matching]⟩)⟩

abbrev CreationCovered (timestamps : List String) (rows : List MessageRow) : Prop :=
  ∀ row ∈ rows, row.createdAt ∈ timestamps

abbrev RecipientCreationCovered (recipient : Int) (timestamps : List String) (rows : List MessageRow) : Prop :=
  CreationCovered timestamps (Messaging.sqlQueue recipient rows)

private inductive CreationScope where
  | all
  | recipient (recipient : Int)
  | queue (recipient : Int)

private def CreationScope.includes (scope : CreationScope) (row : MessageRow) : Prop :=
  match scope with
  | .all => True
  | .recipient key => row.recipient = key
  | .queue key => row.recipient = key ∧ row.status = "queued"

private abbrev ScopedCoverage (scope : CreationScope) (timestamps : List String) (rows : List MessageRow) : Prop :=
  ∀ row ∈ rows, scope.includes row → row.createdAt ∈ timestamps

private theorem allCoverage_iff {timestamps : List String} {rows : List MessageRow} :
    ScopedCoverage .all timestamps rows ↔ CreationCovered timestamps rows :=
  ⟨fun covered row member => covered row member trivial, fun covered row member _ => covered row member⟩

private theorem recipientCoverage_iff {recipient : Int} {timestamps : List String} {rows : List MessageRow} :
    ScopedCoverage (.queue recipient) timestamps rows ↔ RecipientCreationCovered recipient timestamps rows := by
  constructor
  · intro covered row member
    obtain ⟨raw, selected⟩ := List.mem_filter.mp member
    exact covered row raw (by simpa [CreationScope.includes, Messaging.queuedFor] using selected)
  · intro covered row member selected
    exact covered row (List.mem_filter.mpr ⟨member, by simpa [CreationScope.includes, Messaging.queuedFor] using selected⟩)

private theorem rawRecipientCoverage_iff {recipient : Int} {timestamps : List String} {rows : List MessageRow} :
    ScopedCoverage (.recipient recipient) timestamps rows ↔
      CreationCovered timestamps (rows.filter (·.recipient == recipient)) := by
  constructor
  · intro covered row member
    obtain ⟨raw, selected⟩ := List.mem_filter.mp member
    exact covered row raw (by simpa [CreationScope.includes] using selected)
  · intro covered row member selected
    exact covered row (List.mem_filter.mpr ⟨member, by simpa [CreationScope.includes] using selected⟩)

private theorem CreationCovered.mono {first second : List String} {rows : List MessageRow}
    (covered : CreationCovered first rows) (included : first ⊆ second) : CreationCovered second rows :=
  fun row member => included (covered row member)

private theorem coveredReplace {timestamps : List String} {rows : List MessageRow}
    {original replacement : MessageRow} (covered : ScopedCoverage scope timestamps rows)
    (originalMember : original ∈ rows) (originalQueued : original.status = "queued")
    (recipient : replacement.recipient = original.recipient) (createdAt : replacement.createdAt = original.createdAt) :
    ScopedCoverage scope timestamps (Queue.replace rows replacement) := by
  intro row member
  obtain ⟨old, present, rfl⟩ := List.mem_map.mp member
  split
  · intro selected
    rw [createdAt]
    apply covered original originalMember
    cases scope with
    | all => trivial
    | recipient key => simpa [CreationScope.includes, recipient] using selected
    | queue key =>
      change replacement.recipient = key ∧ replacement.status = "queued" at selected
      exact ⟨recipient.symm.trans selected.1, originalQueued⟩
  · exact covered old present

private theorem sqlHeadMember {rows : List MessageRow} {recipient : Int} {row : MessageRow}
    (selected : Messaging.sqlHead recipient rows = some row) : row ∈ rows ∧ row.status = "queued" := by
  have facts := Messaging.sqlHead_agrees recipient rows
  rw [selected] at facts
  obtain ⟨member, queuedFor⟩ := List.mem_filter.mp facts.1
  have queued : row.recipient = recipient ∧ row.status = "queued" := by
    simpa [Messaging.queuedFor] using queuedFor
  exact ⟨member, queued.2⟩

private theorem expectedMember {rows : List MessageRow} {r : Queue.Reservation} {row : MessageRow}
    (selected : Queue.expected rows r = .ok row) : row ∈ rows ∧ row.status = "queued" := by
  unfold Queue.expected at selected
  cases head : Messaging.sqlHead r.recipient rows with
  | none => rw [head] at selected; cases selected
  | some prior =>
    rw [head] at selected
    by_cases matching : Queue.matchesReservation r prior
    · simp only [matching, ite_true] at selected
      change Except.ok prior = Except.ok row at selected
      cases selected
      exact sqlHeadMember head
    · simp only [matching] at selected
      cases selected

private theorem coverageReserve {timestamps : List String} {rows after : List MessageRow}
    {r : Queue.Reservation} (changeRows : Queue.reserve rows r = .ok after)
    (covered : ScopedCoverage scope timestamps rows) : ScopedCoverage scope timestamps after := by
  cases progress : Queue.checkProgress r true with
  | error _ => simp only [Queue.reserve, progress] at changeRows; nomatch changeRows
  | ok _ =>
    cases head : Messaging.sqlHead r.recipient rows with
    | none => simp only [Queue.reserve, progress, head] at changeRows; nomatch changeRows
    | some row =>
      by_cases changed : (row.id != r.id || row.previewTotal != 0 || row.previewWritten != 0) = true
      · simp only [Queue.reserve, progress, head, changed, ite_true] at changeRows
        nomatch changeRows
      · simp only [Queue.reserve, progress, head, changed] at changeRows
        let replacement := { row with previewTotal := r.total, previewReservedAt := some r.reservedAt }
        change Except.ok (Queue.replace rows replacement) = Except.ok after at changeRows
        rw [← Except.ok.inj changeRows]
        exact coveredReplace covered (sqlHeadMember head).1 (sqlHeadMember head).2 rfl rfl

private theorem coverageRelease {timestamps : List String} {rows after : List MessageRow}
    {r : Queue.Reservation} (changeRows : Queue.release rows r = .ok after)
    (covered : ScopedCoverage scope timestamps rows) : ScopedCoverage scope timestamps after := by
  cases progress : Queue.checkProgress r true with
  | error _ => simp only [Queue.release, progress] at changeRows; nomatch changeRows
  | ok _ =>
    cases head : Queue.expected rows r with
    | error _ => simp only [Queue.release, progress, head] at changeRows; nomatch changeRows
    | ok row =>
      simp only [Queue.release, progress, head] at changeRows
      change Except.ok (Queue.replace rows (Queue.clear row)) = Except.ok after at changeRows
      rw [← Except.ok.inj changeRows]
      exact coveredReplace covered (expectedMember head).1 (expectedMember head).2 rfl rfl

private theorem coverageComplete {timestamps : List String} {rows after : List MessageRow}
    {r : Queue.Reservation} {completedAt : String} (changeRows : Queue.complete rows r completedAt = .ok after)
    (covered : ScopedCoverage scope timestamps rows) : ScopedCoverage scope timestamps after := by
  cases progress : Queue.checkProgress r false with
  | error _ => simp only [Queue.complete, progress] at changeRows; nomatch changeRows
  | ok _ =>
    cases head : Queue.expected rows r with
    | error _ => simp only [Queue.complete, progress, head] at changeRows; nomatch changeRows
    | ok row =>
      simp only [Queue.complete, progress, head] at changeRows
      change Except.ok (Queue.replace rows (if r.written + 1 == r.total then Queue.settle row .sent completedAt
        else { row with previewWritten := r.written + 1 })) = Except.ok after at changeRows
      rw [← Except.ok.inj changeRows]
      apply coveredReplace covered (expectedMember head).1 (expectedMember head).2
      all_goals split <;> rfl

private theorem coverageUncertain {timestamps : List String} {rows after : List MessageRow}
    {r : Queue.Reservation} {attemptedAt : String} (changeRows : Queue.uncertain rows r attemptedAt = .ok after)
    (covered : ScopedCoverage scope timestamps rows) : ScopedCoverage scope timestamps after := by
  cases progress : Queue.checkProgress r false with
  | error _ => simp only [Queue.uncertain, progress] at changeRows; nomatch changeRows
  | ok _ =>
    cases head : Queue.expected rows r with
    | error _ => simp only [Queue.uncertain, progress, head] at changeRows; nomatch changeRows
    | ok row =>
      simp only [Queue.uncertain, progress, head] at changeRows
      change Except.ok (Queue.replace rows (Queue.settle row .uncertain attemptedAt)) = Except.ok after at changeRows
      rw [← Except.ok.inj changeRows]
      exact coveredReplace covered (expectedMember head).1 (expectedMember head).2 rfl rfl

private theorem coverageRetire {timestamps : List String} {rows after : List MessageRow}
    {recipient : Int} {attempt : Option Queue.Attempt} {id : Option Int}
    (changeRows : Queue.retire rows recipient attempt = .ok (after, id))
    (covered : ScopedCoverage scope timestamps rows) : ScopedCoverage scope timestamps after := by
  cases found : rows.find? (fun row => Messaging.queuedFor recipient row && 0 < row.previewTotal) with
  | none =>
    simp only [Queue.retire, found] at changeRows
    change Except.ok (rows, none) = Except.ok (after, id) at changeRows
    have same : rows = after := congrArg Prod.fst (Except.ok.inj changeRows)
    exact same ▸ covered
  | some row =>
    cases reserved : row.previewReservedAt with
    | none => simp only [Queue.retire, found, reserved] at changeRows; nomatch changeRows
    | some stamp =>
      simp only [Queue.retire, found, reserved] at changeRows
      let time := ((attempt.filter (fun a => Queue.matchesReservation a.reservation row)).map (·.attemptedAt)).getD stamp
      change Except.ok (Queue.replace rows (Queue.settle row .uncertain time), some row.id) =
        Except.ok (after, id) at changeRows
      have same : Queue.replace rows (Queue.settle row .uncertain time) = after :=
        congrArg Prod.fst (Except.ok.inj changeRows)
      rw [← same]
      have selected : (row.recipient = recipient ∧ row.status = "queued") ∧ 0 < row.previewTotal := by
        simpa [Messaging.queuedFor] using List.find?_some found
      exact coveredReplace covered (List.mem_of_find?_eq_some found) selected.1.2 rfl rfl

private theorem MessageRows.scopedCreationCovered {timestamps : List String}
    {before after : List MessageRow} {action : MessageAction} (rows : MessageRows before action after)
    (previous : ScopedCoverage scope timestamps before)
    (inserted : ∀ row, action = .insert row → scope.includes row → row.createdAt ∈ timestamps) :
    ScopedCoverage scope timestamps after := by
  cases rows with
  | unchanged => exact previous
  | inserted =>
    intro row member selected
    rcases List.mem_append.mp member with old | added
    · exact previous row old selected
    · have same := List.mem_singleton.mp added
      subst row
      exact inserted _ rfl selected
  | reserved _ updated => exact coverageReserve updated previous
  | accounted _ updated => exact coverageComplete updated previous
  | released _ updated => exact coverageRelease updated previous
  | interrupted _ updated => exact coverageUncertain updated previous
  | retired updated => exact coverageRetire updated previous

@[spec_entry] theorem MessageRows.creationCovered {timestamps : List String}
    {before after : List MessageRow} {action : MessageAction} (rows : MessageRows before action after)
    (previous : CreationCovered timestamps before)
    (inserted : ∀ row, action = .insert row → row.createdAt ∈ timestamps) : CreationCovered timestamps after :=
  allCoverage_iff.mp (rows.scopedCreationCovered (allCoverage_iff.mpr previous) (fun row same _ => inserted row same))

@[spec_entry] theorem MessageRows.creationCoveredRecipient {recipient : Int} {timestamps : List String}
    {before after : List MessageRow} {action : MessageAction} (rows : MessageRows before action after)
    (previous : RecipientCreationCovered recipient timestamps before)
    (inserted : ∀ row, action = .insert row → row.recipient = recipient → row.status = "queued" → row.createdAt ∈ timestamps) :
    RecipientCreationCovered recipient timestamps after :=
  recipientCoverage_iff.mp (rows.scopedCreationCovered (recipientCoverage_iff.mpr previous)
    (fun row same selected => inserted row same selected.1 selected.2))

@[spec_entry] theorem MessageRows.creationCoveredRawRecipient {recipient : Int} {timestamps : List String}
    {before after : List MessageRow} {action : MessageAction} (rows : MessageRows before action after)
    (previous : CreationCovered timestamps (before.filter (·.recipient == recipient)))
    (inserted : ∀ row, action = .insert row → row.recipient = recipient → row.createdAt ∈ timestamps) :
    CreationCovered timestamps (after.filter (·.recipient == recipient)) :=
  rawRecipientCoverage_iff.mp (rows.scopedCreationCovered (rawRecipientCoverage_iff.mpr previous) inserted)

private theorem ScopedCoverage.agree {timestamps : List String} {before after : State}
    (previous : ScopedCoverage scope timestamps before.queued) (same : after.queued = before.queued) :
    ScopedCoverage scope timestamps after.queued := same.symm ▸ previous

private theorem accountCovered (state : State) (pending : Accounting) (reply : Response)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (applyAccounting state pending reply).1.queued :=
  (applyAccounting_rowEffect state pending reply).scopedCreationCovered previous (by intros; contradiction)

private theorem journalCovered {timestamps : List String} {before after : State} {turn : Turn} {action : MessageAction}
    {rows : MessageRows before.queued action after.queued} (previous : ScopedCoverage scope timestamps before.queued)
    (noninsert : ∀ row, action ≠ .insert row) :
    ScopedCoverage scope timestamps (journal before after turn action rows).queued :=
  rows.scopedCreationCovered previous (fun row same _ => False.elim (noninsert row same))

private theorem completionCovered (state : State) (turn : Turn) (active : Notification) (part : MessagePart)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (completeNotification state turn active part).1.queued := by
  unfold completeNotification
  dsimp only
  split
  · exact accountCovered _ _ _ previous
  · exact previous

set_option maxRecDepth 4096 in
set_option maxHeartbeats 2400000 in
private theorem stopCovered (state : State) (turn : Turn) (active : Notification) (unknown : Bool)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (stopNotification state turn active unknown).1.queued := by
  unfold stopNotification
  rw [Id.run]
  dsimp only
  by_cases lost : (!state.owns turn || turn.shutdown) = true
  · rw [ite_eq_left lost]
    exact previous
  rw [ite_eq_right lost]
  by_cases partialKnown : (!(unknown || active.effective) && decide (active.reservation.written > 0)) = true
  · rw [ite_eq_left partialKnown]
    exact previous
  rw [ite_eq_right partialKnown]
  let attempt := if unknown || active.effective then active.attemptedAt else none
  by_cases missing : ((unknown || active.effective) && attempt.isNone) = true
  · rw [ite_eq_left missing]
    exact previous
  rw [ite_eq_right missing]
  let planned := match attempt with
    | some stamp => (Request.uncertain state.scenario.owner active.reservation stamp,
      Queue.uncertain state.queued active.reservation stamp)
    | none => (.release state.scenario.owner active.reservation, Queue.release state.queued active.reservation)
  have branch {condition : Prop} [Decidable condition] {yes no : State × List Effect}
      (left : ScopedCoverage scope timestamps yes.1.queued)
      (right : ScopedCoverage scope timestamps no.1.queued) :
      ScopedCoverage scope timestamps (if condition then yes else no).1.queued := by
    split <;> assumption
  apply branch
  · exact previous
  have finish (next : State) (success : List Effect) (failure : String → List Effect)
      (covered : ScopedCoverage scope timestamps next.queued) :
      ScopedCoverage scope timestamps (match closeInterrupted active.write turn.now unknown with
        | .ok closing => ({ next with closing }, success)
        | .error cause => (journalCrash next {next with status := .completed 1} turn, failure cause)).1.queued := by
    split <;> exact covered
  apply finish
  have occupied (next : State) (covered : ScopedCoverage scope timestamps next.queued) :
      ScopedCoverage scope timestamps (if unknown || active.effective then
        match active.write.target with
        | .message part => { next with occupied := some { part }, enter := none }
        | _ => next
      else next).queued := by
    split
    · split <;> exact covered
    · exact covered
  apply occupied
  let sent := request state turn planned.1
  let result := match sent.response with | .storage result => result | _ => TransactionResult.failed
  let action := match attempt with
    | some stamp => MessageAction.interrupt active.reservation stamp result
    | none => MessageAction.release active.reservation result
  have noninsert (stamp : Option String) (row : MessageRow) :
      (match stamp with
      | some atTime => MessageAction.interrupt active.reservation atTime result
      | none => MessageAction.release active.reservation result) ≠ .insert row := by
    cases stamp <;> simp
  exact journalCovered (before := sent.state) (turn := turn) (action := action) previous (noninsert attempt)

private theorem resolveNotificationCovered (state : State) (turn : Turn) (active : Notification)
    (id : RequestId) (write : WriteRequest) (result : WriteResult)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (resolveNotificationWrite state turn active id write result).1.queued := by
  unfold resolveNotificationWrite
  split
  · exact previous
  · dsimp only
    split
    · exact completionCovered _ _ _ _ previous
    · exact previous
  · exact stopCovered _ _ _ _ previous
  · exact stopCovered _ _ _ _ previous

private theorem advanceNotificationCovered (state : State) (turn : Turn) (active : Notification)
    (echoChecked : Bool) (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (advanceNotification state turn active echoChecked).1.queued := by
  have issue (updated : Notification) (preview : ValidatedPreview state.scenario.owner turn.owner turn.paneLocked) :
      ScopedCoverage scope timestamps (match updated.write.request turn.now with
        | some write =>
          let stamped := if updated.attemptedAt.isSome then updated
            else { updated with attemptedAt := some turn.previewAttemptStamp }
          let evidence := stamped.attemptedAt.map fun attemptedAt =>
            (⟨stamped.reservation, attemptedAt⟩ : Queue.Attempt)
          let sent := request { state with notification := some stamped, attemptEvidence := evidence }
            turn (.ptyWrite write) (some preview)
          if sent.response == Response.processLost then
            (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
          else match writeResult sent.response with
          | some result =>
            let outcome := resolveNotificationWrite sent.state turn stamped sent.id write result
            (outcome.1, sent.effect :: outcome.2)
          | _ => (sent.state, [sent.effect])
        | _ => stopNotification state turn updated false).1.queued := by
    split
    next write issued =>
      let stamped := if updated.attemptedAt.isSome then updated
        else { updated with attemptedAt := some turn.previewAttemptStamp }
      let evidence := stamped.attemptedAt.map fun attemptedAt =>
        (⟨stamped.reservation, attemptedAt⟩ : Queue.Attempt)
      let sent := request { state with notification := some stamped, attemptEvidence := evidence }
        turn (.ptyWrite write) (some preview)
      change ScopedCoverage scope timestamps (if sent.response == Response.processLost then
        (abandonOutstandingStep turn sent.state (sent.id, .ptyWrite write), [sent.effect])
        else match writeResult sent.response with
        | some result =>
          let outcome := resolveNotificationWrite sent.state turn stamped sent.id write result
          (outcome.1, sent.effect :: outcome.2)
        | _ => (sent.state, [sent.effect])).1.queued
      split
      · exact previous.agree (abandonOutstandingStep_queued turn sent.state (sent.id, .ptyWrite write))
      split
      · exact resolveNotificationCovered _ _ _ _ _ _ previous
      · exact previous
    · exact stopCovered _ _ _ _ previous
  unfold advanceNotification
  dsimp only [Id.run, Pure.pure, Bind.bind]
  split
  · exact previous
  split
  · split <;> exact previous
  split
  · split
    · exact stopCovered _ _ _ _ previous
    · exact previous
  split
  · exact previous
  split
  · exact issue active _
  · generalize echoed : Editor.Inspection.continuationPrefix
        (Editor.inspect state.scenario.backend state.scenario.role active.initialFrame)
        (inspectEditor state) active.insertion active.echoed
          (active.write.offset - if active.write.literal.bracketed then pasteOpen.length else 0) = kept
    cases kept with
    | none => exact stopCovered _ _ _ _ previous
    | some count =>
      dsimp only [Option.bind]
      exact issue { active with echoed := count } _

private theorem startPartCovered (state : State) (turn : Turn) (frozen : FrozenNotification) (insertion : String)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (startPart state turn frozen insertion).1.queued := by
  unfold startPart
  exact advanceNotificationCovered _ _ _ _ previous

private theorem startNotificationCovered (state : State) (turn : Turn) (editor : Editor.Inspection)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (startNotification state turn editor).1.queued := by
  unfold startNotification
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact previous
    | exact startPartCovered _ _ _ _ previous
    | split
  all_goals
    first
    | exact startPartCovered _ _ _ _ (coverageReserve (by assumption) previous)
    | exact coverageReserve (by assumption) previous

private theorem pendingCovered (state : State) (turn : Turn) (due : Due)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (servicePending state turn due).1.queued := by
  unfold servicePending
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | exact previous | exact accountCovered _ _ _ previous | split

private theorem humanQueued {state next : State} {count : Nat} (wrote : humanWrite state count = .ok next) :
    next.queued = state.queued := by
  cases observed : OuterInput.forward state.outer count (snapshot state).screenSeq
      (inspectEditor state).verifiedChat with
  | error cause =>
    unfold humanWrite at wrote
    dsimp only at wrote
    rw [observed] at wrote
    cases wrote
  | ok view =>
    unfold humanWrite at wrote
    dsimp only at wrote
    rw [observed] at wrote
    cases wrote
    rfl

private theorem closingReplyCovered (state : State) (turn : Turn) (closing : Closing) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (resolveClosing state turn closing id write result).1.queued := by
  unfold resolveClosing
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | exact previous | split

private theorem enterReplyCovered (state : State) (turn : Turn) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (resolveEnter state turn id write result).queued := by
  unfold resolveEnter
  dsimp only
  repeat' first | exact previous | split

private theorem lateCovered (state : State) (turn : Turn) (reply : Reply) (allow : Bool)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (lateReply state turn reply allow).1.queued := by
  unfold lateReply
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact previous
    | exact resolveNotificationCovered _ _ _ _ _ _ previous
    | exact closingReplyCovered _ _ _ _ _ _ previous
    | exact enterReplyCovered _ _ _ _ _ previous
    | exact previous.agree (abandonOutstandingStep_queued _ _ _)
    | split
  rename_i wrote
  rw [humanQueued wrote]
  exact previous

@[spec_entry] theorem lateReply_creationCoveredRecipient (state : State) (turn : Turn)
    (reply : Reply) (allowLiteralCompletion : Bool)
    (previous : RecipientCreationCovered recipient timestamps state.queued) :
    RecipientCreationCovered recipient timestamps (lateReply state turn reply allowLiteralCompletion).1.queued :=
  recipientCoverage_iff.mp (lateCovered state turn reply allowLiteralCompletion (recipientCoverage_iff.mpr previous))

private theorem reopenedCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (reopen state turn).1.queued := by
  have abandoned : ScopedCoverage scope timestamps (abandonOutstanding state turn).queued :=
    previous.agree (abandonOutstanding_queued state turn)
  unfold reopen
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact previous
    | exact abandoned
    | exact coverageRetire (by assumption) previous
    | exact coverageRetire (by assumption) abandoned
    | split

private theorem shutdownCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (shutdown state turn).1.queued := by
  have abandoned : ScopedCoverage scope timestamps (abandonOutstanding state turn).queued :=
    previous.agree (abandonOutstanding_queued state turn)
  unfold shutdown
  dsimp only
  split
  · exact abandoned.agree (abandonOutstanding_queued _ turn)
  exact journalCovered abandoned (by intro row same; cases same)

private theorem insertedCovered (state : State) (turn : Turn) (row : MessageRow)
    (previous : ScopedCoverage scope timestamps state.queued) (stamp : scope.includes row → row.createdAt ∈ timestamps) :
    ScopedCoverage scope timestamps (insertMessage state turn row).1.queued := by
  unfold insertMessage
  split
  · exact previous
  · intro member present selected
    rcases List.mem_append.mp present with old | new
    · exact previous member old selected
    · have same := List.mem_singleton.mp new
      subst member
      exact stamp selected

private theorem foldCovered {α : Type} (items : List α) (emit : State → α → State × List Effect)
    (start : State × List Effect) (original : ScopedCoverage scope timestamps start.1.queued)
    (preserves : ∀ item ∈ items, ∀ state, ScopedCoverage scope timestamps state.queued →
      ScopedCoverage scope timestamps (emit state item).1.queued) :
    ScopedCoverage scope timestamps (items.foldl (fun previous item =>
      let next := emit previous.1 item
      (next.1, previous.2 ++ next.2)) start).1.queued := by
  induction items generalizing start with
  | nil => exact original
  | cons item rest ih =>
    let next := emit start.1 item
    exact ih (next.1, start.2 ++ next.2) (preserves item (by simp) start.1 original)
      (fun later member => preserves later (by simp [member]))

@[spec_entry] theorem replyFold_prefix_creationCoveredRecipient (turn : Turn) (allowLiteralCompletion : Bool)
    (processed : List Reply) (initial : State × List Effect)
    (previous : RecipientCreationCovered recipient timestamps initial.1.queued) :
    RecipientCreationCovered recipient timestamps (processed.foldl (fun current reply =>
      let emitted := lateReply current.1 turn reply allowLiteralCompletion
      (emitted.1, current.2 ++ emitted.2)) initial).1.queued :=
  recipientCoverage_iff.mp (foldCovered processed (fun state reply => lateReply state turn reply allowLiteralCompletion)
    initial (recipientCoverage_iff.mpr previous) (fun _ _ _ covered => lateCovered _ _ _ _ covered))

private theorem beforeRepliesScopedCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued)
    (stamps : ScopedCoverage scope timestamps turn.inserts) :
    let opening := (reopen state turn).1
    let housekeeping := (serviceHousekeeping opening turn).1
    let output := (ingest housekeeping turn).1
    let observed := if observedLost output turn then { output with input := InputService.retire output.input }
      else output
    ScopedCoverage scope timestamps (turn.inserts.foldl (fun (previous : State × List Effect) row =>
      let next := insertMessage previous.1 turn row
      (next.1, previous.2 ++ next.2)) (observed, [])).1.queued := by
  let opening := (reopen state turn).1
  let housekeeping := (serviceHousekeeping opening turn).1
  let output := (ingest housekeeping turn).1
  let observed := if observedLost output turn then { output with input := InputService.retire output.input }
    else output
  have reopened := reopenedCovered state turn previous
  have housed : ScopedCoverage scope timestamps housekeeping.queued := by
    unfold housekeeping serviceHousekeeping
    repeat' first | exact reopened | split
  have kept : ScopedCoverage scope timestamps observed.queued := by
    unfold observed
    split <;> exact housed
  exact foldCovered turn.inserts (fun current row => insertMessage current turn row) (observed, []) kept
    (fun row member current known => insertedCovered current turn row known (stamps row member))

@[spec_entry] theorem prepareTransport_beforeReplies_creationCoveredRecipient (state : State) (turn : Turn)
    (previous : RecipientCreationCovered recipient timestamps state.queued)
    (incoming : RecipientCreationCovered recipient timestamps turn.inserts) :
    let opening := (reopen state turn).1
    let housekeeping := (serviceHousekeeping opening turn).1
    let output := (ingest housekeeping turn).1
    let observed := if observedLost output turn then { output with input := InputService.retire output.input }
      else output
    RecipientCreationCovered recipient timestamps (if opening.processLost then opening else
      (turn.inserts.foldl (fun (previous : State × List Effect) row =>
      let next := insertMessage previous.1 turn row
      (next.1, previous.2 ++ next.2)) (observed, [])).1).queued := by
  dsimp only
  split
  · exact recipientCoverage_iff.mp (reopenedCovered state turn (recipientCoverage_iff.mpr previous))
  · exact recipientCoverage_iff.mp (beforeRepliesScopedCovered state turn
      (recipientCoverage_iff.mpr previous) (recipientCoverage_iff.mpr incoming))

private theorem transportedCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued)
    (stamps : ScopedCoverage scope timestamps turn.inserts) :
    ScopedCoverage scope timestamps (prepareTransport state turn).1.queued := by
  let opening := (reopen state turn).1
  let housekeeping := (serviceHousekeeping opening turn).1
  let output := (ingest housekeeping turn).1
  let observed := if observedLost output turn then { output with input := InputService.retire output.input }
    else output
  let inserted := turn.inserts.foldl (fun (previous : State × List Effect) row =>
    let next := insertMessage previous.1 turn row
    (next.1, previous.2 ++ next.2)) (observed, [])
  have insertedOk : ScopedCoverage scope timestamps inserted.1.queued :=
    beforeRepliesScopedCovered state turn previous stamps
  unfold prepareTransport
  dsimp only
  split
  · exact reopenedCovered state turn previous
  · exact foldCovered turn.replies (fun current reply => lateReply current turn reply state.pending.isNone)
      (inserted.1, []) insertedOk (fun reply _ current known => lateCovered current turn reply _ known)

@[spec_entry] theorem prepareTransport_creationCoveredRecipient (state : State) (turn : Turn)
    (previous : RecipientCreationCovered recipient timestamps state.queued)
    (incoming : RecipientCreationCovered recipient timestamps turn.inserts) :
    RecipientCreationCovered recipient timestamps (prepareTransport state turn).1.queued :=
  recipientCoverage_iff.mp (transportedCovered state turn
    (recipientCoverage_iff.mpr previous) (recipientCoverage_iff.mpr incoming))

private theorem humanForwardQueued (state : State) (turn : Turn) :
    (forwardHuman state turn).1.queued = state.queued := by
  unfold forwardHuman
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | rfl | split
  rename_i wrote
  have same := humanQueued wrote
  exact same

private theorem closingCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (serviceClosing state turn).1.queued := by
  unfold serviceClosing
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first
    | exact previous
    | exact previous.agree (abandonOutstandingStep_queued _ _ _)
    | exact closingReplyCovered _ _ _ _ _ _ previous
    | split

private theorem directorBeginQueued (state : State) (turn : Turn) :
    (beginDirectorStatus state turn).1.queued = state.queued := by
  unfold beginDirectorStatus
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | rfl | split

private theorem directorFinishQueued (before state : State) (turn : Turn) (drainReady : Bool) :
    (finishDirectorStatus before state turn drainReady).1.queued = state.queued := by
  unfold finishDirectorStatus
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | rfl | split

private theorem preparedCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (prepareInbox state turn).state.queued := by
  unfold prepareInbox
  let closed := (serviceClosing state turn).1
  let forwarded := if closed.status == .running && !closed.transportStopped && !closed.processLost then
    forwardHuman closed turn else (closed, [])
  let human := forwarded.1
  have forward : human.queued = closed.queued := by
    dsimp only [human, forwarded]
    split
    · exact humanForwardQueued closed turn
    · rfl
  let drained := (drainInbox human turn).1
  have drain : drained.queued = human.queued := by
    unfold drained drainInbox
    split
    · rfl
    · unfold drainTransport
      dsimp only [Id.run, Pure.pure, Bind.bind]
      repeat' first | rfl | split
  let surfaced := (beginInboxStatus drained turn).1
  have surface : surfaced.queued = drained.queued := by
    unfold surfaced beginInboxStatus
    split
    · rfl
    · exact directorBeginQueued drained turn
  let due := (schedule surfaced.deadlines (surfaced.occupied.map (fun row : Occupied => row.part)) turn.now turn.service).1
  let scheduled := { surfaced with deadlines :=
    (schedule surfaced.deadlines (surfaced.occupied.map (fun row : Occupied => row.part)) turn.now turn.service).2 }
  let editor := inspectEditor scheduled
  let inspected := inspectOccupied scheduled due editor
  have inspectedRows : inspected.queued = surfaced.queued := by
    unfold inspected inspectOccupied
    repeat' first | rfl | split
  have settled : ScopedCoverage scope timestamps inspected.queued :=
    (closingCovered state turn previous).agree (inspectedRows.trans (surface.trans (drain.trans forward)))
  change ScopedCoverage scope timestamps (if ordinaryBarrierCleared inspected editor
    then { inspected with ordinaryBarrier := none } else inspected).queued
  split <;> exact settled

private theorem ordinaryCovered (state : State) (turn : Turn) (editor : Editor.Inspection)
    (owns : Bool) (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (serviceOrdinary state turn editor owns).1.queued := by
  unfold serviceOrdinary
  dsimp only
  repeat' first | exact previous | split

private theorem enterCovered (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (serviceEnter state turn due editor).1.queued := by
  unfold serviceEnter
  dsimp only [Id.run, Pure.pure, Bind.bind]
  repeat' first | exact previous | exact enterReplyCovered _ _ _ _ _ previous | split

private theorem mandatoryCovered (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (previous : ScopedCoverage scope timestamps prepared.state.queued) :
    ScopedCoverage scope timestamps (serviceMandatory prepared turn pending).1.queued := by
  unfold serviceMandatory
  exact ordinaryCovered _ _ _ _ (accountCovered _ _ _ previous)

private theorem inboxCovered (prepared : PreparedInbox) (turn : Turn)
    (previous : ScopedCoverage scope timestamps prepared.state.queued) :
    ScopedCoverage scope timestamps (serviceInbox prepared turn).1.queued := by
  unfold serviceInbox
  rcases prepared with ⟨state, effects, due, editor, released, drainReady⟩
  simp only [Id.run]
  split
  · exact previous
  split
  · exact ordinaryCovered _ _ _ _ (pendingCovered _ _ _ previous)
  split
  · split
    · exact ordinaryCovered _ _ _ _ previous
    · exact previous
  split
  · exact ordinaryCovered _ _ _ _ previous
  let entered := (serviceEnter state turn due editor).1
  have enteredCovered := enterCovered state turn due editor previous
  split
  · exact enteredCovered
  let owns := entered.notification.isSome || entered.occupied.isSome || entered.frozen.isSome
  have served := ordinaryCovered entered turn editor owns enteredCovered
  split
  · exact served
  split
  · exact advanceNotificationCovered _ _ _ _ served
  split
  · exact startNotificationCovered _ _ _ served
  · exact served

theorem serviceInbox_covered (prepared : PreparedInbox) (turn : Turn)
    (covered : RecipientCreationCovered recipient timestamps prepared.state.queued) :
    RecipientCreationCovered recipient timestamps (serviceInbox prepared turn).1.queued :=
  recipientCoverage_iff.mp (inboxCovered prepared turn (recipientCoverage_iff.mpr covered))

theorem serviceMandatory_covered (prepared : PreparedInbox) (turn : Turn) (pending : Accounting)
    (covered : RecipientCreationCovered recipient timestamps prepared.state.queued) :
    RecipientCreationCovered recipient timestamps (serviceMandatory prepared turn pending).1.queued :=
  recipientCoverage_iff.mp (mandatoryCovered prepared turn pending (recipientCoverage_iff.mpr covered))

private theorem processLossCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (finishProcessLoss state turn).queued :=
  previous.agree (abandonOutstanding_queued state turn)

private theorem finishCovered (before state : State) (turn : Turn) (drainReady : Bool)
    (previous : ScopedCoverage scope timestamps state.queued) :
    ScopedCoverage scope timestamps (finishPrepared before state turn drainReady).1.queued := by
  unfold finishPrepared
  split
  · exact processLossCovered state turn previous
  split
  · exact previous.agree (directorBeginQueued state {turn with shutdown := true})
  · exact previous.agree (directorFinishQueued before state turn drainReady)

private theorem serviceScopedCovered (state : State) (turn : Turn)
    (previous : ScopedCoverage scope timestamps state.queued) (incoming : ScopedCoverage scope timestamps turn.inserts) :
    ScopedCoverage scope timestamps (service state turn).1.queued := by
  unfold service
  dsimp only
  let transported := (prepareTransport state turn).1
  have brought := transportedCovered state turn previous incoming
  split
  · exact processLossCovered transported turn brought
  split
  · exact shutdownCovered _ _ (brought.agree (directorBeginQueued transported turn))
  let prepared := prepareInbox transported turn
  have ready := preparedCovered transported turn brought
  apply finishCovered
  split
  · exact mandatoryCovered prepared turn _ ready
  · exact inboxCovered prepared turn ready

@[spec_entry] theorem service_creationCovered (state : State) (turn : Turn)
    (previous : CreationCovered timestamps state.queued) (incoming : CreationCovered timestamps turn.inserts) :
    CreationCovered timestamps (service state turn).1.queued :=
  allCoverage_iff.mp (serviceScopedCovered state turn (allCoverage_iff.mpr previous) (allCoverage_iff.mpr incoming))

private theorem reachableScopedCovered (reached : Reachable turns effects state)
    (domain : List Turn → List String)
    (extendsDomain : ∀ earlier turn, domain earlier ⊆ domain (earlier ++ [turn]))
    (incoming : ∀ earlier turn, ScopedCoverage scope (domain (earlier ++ [turn])) turn.inserts) :
    ScopedCoverage scope (domain turns) state.queued := by
  induction reached with
  | initial created =>
    rw [(create_message_fields created).2.1]
    intro row member
    cases member
  | @extend previousTurns previousEffects before turn emitted after prior advanced ih =>
    by_cases allowed : admissible before turn = true
    · have evaluated : Except.ok (ε := String) (service before turn) = .ok (after, emitted) := by
        simpa only [step, evaluate, allowed, ite_true] using advanced
      have equal : (service before turn).1 = after := congrArg Prod.fst (Except.ok.inj evaluated)
      rw [← equal]
      exact serviceScopedCovered before turn
        (fun row member selected => extendsDomain previousTurns turn (ih row member selected))
        (incoming previousTurns turn)
    · simp [step, evaluate, allowed] at advanced

@[spec_entry] theorem Reachable.queued_createdAt_mem (reached : Reachable turns effects state) :
    CreationCovered (insertionTimestampDomain turns) state.queued := by
  apply allCoverage_iff.mp
  apply reachableScopedCovered reached insertionTimestampDomain
  · intro earlier turn stamp member
    simp only [insertionTimestampDomain, List.flatMap_append] at member ⊢
    exact List.mem_append_left _ member
  · intro earlier turn row member _
    simp only [insertionTimestampDomain, List.flatMap_append, List.flatMap_singleton]
    exact List.mem_append_right _ (List.mem_map_of_mem member)

@[simp] theorem recipientTimestamps_append (recipient : Int) (earlier suffix : List Turn) :
    recipientTimestamps recipient (earlier ++ suffix) = recipientTimestamps recipient earlier ++ recipientTimestamps recipient suffix :=
  List.flatMap_append

@[spec_entry] theorem Reachable.raw_recipient_covered (history : Reachable turns effects state) (recipient : Int) :
    CreationCovered (recipientTimestamps recipient turns) (state.queued.filter (·.recipient == recipient)) := by
  apply rawRecipientCoverage_iff.mp
  apply reachableScopedCovered history (recipientTimestamps recipient)
  · intro earlier turn stamp member
    rw [recipientTimestamps_append]
    exact List.mem_append_left _ member
  · intro earlier turn row member matching
    exact recipientTimestamps_of_insert (List.mem_append_right earlier (by simp)) member matching

@[spec_entry] theorem Reachable.recipient_covered (history : Reachable turns effects state) (recipient : Int) :
    ∀ row ∈ Messaging.sqlQueue recipient state.queued, row.createdAt ∈ recipientTimestamps recipient turns := by
  intro row member
  obtain ⟨raw, selected⟩ := List.mem_filter.mp member
  have matching : (row.recipient == recipient) = true := (Bool.and_eq_true_iff.mp selected).1
  exact history.raw_recipient_covered recipient row (List.mem_filter.mpr ⟨raw, matching⟩)

@[spec_entry] theorem Reachable.recipient_covered_append (history : Reachable turns effects state)
    (recipient : Int) (suffix : List Turn) :
    ∀ row ∈ Messaging.sqlQueue recipient state.queued,
      row.createdAt ∈ recipientTimestamps recipient (turns ++ suffix) := by
  intro row member
  rw [recipientTimestamps_append]
  exact List.mem_append_left _ (history.recipient_covered recipient row member)

@[spec_entry] theorem Reachable.queued_createdAt_mem_append (reached : Reachable turns effects state)
    (suffix : List Turn) : CreationCovered (insertionTimestampDomain (turns ++ suffix)) state.queued := by
  apply reached.queued_createdAt_mem.mono
  intro stamp member
  simp only [insertionTimestampDomain, List.flatMap_append] at member ⊢
  exact List.mem_append_left _ member

@[spec_entry] theorem Reachable.sqlQueue_createdAt_mem_append (reached : Reachable turns effects state)
    (suffix : List Turn) (recipient : Int) {row : MessageRow}
    (member : row ∈ Messaging.sqlQueue recipient state.queued) :
    row.createdAt ∈ insertionTimestampDomain (turns ++ suffix) :=
  reached.queued_createdAt_mem_append suffix row (List.mem_filter.mp member).1

end Runner

attribute [guide_entry] Runner.Reachable.raw_recipient_covered
  Runner.Reachable.sqlQueue_createdAt_mem_append
