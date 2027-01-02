import Spec.Runner.Message.Keys
import Spec.Runner.Message.Lineage

namespace Runner

theorem messageAttemptSeen_append_existing (notificationDestination : MessageTarget) (records : List WriteRecord)
    (prior probe : WriteRecord)
    (known : messageTarget notificationDestination.key notificationDestination.id prior.request.target &&
      prior.possiblyEffective → messageAttemptSeen notificationDestination records prior = true) :
    messageAttemptSeen notificationDestination (records ++ [prior]) probe = messageAttemptSeen notificationDestination records probe := by
  let eligible (record : WriteRecord) : Bool :=
    messageTarget notificationDestination.key notificationDestination.id record.request.target && record.possiblyEffective
  let charged (record : WriteRecord) : Option InputService.AttemptGroup :=
    if eligible record then some record.groupId else none
  change ((records ++ [prior]).filterMap charged).contains probe.groupId =
    (records.filterMap charged).contains probe.groupId
  by_cases effective : eligible prior = true
  · have seen : (records.filterMap charged).contains prior.groupId = true := known effective
    have retained : prior.groupId ∈ records.filterMap charged := List.contains_iff_mem.mp seen
    have stable : (records.filterMap charged ++ [prior.groupId]).contains probe.groupId =
        (records.filterMap charged).contains probe.groupId := by
      apply Bool.eq_iff_iff.mpr
      simp only [List.contains_iff_mem, List.mem_append, List.mem_singleton]
      exact ⟨fun present => present.elim id (fun same => same.symm ▸ retained), Or.inl⟩
    simpa only [List.filterMap_append, List.filterMap_cons, List.filterMap_nil, charged, effective,
      ite_true] using stable
  · simp [List.filterMap_append, charged, effective]

private theorem previewSeen_history {state : State} {notificationDestination : MessageTarget} {channel attempt : Nat}
    (seen : state.previewSeen notificationDestination channel attempt = true) :
    ∃ record ∈ state.writes, record.request.target = .message notificationDestination ∧
      record.requestId.invocation = channel ∧ record.request.attempt = attempt := by
  let charged (record : WriteRecord) : Option InputService.AttemptGroup :=
    if messageTarget notificationDestination.key notificationDestination.id record.request.target && record.possiblyEffective then
      some record.groupId else none
  change (state.writes.filterMap charged).contains (channel, attempt) = true at seen
  obtain ⟨record, member, exactGroup⟩ := List.mem_filterMap.mp (List.contains_iff_mem.mp seen)
  unfold charged at exactGroup
  split at exactGroup
  · rename_i eligible
    have matched := (Bool.and_eq_true_iff.mp eligible).1
    have target : record.request.target = .message notificationDestination := by
      cases h : record.request.target <;> simp [h, messageTarget] at matched ⊢
      exact matched
    have group := Option.some.inj exactGroup
    exact ⟨record, member, target, congrArg Prod.fst group, congrArg Prod.snd group⟩
  · contradiction

private theorem MessageLineage.previewAttempt_le {state : State} (safe : MessageLineage state)
    {notificationDestination : MessageTarget} {attempt : Nat}
    (seen : state.previewSeen notificationDestination state.requestChannel attempt = true) : attempt ≤ state.occurrence := by
  obtain ⟨record, member, target, channel, sameAttempt⟩ := previewSeen_history seen
  obtain ⟨attemptBound, earlier⟩ := safe.messageWriteOrder record member notificationDestination target
  simp only [RequestId.precedes, State.nextId] at earlier
  rw [channel] at earlier
  rcases earlier with impossible | prior
  · exact False.elim (Nat.lt_irrefl _ impossible)
  · exact sameAttempt ▸ Nat.le_trans attemptBound (Nat.le_of_lt prior.2)

structure KeyReplyLineage (state : State) (id : RequestId) (write : WriteRequest) : Prop where
  seen : ∀ notificationDestination, write.target = .message notificationDestination → state.previewSeen notificationDestination id.invocation write.attempt = true
  ordered : ∀ notificationDestination, write.target = .message notificationDestination → write.attempt ≤ id.occurrence ∧ id.precedes state.nextId

theorem KeyReplyLineage.project {id : RequestId} (valid : KeyReplyLineage state id write) (key : RecipientKey)
    (result : WriteResult) : firstMessageEffect key state.writes ⟨id, write, result⟩ = none := by
  cases target : write.target with
  | message notificationDestination =>
    exact firstMessageEffect_none_of_seen key state.writes ⟨id, write, result⟩ notificationDestination target
      (valid.seen notificationDestination target)
  | ordinary | human | permission => simp [firstMessageEffect, target]

theorem MessageLineage.keyReply {id : RequestId} (safe : MessageLineage state)
    (awaited : (id, Request.ptyWrite write) ∈ state.awaiting)
    (stage : write.stage = .closePaste ∨ write.stage = .submit) :
    KeyReplyLineage state id write := by
  constructor
  · intro notificationDestination target
    exact safe.awaitingKey id write notificationDestination awaited target stage
  · intro notificationDestination target
    obtain ⟨attempt, channel, earlier⟩ := safe.awaitingOrder id write notificationDestination awaited target
    exact ⟨attempt, .inr ⟨channel, earlier⟩⟩

private theorem recordKey_lineage {id : RequestId} (safe : MessageLineage state) (valid : KeyReplyLineage state id write)
    (result : WriteResult) : MessageLineage (recordWrite state id write result).1 := by
  let record : WriteRecord := ⟨id, write, result⟩
  let after := (recordWrite state id write result).1
  have stable (notificationDestination : MessageTarget) (channel attempt : Nat) :
      after.previewSeen notificationDestination channel attempt = state.previewSeen notificationDestination channel attempt := by
    apply messageAttemptSeen_append_existing notificationDestination state.writes record
    intro eligible
    have matched := (Bool.and_eq_true_iff.mp eligible).1
    have target : write.target = .message notificationDestination := by
      cases h : write.target <;> simp [record, h, messageTarget] at matched ⊢
      exact matched
    exact valid.seen notificationDestination target
  refine { safe with
    activeEffect := ?_
    awaitingKey := ?_
    closingSeen := ?_
    enterSeen := ?_
    messageWriteOrder := ?_ }
  · intro active present
    rw [stable]
    exact safe.activeEffect active present
  · intro waited pending notificationDestination member target stage
    rw [stable]
    exact safe.awaitingKey waited pending notificationDestination member target stage
  · intro closing notificationDestination present target
    rw [stable]
    exact safe.closingSeen closing notificationDestination present target
  · intro enter present
    rw [stable]
    exact safe.enterSeen enter present
  · intro logged member notificationDestination target
    change logged ∈ state.writes ++ [record] at member
    rcases List.mem_append.mp member with old | appended
    · exact safe.messageWriteOrder logged old notificationDestination target
    · have same := List.mem_singleton.mp appended
      subst logged
      exact valid.ordered notificationDestination target

private theorem closer_resumption (closing : Closing) (write : WriteRequest) (result : WriteResult)
    (resumed : closing.advance write result = .ok (.resume next)) :
    next.target = closing.target ∧ next.attempt = closing.attempt := by
  unfold Closing.advance at resumed
  dsimp only [Bind.bind, Pure.pure, Except.bind, Except.pure] at resumed
  repeat' first
    | contradiction
    | (cases resumed; exact ⟨rfl, rfl⟩)
    | split at resumed
  all_goals simp at resumed

private theorem unreserved_lineage (safe : MessageLineage state)
    (inactive : state.notification = none)
    (closingSeen : ∀ closing notificationDestination, cleanup = some closing →
      closing.target = .message notificationDestination →
      state.previewSeen notificationDestination state.requestChannel closing.attempt = true) :
    MessageLineage { state with delivery := .unreserved cleanup } := by
  refine { safe with
    frozenValid := ?_
    pendingOwner := ?_
    activeTarget := ?_
    activeEffect := ?_
    activeProgress := ?_
    awaitingLiteral := ?_
    closingSeen := closingSeen }
  · intro _ impossible
    cases impossible
  · intro _ impossible
    cases impossible
  · intro _ impossible
    cases impossible
  · intro _ impossible
    cases impossible
  · intro _ impossible
    cases impossible
  · intro id write destination member target stage
    obtain ⟨active, present, _, _, _⟩ := safe.awaitingLiteral id write destination member target stage
    rw [inactive] at present
    contradiction

private theorem closing_inactive {state : State} (installed : state.closing = some closing) :
    state.notification = none := by
  cases phase : state.delivery <;>
    simp [State.closing, State.notification, DeliveryState.closing, DeliveryState.notification, phase] at installed ⊢

private theorem idleDelivery_lineage (safe : MessageLineage state) (installed : state.closing = some closing) :
    MessageLineage { state with delivery := .unreserved none } := by
  apply unreserved_lineage safe (closing_inactive installed)
  intro _ _ impossible
  cases impossible

private theorem resumeClosing_lineage (safe : MessageLineage state)
    (previous : state.closing = some closing) (target : next.target = closing.target)
    (attempt : next.attempt = closing.attempt) : MessageLineage { state with delivery := .unreserved (some next) } := by
  apply unreserved_lineage safe (closing_inactive previous)
  intro installed notificationDestination present addressed
  change some next = some installed at present
  have selected := Option.some.inj present
  subst installed
  exact attempt.symm ▸ safe.closingSeen closing notificationDestination previous (target.symm.trans addressed)

theorem resolveClosing_lineage {id : RequestId} (safe : MessageLineage state) (installed : state.closing = some closing)
    (valid : KeyReplyLineage state id write) (turn : Turn) (result : WriteResult) :
    MessageLineage (resolveClosing state turn closing id write result).1 := by
  let logged := recordWrite state id write result
  let observed := journal state logged.1 turn (.write logged.2)
  have recorded : MessageLineage observed :=
    { recordKey_lineage safe valid result with frozenValid := safe.frozenValid }
  unfold resolveClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i next resumed
    obtain ⟨target, attempt⟩ := closer_resumption closing write result resumed
    exact resumeClosing_lineage recorded installed target attempt
  all_goals exact { idleDelivery_lineage recorded installed with frozenValid := by intro _ impossible; cases impossible }

private theorem noEnter_lineage (safe : MessageLineage state) :
    MessageLineage { state with enter := none } := by
  exact { safe with enterSeen := by simp }

private theorem retryEnter_lineage (safe : MessageLineage state) :
    MessageLineage { state with enter := state.enter.bind (fun authority =>
      if authority.zeroAttempts ≥ 1 then none
      else some { authority with zeroAttempts := authority.zeroAttempts + 1 }) } := by
  refine { safe with enterSeen := ?_ }
  intro next present
  change (state.enter.bind _) = some next at present
  cases prior : state.enter with
  | none => simp [prior] at present
  | some previous =>
    simp only [prior, Option.bind_some] at present
    split at present
    · contradiction
    · cases present
      exact safe.enterSeen previous prior

theorem resolveEnter_lineage {id : RequestId} (safe : MessageLineage state) (valid : KeyReplyLineage state id write)
    (turn : Turn) (result : WriteResult) : MessageLineage (resolveEnter state turn id write result) := by
  have recorded := recordKey_lineage safe valid result
  unfold resolveEnter
  dsimp only
  split
  · exact { noEnter_lineage recorded with frozenValid := recorded.frozenValid }
  · exact { retryEnter_lineage recorded with frozenValid := recorded.frozenValid }

private theorem requestKey_lineage (safe : MessageLineage state)
    (stage : write.stage = .closePaste ∨ write.stage = .submit)
    (seen : ∀ notificationDestination, write.target = .message notificationDestination →
      state.previewSeen notificationDestination state.requestChannel write.attempt = true)
    (turn : Turn) (due : Due := ⟨false, false⟩) :
    MessageLineage (request state turn (.ptyWrite write) (due := due)).state := by
  let sent := request state turn (.ptyWrite write) (due := due)
  have source {id pending} (member : (id, Request.ptyWrite pending) ∈ sent.state.awaiting) :
      (id, Request.ptyWrite pending) ∈ state.awaiting ∨ id = state.nextId ∧ pending = write := by
    change _ ∈ (if sent.response == .outstanding then state.awaiting ++ [(state.nextId, .ptyWrite write)]
      else state.awaiting) at member
    split at member
    · rcases List.mem_append.mp member with prior | added
      · exact .inl prior
      · have same := List.mem_singleton.mp added
        exact .inr ⟨congrArg Prod.fst same, Request.ptyWrite.inj (congrArg Prod.snd same)⟩
    · exact .inl member
  have literalOld {id pending} (member : (id, Request.ptyWrite pending) ∈ sent.state.awaiting)
      (literal : pending.stage = .literal) : (id, Request.ptyWrite pending) ∈ state.awaiting := by
    rcases source member with prior | ⟨_, same⟩
    · exact prior
    · subst pending
      rcases stage with closing | submit <;> simp_all
  refine { safe with
    awaitingLiteral := ?_
    awaitingKey := ?_
    awaitingOrder := ?_
    awaitingStage := ?_
    singleLiteral := ?_
    messageWriteOrder := ?_ }
  · intro id pending notificationDestination member target literal
    obtain ⟨active, installed, authority, channel, pinned⟩ :=
      safe.awaitingLiteral id pending notificationDestination (literalOld member literal) target literal
    exact ⟨active, installed, request_preserves_literalAuthority state turn (.ptyWrite write) none id active authority,
      channel, pinned⟩
  · intro id pending notificationDestination member target keyStage
    rcases source member with prior | ⟨sameId, sameWrite⟩
    · exact safe.awaitingKey id pending notificationDestination prior target keyStage
    · subst id pending
      exact seen notificationDestination target
  · intro id pending notificationDestination member target
    rcases source member with prior | ⟨sameId, sameWrite⟩
    · obtain ⟨attempt, channel, occurrence⟩ := safe.awaitingOrder id pending notificationDestination prior target
      exact ⟨attempt, channel, Nat.lt_succ_of_lt occurrence⟩
    · subst id pending
      exact ⟨safe.previewAttempt_le (seen notificationDestination target), rfl, Nat.lt_succ_self _⟩
  · intro id pending notificationDestination member target
    rcases source member with prior | ⟨_, sameWrite⟩
    · exact safe.awaitingStage id pending notificationDestination prior target
    · subst pending
      exact .inr stage
  · intro id prior otherId other notificationDestination otherDestination member otherMember target otherTarget literal otherLiteral
    exact safe.singleLiteral id prior otherId other notificationDestination otherDestination (literalOld member literal)
      (literalOld otherMember otherLiteral) target otherTarget literal otherLiteral
  · intro record member notificationDestination target
    obtain ⟨attempt, earlier⟩ := safe.messageWriteOrder record member notificationDestination target
    rcases earlier with previous | ⟨channel, occurrence⟩
    · exact ⟨attempt, .inl previous⟩
    · exact ⟨attempt, .inr ⟨channel, Nat.lt_succ_of_lt occurrence⟩⟩

private theorem requestKey_reply (safe : MessageLineage state)
    (seen : ∀ notificationDestination, write.target = .message notificationDestination →
      state.previewSeen notificationDestination state.requestChannel write.attempt = true) (turn : Turn)
    (due : Due := ⟨false, false⟩) :
    KeyReplyLineage (request state turn (.ptyWrite write) (due := due)).state
      (request state turn (.ptyWrite write) (due := due)).id write := by
  exact ⟨seen, fun notificationDestination target => ⟨safe.previewAttempt_le (seen notificationDestination target),
    .inr ⟨rfl, Nat.lt_succ_self _⟩⟩⟩

theorem abandonKey_lineage {id : RequestId} (safe : MessageLineage state)
    (valid : KeyReplyLineage state id write) (notLiteral : write.stage ≠ .literal) (turn : Turn) :
    MessageLineage (abandonOutstandingStep turn state (id, .ptyWrite write)) := by
  let logged := recordWrite state id write .possibleIO
  have recorded := recordKey_lineage safe valid .possibleIO
  have journaled : MessageLineage (journal state logged.1 turn (.write logged.2)) :=
    { recorded with frozenValid := recorded.frozenValid }
  cases target : write.target with
  | message notificationDestination =>
    rw [abandonOutstandingStep_message_key turn state id write target notLiteral]
    exact journaled
  | ordinary | human | permission => simpa only [abandonOutstandingStep, target] using recorded

private theorem closer_request_fields {closing : Closing} {now : Nat} {write : WriteRequest}
    (requested : closing.request now = some write) :
    write.target = closing.target ∧ write.stage = .closePaste ∧ write.attempt = closing.attempt := by
  unfold Closing.request at requested
  split at requested
  · cases requested
    exact ⟨rfl, rfl, rfl⟩
  · contradiction

private theorem MessageLineage.closerSeen (safe : MessageLineage state)
    (installed : state.closing = some closing) (requested : closing.request now = some write) :
    ∀ notificationDestination, write.target = .message notificationDestination → state.previewSeen notificationDestination state.requestChannel write.attempt = true := by
  obtain ⟨target, _, attempt⟩ := closer_request_fields requested
  intro notificationDestination addressed
  rw [attempt]
  exact safe.closingSeen closing notificationDestination installed (target.symm.trans addressed)

private theorem MessageLineage.submitSeen (safe : MessageLineage state)
    (installed : state.enter = some authority) :
    ∀ notificationDestination, (enterProjectionRequest state authority).target = .message notificationDestination →
      state.previewSeen notificationDestination state.requestChannel (enterProjectionRequest state authority).attempt = true := by
  intro notificationDestination target
  have same : authority.target = notificationDestination := WriteTarget.message.inj target
  subst notificationDestination
  exact safe.enterSeen authority installed

theorem serviceClosing_lineage (safe : MessageLineage state) (turn : Turn) :
    MessageLineage (serviceClosing state turn).1 := by
  unfold serviceClosing
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  split
  · rename_i closing installed
    split
    · exact safe
    split
    · exact safe
    split
    · rename_i write issued
      have seen := safe.closerSeen installed issued
      have stage := (closer_request_fields issued).2.1
      have sent := requestKey_lineage safe (.inl stage) seen turn
      split
      · exact abandonKey_lineage sent (requestKey_reply safe seen turn) (by simp [stage]) turn
      split
      · exact resolveClosing_lineage sent installed (requestKey_reply safe seen turn) turn _
      · exact sent
    · exact { idleDelivery_lineage safe installed with frozenValid := by intro _ impossible; cases impossible }
  · exact safe

theorem serviceEnter_lineage (safe : MessageLineage state) (turn : Turn) (due : Due)
    (editor : Editor.Inspection) : MessageLineage (serviceEnter state turn due editor).1 := by
  have sent (authority : EnterAuthority) (installed : state.enter = some authority) :
      MessageLineage (request state turn (.ptyWrite (enterProjectionRequest state authority)) (due := due)).state :=
    requestKey_lineage safe (.inr rfl) (safe.submitSeen installed) turn due
  have submitted (authority : EnterAuthority) (installed : state.enter = some authority) (result : WriteResult) :
      let write := enterProjectionRequest state authority
      let sent := request state turn (.ptyWrite write) (due := due)
      MessageLineage (resolveEnter sent.state turn sent.id write result) :=
    resolveEnter_lineage (sent authority installed)
      (requestKey_reply safe (safe.submitSeen installed) turn due) turn result
  unfold serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | exact safe
    | exact noEnter_lineage safe
    | (apply sent; assumption)
    | (apply submitted; assumption)
    | split

theorem resolveClosing_lineage_advance {id : RequestId} (projection : MessageProjection)
    (valid : KeyReplyLineage state id write) (turn : Turn) (result : WriteResult)
    (database : projection.key.database = state.scenario.owner.database) (stage : write.stage = .closePaste)
    (installed : state.closing = some closing) :
    projection.Advance state (resolveClosing state turn closing id write result).1 :=
  resolveClosing_advance projection state turn closing id write result database stage installed
    (valid.project projection.key result)

theorem resolveEnter_lineage_advance {id : RequestId} (projection : MessageProjection)
    (valid : KeyReplyLineage state id write) (turn : Turn) (result : WriteResult) (stage : write.stage = .submit) :
    projection.Advance state (resolveEnter state turn id write result) :=
  resolveEnter_advance projection state turn id write result stage (valid.project projection.key result)

theorem serviceClosing_lineage_advance (projection : MessageProjection) (safe : MessageLineage state)
    (turn : Turn) (database : projection.key.database = state.scenario.owner.database) :
    projection.Advance state (serviceClosing state turn).1 := by
  apply serviceClosing_advance projection state turn database
  intro closing installed write issued result _
  exact (requestKey_reply safe (safe.closerSeen installed issued) turn).project projection.key result

theorem serviceEnter_lineage_advance (projection : MessageProjection) (safe : MessageLineage state)
    (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    projection.Advance state (serviceEnter state turn due editor).1 := by
  apply serviceEnter_advance projection state turn due editor
  exact fun _ installed result _ =>
    (requestKey_reply safe (safe.submitSeen installed) turn).project projection.key result

attribute [spec_entry] messageAttemptSeen_append_existing KeyReplyLineage KeyReplyLineage.project
  MessageLineage.keyReply resolveClosing_lineage resolveEnter_lineage abandonKey_lineage
  serviceClosing_lineage serviceEnter_lineage
  resolveClosing_lineage_advance resolveEnter_lineage_advance serviceClosing_lineage_advance serviceEnter_lineage_advance

end Runner
