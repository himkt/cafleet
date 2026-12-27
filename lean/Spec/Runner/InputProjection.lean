import Spec.Runner
import Spec.Runner.Entry
import Spec.Runner.FrameEnd
import Spec.Runner.Authority

namespace Runner

def OperationKey.matchesInput (key : OperationKey) : WriteTarget → Bool
  | .ordinary operation _ => key == operation
  | _ => false

def inputWriteRequests (key : OperationKey) (effects : List Effect) : List (RequestId × WriteRequest) :=
  (Frame.ordinaryRequests effects).filter fun request => key.matchesInput request.2.target

def inputAttemptIdentities (key : OperationKey) (records : List WriteRecord) : List (Nat × Nat) :=
  records.filterMap fun record =>
    if key.matchesInput record.request.target && record.possiblyEffective then
      some (record.requestId.invocation, record.request.attempt)
    else none

def freshInputAttempts (key : OperationKey) (before appended : List WriteRecord) : List (Nat × Nat) :=
  ((inputAttemptIdentities key appended).removeAll (inputAttemptIdentities key before)).eraseDups

theorem input_attempt_count_append (key : OperationKey) (before appended : List WriteRecord) :
    countAttempts key.matchesInput (before ++ appended) =
      countAttempts key.matchesInput before + (freshInputAttempts key before appended).length := by
  simp only [countAttempts, freshInputAttempts, inputAttemptIdentities, List.filterMap_append,
    List.eraseDups_append, List.length_append]

theorem input_write_requests_append (key : OperationKey) (before appended : List Effect) :
    inputWriteRequests key (before ++ appended) =
      inputWriteRequests key before ++ inputWriteRequests key appended := by
  simp [inputWriteRequests, Frame.ordinaryRequests_append]

theorem input_attempts_append (before appended : List Input.Event) :
    Input.attempts (before ++ appended) = Input.attempts before + Input.attempts appended := by
  simp [Input.attempts]

theorem input_unknown_write_counts (key : OperationKey) (id : RequestId) (write : WriteRequest)
    (target : key.matchesInput write.target = true) :
    countAttempts key.matchesInput [⟨id, write, .possibleIO⟩] = 1 := by
  simp [countAttempts, WriteRecord.possiblyEffective, target]
  rfl

theorem input_untouched_write_counts_zero (key : OperationKey) (id : RequestId) (write : WriteRequest) :
    countAttempts key.matchesInput [⟨id, write, .noIO⟩] = 0 := by
  simp [countAttempts, WriteRecord.possiblyEffective]

theorem input_suffix_does_not_add_attempt (key : OperationKey) (first suffix : WriteRecord)
    (firstTarget : key.matchesInput first.request.target = true)
    (suffixTarget : key.matchesInput suffix.request.target = true)
    (effective : first.possiblyEffective = true)
    (channel : suffix.requestId.invocation = first.requestId.invocation)
    (attempt : suffix.request.attempt = first.request.attempt) :
    countAttempts key.matchesInput [first, suffix] = 1 := by
  cases result : suffix.possiblyEffective
  · simp [countAttempts, firstTarget, effective, result]
    rfl
  · simp [countAttempts, firstTarget, suffixTarget, effective, result, channel, attempt, List.eraseDups_cons]

def InputKeyExtends (key : OperationKey) (before after : InputService.State) : Prop :=
  ∀ old, before.entry key = some old →
    ∃ next suffix, after.entry key = some next ∧ next.identity = old.identity ∧
      next.history = old.history ++ suffix ∧
      Input.Trace old.identity old.current suffix next.current

theorem InputKeyExtends.refl (key : OperationKey) (state : InputService.State) :
    InputKeyExtends key state state :=
  fun old found => ⟨old, [], found, rfl, (List.append_nil _).symm, .nil⟩

private theorem appendTrace (first : Input.Trace identity fromState left middle)
    (second : Input.Trace identity middle right finalState) :
    Input.Trace identity fromState (left ++ right) finalState := by
  induction first with
  | nil => exact second
  | cons step _ ih => exact .cons step (ih second)

theorem InputKeyExtends.trans (first : InputKeyExtends key before middle)
    (second : InputKeyExtends key middle after) : InputKeyExtends key before after := by
  intro old found
  obtain ⟨current, left, foundCurrent, sameCurrent, prefixCurrent, traceCurrent⟩ := first old found
  obtain ⟨next, right, foundNext, sameNext, prefixNext, traceNext⟩ := second current foundCurrent
  refine ⟨next, left ++ right, foundNext, sameNext.trans sameCurrent, ?_, ?_⟩
  · rw [prefixNext, prefixCurrent, List.append_assoc]
  · exact appendTrace traceCurrent (sameCurrent ▸ traceNext)

theorem InputKeyExtends.retire (key : OperationKey) (state : InputService.State) :
    InputKeyExtends key state (InputService.retire state) := by
  intro old found
  obtain ⟨_, identity, suffix, history, trace, _⟩ := InputService.retire_fragment old
  exact ⟨old.retire, suffix, by rw [InputService.retire_entry, found]; rfl, identity, history, trace⟩

theorem InputKeyExtends.replace (found : before.entry old.key = some old)
    (lookup : after.entries =
      before.entries.map (fun stored => if stored.key == updated.key then updated else stored))
    (sameKey : updated.key = old.key) (sameIdentity : updated.identity = old.identity)
    (history : updated.history = old.history ++ suffix)
    (trace : Input.Trace old.identity old.current suffix updated.current) (key : OperationKey) :
    InputKeyExtends key before after := by
  intro previous present
  by_cases same : updated.key = key
  · have sameOld : old.key = key := sameKey.symm.trans same
    have equal : some old = some previous := by rw [← found, sameOld, present]
    have previousIsOld := Option.some.inj equal
    subst previous
    have lookupOld : before.entries.find? (fun entry => entry.key == updated.key) = some old := by
      simpa [InputService.State.entry, sameKey] using found
    have chooseNext : after.entry key = some updated := by
      unfold InputService.State.entry
      rw [lookup, ← same]
      exact InputService.find_replace_present before.entries updated old lookupOld
    exact ⟨updated, suffix, chooseNext, sameIdentity, history, trace⟩
  · have unchanged : after.entry key = before.entry key := by
      unfold InputService.State.entry
      rw [lookup]
      exact InputService.find_replace_other before.entries updated key same
    exact ⟨previous, [], unchanged.trans present, rfl, (List.append_nil _).symm, .nil⟩

theorem InputKeyExtends.insert (lookup : after.entries = before.entries ++ [fresh])
    (absent : before.entry fresh.key = none) (key : OperationKey) :
    InputKeyExtends key before after := by
  intro previous present
  by_cases same : fresh.key = key
  · exfalso
    rw [same, present] at absent
    cases absent
  · have unchanged : after.entry key = before.entry key := by
      unfold InputService.State.entry
      rw [lookup]
      exact InputService.find_append_other before.entries fresh key same
    exact ⟨previous, [], unchanged.trans present, rfl, (List.append_nil _).symm, .nil⟩

def InputKeysUnique (state : InputService.State) : Prop :=
  (state.entries.map InputService.Entry.key).Nodup

private theorem memberLookup (entries : List InputService.Entry) (old : InputService.Entry)
    (unique : (entries.map InputService.Entry.key).Nodup) (stored : old ∈ entries) :
    entries.find? (fun entry => entry.key == old.key) = some old := by
  induction entries with
  | nil => cases stored
  | cons head tail ih =>
    obtain ⟨headAbsent, tailUnique⟩ := List.nodup_cons.mp unique
    rcases List.mem_cons.mp stored with same | onTail
    · subst head
      simp
    · have different : head.key ≠ old.key := by
        intro same
        exact headAbsent (List.mem_map.mpr ⟨old, onTail, same.symm⟩)
      have misses : (head.key == old.key) = false := by simpa using different
      simp only [List.find?_cons, misses, ih tailUnique onTail]

private theorem replacedKeys (entries : List InputService.Entry) (replacement : InputService.Entry) :
    (entries.map (fun stored => if stored.key == replacement.key then replacement else stored)).map
      InputService.Entry.key = entries.map InputService.Entry.key := by
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    simp only [List.map_cons, ih]
    split
    · rename_i same
      exact congrArg (· :: _) (beq_iff_eq.mp same).symm
    · rfl

private theorem retiredKeys (state : InputService.State) :
    (InputService.retire state).entries.map InputService.Entry.key =
      state.entries.map InputService.Entry.key := by
  have sameKey (entry : InputService.Entry) : entry.retire.key = entry.key := by
    unfold InputService.Entry.retire
    split <;> rfl
  simp [InputService.retire, List.map_map, Function.comp_def, sameKey]

theorem InputKeyExtends.table_edit (edit : InputService.TableEdit before after)
    (unique : InputKeysUnique before) (key : OperationKey) :
    InputKeysUnique after ∧ InputKeyExtends key before after := by
  cases edit with
  | same entries =>
    refine ⟨?_, ?_⟩
    · simpa [InputKeysUnique, entries] using unique
    · intro old found
      have nextFound : after.entry key = some old := by
        simpa [InputService.State.entry, entries] using found
      exact ⟨old, [], nextFound, rfl, (List.append_nil _).symm, .nil⟩
  | insert fresh _ _ _ _ _ checked entries =>
    have absent := InputService.preflight_new_absent checked
    refine ⟨?_, .insert entries absent key⟩
    unfold InputKeysUnique
    rw [entries, List.map_append, List.nodup_append]
    refine ⟨unique, by simp, ?_⟩
    intro former found other among same
    obtain ⟨entry, member, eq⟩ := List.mem_map.mp found
    have sameFresh : other = fresh.key := List.mem_singleton.mp among
    exact InputService.entry_absent absent entry member (eq.trans (same.trans sameFresh))
  | replace old stored edit entries =>
    have found := memberLookup before.entries old unique stored
    refine ⟨?_, .replace found entries edit.sameKey edit.sameIdentity edit.samePrefix edit.trace key⟩
    unfold InputKeysUnique
    rw [entries, replacedKeys]
    exact unique
  | retired entries =>
    refine ⟨?_, ?_⟩
    · simpa [InputKeysUnique, entries, retiredKeys] using unique
    · intro old found
      obtain ⟨updated, suffix, atRetired, identity, history, trace⟩ := InputKeyExtends.retire key before old found
      exact ⟨updated, suffix, by simpa [InputService.State.entry, entries] using atRetired,
        identity, history, trace⟩

def projectedInputGroups (state : InputService.State) (key : OperationKey) :
    List InputService.AttemptGroup :=
  ((state.entry key).bind InputService.Entry.group).toList

def InputAttemptsAgree (input : InputService.State) (records : List WriteRecord)
    (key : OperationKey) : Prop :=
  (inputAttemptIdentities key records).eraseDups = projectedInputGroups input key

private theorem inputAttemptIdentities_append (key : OperationKey) (before added : List WriteRecord) :
    inputAttemptIdentities key (before ++ added) =
      inputAttemptIdentities key before ++ inputAttemptIdentities key added := by
  simp [inputAttemptIdentities]

private theorem eraseDups_eq_nil (groups : List InputService.AttemptGroup) (empty : groups.eraseDups = []) :
    groups = [] := by
  apply List.eq_nil_iff_forall_not_mem.mpr
  intro group found
  have survived := List.mem_eraseDups.mpr found
  rw [empty] at survived
  exact List.not_mem_nil survived

private theorem eraseDups_repeat (groups : List InputService.AttemptGroup)
    (group : InputService.AttemptGroup) (already : group ∈ groups) :
    (groups ++ [group]).eraseDups = groups.eraseDups := by
  rw [List.eraseDups_append, List.cons_removeAll]
  simp [already]

private theorem noEffectiveGroups (key : OperationKey) (quiet : InputService.NoEffectiveWrites added) :
    inputAttemptIdentities key added = [] := by
  apply List.eq_nil_iff_forall_not_mem.mpr
  intro group present
  obtain ⟨record, stored, selected⟩ := List.mem_filterMap.mp present
  cases effective : record.possiblyEffective
  · simp [effective] at selected
  · have written := List.mem_filter.mpr ⟨stored, effective⟩
    unfold InputService.NoEffectiveWrites at quiet
    rw [quiet] at written
    exact List.not_mem_nil written

private theorem matchingRecordGroup (key : OperationKey) (record : WriteRecord)
    (target : key.matchesInput record.request.target = true) :
    inputAttemptIdentities key [record] =
      if record.possiblyEffective then [record.groupId] else [] := by
  cases effective : record.possiblyEffective <;>
    simp [inputAttemptIdentities, target, effective, WriteRecord.groupId]

private theorem differentRecordGroup (key : OperationKey) (record : WriteRecord)
    (target : key.matchesInput record.request.target = false) :
    inputAttemptIdentities key [record] = [] := by
  simp [inputAttemptIdentities, target]

private theorem inputGroups_prior (groups : List InputService.AttemptGroup)
    (identity : InputService.AttemptGroup) (consistent : groups.eraseDups = [identity]) :
    identity ∈ groups := by
  apply List.mem_eraseDups.mp
  rw [consistent]
  simp

private theorem InputAttemptsAgree.unchangedGroups (valid : InputAttemptsAgree before records key)
    (same : projectedInputGroups after key = projectedInputGroups before key)
    (quiet : inputAttemptIdentities key added = []) :
    InputAttemptsAgree after (records ++ added) key := by
  unfold InputAttemptsAgree
  rw [inputAttemptIdentities_append, quiet, List.append_nil, same]
  exact valid

private theorem InputAttemptsAgree.unchanged (valid : InputAttemptsAgree before records key)
    (same : projectedInputGroups after key = projectedInputGroups before key)
    (quiet : InputService.NoEffectiveWrites added) :
    InputAttemptsAgree after (records ++ added) key :=
  valid.unchangedGroups same (noEffectiveGroups key quiet)

private theorem InputAttemptsAgree.continued (valid : InputAttemptsAgree before records key)
    (same : projectedInputGroups after key = projectedInputGroups before key)
    (prior : projectedInputGroups before key = [record.groupId])
    (target : key.matchesInput record.request.target = true) :
    InputAttemptsAgree after (records ++ [record]) key := by
  have contained := inputGroups_prior _ _ (valid.trans prior)
  unfold InputAttemptsAgree at valid
  unfold InputAttemptsAgree
  rw [inputAttemptIdentities_append, matchingRecordGroup key record target, same]
  cases status : record.possiblyEffective
  · simpa using valid
  · simpa only [status, Bool.true_eq, ↓reduceIte, eraseDups_repeat _ _ contained] using valid

private theorem InputAttemptsAgree.started (valid : InputAttemptsAgree before records key)
    (prior : projectedInputGroups before key = [])
    (introduced : projectedInputGroups after key = [record.groupId])
    (target : key.matchesInput record.request.target = true)
    (effect : record.possiblyEffective = true) :
    InputAttemptsAgree after (records ++ [record]) key := by
  have empty := eraseDups_eq_nil _ (valid.trans prior)
  unfold InputAttemptsAgree
  rw [inputAttemptIdentities_append, empty, matchingRecordGroup key record target, introduced]
  simp [effect]
  rfl

private theorem retireGroups (state : InputService.State) (key : OperationKey) :
    projectedInputGroups (InputService.retire state) key = projectedInputGroups state key := by
  unfold projectedInputGroups
  rw [InputService.retire_entry]
  cases state.entry key with
  | none => rfl
  | some entry =>
      have same : entry.retire.group = entry.group := by
        unfold InputService.Entry.retire
        split <;> rfl
      simp [same]

private theorem InputAttemptsAgree.edit (valid : InputAttemptsAgree before records key)
    (unique : InputKeysUnique before) (edit : InputService.AccountingEdit before after added) :
    InputAttemptsAgree after (records ++ added) key := by
  cases edit with
  | same entries quiet =>
    exact valid.unchanged (by simp [projectedInputGroups, InputService.State.entry, entries]) quiet
  | insert fresh empty entries quiet =>
    apply valid.unchanged _ quiet
    simp only [projectedInputGroups, InputService.State.entry, entries, List.find?_append]
    cases before.entries.find? (fun entry => entry.key == key) <;> simp [empty]
  | retired entries quiet =>
    exact valid.unchanged (by
      have lookup : after.entry key = (InputService.retire before).entry key := by
        simp [InputService.State.entry, entries]
      simpa only [projectedInputGroups, lookup] using retireGroups before key) quiet
  | repeatWrite entries old stored addressed retained =>
    have same : projectedInputGroups after key = projectedInputGroups before key := by
      simp [projectedInputGroups, InputService.State.entry, entries]
    by_cases matchKey : old.key = key
    · have atKey : before.entry key = some old := by
        rw [← matchKey]
        exact memberLookup before.entries old unique stored
      exact valid.continued same (by simp [projectedInputGroups, atKey, retained])
        (by simp [addressed, OperationKey.matchesInput, matchKey])
    · exact valid.unchangedGroups same
        (differentRecordGroup key _ (by simp [addressed, OperationKey.matchesInput, Ne.symm matchKey]))
  | replace old stored changed entries accounted =>
    have oldLookup : before.entry old.key = some old := memberLookup before.entries old unique stored
    by_cases sameKey : old.key = key
    · have atKey : before.entry key = some old := by simpa only [sameKey] using oldLookup
      have updatedKey : changed.next.key = key := changed.sameKey.trans sameKey
      have nextAtKey : after.entry key = some changed.next := by
        unfold InputService.State.entry
        rw [entries, ← updatedKey]
        apply InputService.find_replace_present before.entries changed.next old
        simpa [InputService.State.entry, changed.sameKey] using oldLookup
      cases accounted with
      | quiet uncharged quiet =>
        apply valid.unchanged _ quiet
        simp [projectedInputGroups, atKey, nextAtKey, changed.groupExtended, uncharged]
      | first addressed effective charged unstarted =>
        apply valid.started
        · simp [projectedInputGroups, atKey, unstarted]
        · simp [projectedInputGroups, nextAtKey, changed.groupExtended, charged]
        · simp [addressed, OperationKey.matchesInput, sameKey]
        · exact effective
      | continued addressed retained uncharged =>
        apply valid.continued
        · simp [projectedInputGroups, atKey, nextAtKey, changed.groupExtended, uncharged]
        · simp [projectedInputGroups, atKey, retained]
        · simp [addressed, OperationKey.matchesInput, sameKey]
    · have different : changed.next.key ≠ key := by simpa only [changed.sameKey] using sameKey
      have stableLookup : after.entry key = before.entry key := by
        unfold InputService.State.entry
        rw [entries]
        exact InputService.find_replace_other before.entries changed.next key different
      have same : projectedInputGroups after key = projectedInputGroups before key := by
        simp [projectedInputGroups, stableLookup]
      cases accounted with
      | quiet _ quiet => exact valid.unchanged same quiet
      | first addressed _ _ _ | continued addressed _ _ =>
        exact valid.unchangedGroups same
          (differentRecordGroup key _ (by simp [addressed, OperationKey.matchesInput, Ne.symm sameKey]))

private theorem housekeepingExtends (framed : Housekeeping.InputFrame before after)
    (unique : InputKeysUnique before) (key : OperationKey) :
    InputKeysUnique after ∧ InputKeyExtends key before after := by
  cases framed with
  | unchanged => exact ⟨unique, .refl key before⟩
  | @canceled _ _ _ _ _ plan found _ =>
      refine ⟨?_, .replace found rfl plan.keyUnchanged plan.identityUnchanged plan.historyExtended plan.trace key⟩
      unfold InputKeysUnique Housekeeping.replaceEntry
      rw [replacedKeys]
      exact unique

private theorem retiringExtends (unique : InputKeysUnique before) (key : OperationKey) :
    InputKeysUnique (InputService.retire before) ∧
      InputKeyExtends key before (InputService.retire before) :=
  ⟨by simpa only [InputKeysUnique, retiredKeys] using unique, .retire key before⟩

private theorem shutdownTrailExtends (trail : ShutdownInputTrail before after)
    (unique : InputKeysUnique before) (key : OperationKey) :
    InputKeysUnique after ∧ InputKeyExtends key before after := by
  induction trail with
  | same => exact ⟨unique, .refl key _⟩
  | replace _ found edit ih =>
    refine ⟨?_, ih.2.trans (.replace found rfl edit.keyUnchanged edit.identityUnchanged
      edit.historyExtended edit.trace key)⟩
    unfold InputKeysUnique Housekeeping.replaceEntry
    rw [replacedKeys]
    exact ih.1

private theorem evaluationInputExtends (state : State) (turn : Turn)
    (unique : InputKeysUnique state.input) (key : OperationKey) :
    InputKeysUnique (Frame.evaluationInput state turn) ∧
      InputKeyExtends key state.input (Frame.evaluationInput state turn) := by
  let opened := (reopen state turn).1
  let handled := (serviceHousekeeping opened turn).1
  have openedSafe : InputKeysUnique opened.input ∧ InputKeyExtends key state.input opened.input := by
    rcases Frame.reopen_input state turn with unchanged | retired
    · change opened.input = state.input at unchanged
      rw [unchanged]
      exact ⟨unique, .refl key _⟩
    · change opened.input = InputService.retire state.input at retired
      rw [retired]
      exact retiringExtends unique key
  have handledSafe : InputKeysUnique handled.input ∧ InputKeyExtends key opened.input handled.input := by
    rcases Frame.serviceHousekeeping_input opened turn with unchanged | responded | unavailable
    · change handled.input = opened.input at unchanged
      rw [unchanged]
      exact ⟨openedSafe.1, .refl key _⟩
    · obtain ⟨evidence, _, responded⟩ := responded
      change handled.input = _ at responded
      rw [responded]
      exact housekeepingExtends (Housekeeping.service_input_frame _ _ _ evidence) openedSafe.1 key
    · obtain ⟨_, unavailable⟩ := unavailable
      change handled.input = _ at unavailable
      rw [unavailable, Housekeeping.serviceWithoutResponse_input]
      exact ⟨openedSafe.1, .refl key _⟩
  let transported := (prepareTransport state turn).1
  have transportedSafe : InputKeysUnique transported.input ∧
      InputKeyExtends key state.input transported.input := by
    rw [show transported.input = _ from Frame.prepareTransport_input state turn]
    change InputKeysUnique (if opened.processLost then opened.input
        else if _ then InputService.retire handled.input else handled.input) ∧
      InputKeyExtends key state.input (if opened.processLost then opened.input
        else if _ then InputService.retire handled.input else handled.input)
    split
    · exact openedSafe
    · split
      · obtain ⟨valid, extension⟩ := retiringExtends handledSafe.1 key
        exact ⟨valid, openedSafe.2.trans (handledSafe.2.trans extension)⟩
      · exact ⟨handledSafe.1, openedSafe.2.trans handledSafe.2⟩
  let final := if transported.processLost then transported.input
    else if turn.shutdown then Frame.shutdownPreparedInput (beginDirectorStatus transported turn).1 turn
    else (prepareInbox transported turn).state.input
  change InputKeysUnique final ∧ InputKeyExtends key state.input final
  dsimp only [final]
  by_cases lost : transported.processLost = true
  · rw [ite_eq_left lost]
    exact transportedSafe
  · rw [ite_eq_right lost]
    by_cases closing : turn.shutdown = true
    · rw [ite_eq_left closing]
      let director := (beginDirectorStatus transported turn).1
      have same := (Frame.beginDirectorStatus_stable transported turn).2
      change director.input = transported.input at same
      have directorSafe := transportedSafe.1
      rw [← same] at directorSafe
      obtain ⟨valid, extension⟩ := shutdownTrailExtends (Frame.shutdown_input_trace director turn)
        directorSafe key
      rw [same] at extension
      exact ⟨valid, transportedSafe.2.trans extension⟩
    · rw [ite_eq_right closing, Frame.prepareInbox_input]
      exact transportedSafe

private theorem housekeepingGroups (framed : Housekeeping.InputFrame before after) (key : OperationKey) :
    projectedInputGroups after key = projectedInputGroups before key := by
  cases framed with
  | unchanged => rfl
  | @canceled entry _ _ _ _ plan found _ =>
    have sameKey := plan.keyUnchanged
    by_cases same : plan.next.key = key
    · have oldKey := sameKey.symm.trans same
      have oldSelected : before.entry key = some entry := by
        simpa only [oldKey] using found
      have nextSelected : (Housekeeping.replaceEntry before plan.next).entry key = some plan.next := by
        unfold Housekeeping.replaceEntry InputService.State.entry
        rw [← same]
        apply InputService.find_replace_present before.entries plan.next entry
        simpa [InputService.State.entry, sameKey] using found
      simp [projectedInputGroups, nextSelected, oldSelected, plan.groupUnchanged]
    · unfold projectedInputGroups Housekeeping.replaceEntry InputService.State.entry
      rw [InputService.find_replace_other before.entries plan.next key same]

private theorem shutdownTrailGroups (trail : ShutdownInputTrail before after) (key : OperationKey) :
    projectedInputGroups after key = projectedInputGroups before key := by
  induction trail with
  | same => rfl
  | @replace input entry _ found edit ih =>
    rw [← ih]
    by_cases same : edit.next.key = key
    · have oldKey := edit.keyUnchanged.symm.trans same
      have oldSelected : input.entry key = some entry := by
        simpa only [oldKey] using found
      have nextSelected : (Housekeeping.replaceEntry input edit.next).entry key = some edit.next := by
        unfold Housekeeping.replaceEntry InputService.State.entry
        rw [← same]
        apply InputService.find_replace_present input.entries edit.next entry
        simpa [InputService.State.entry, edit.keyUnchanged] using found
      simp [projectedInputGroups, nextSelected, oldSelected, edit.groupUnchanged]
    · unfold projectedInputGroups Housekeeping.replaceEntry InputService.State.entry
      rw [InputService.find_replace_other input.entries edit.next key same]

private theorem evaluationInputGroups (state : State) (turn : Turn) (key : OperationKey) :
    projectedInputGroups (Frame.evaluationInput state turn) key = projectedInputGroups state.input key := by
  let opened := (reopen state turn).1
  let handled := (serviceHousekeeping opened turn).1
  have first : projectedInputGroups opened.input key = projectedInputGroups state.input key := by
    rcases Frame.reopen_input state turn with same | retired
    · change opened.input = state.input at same
      rw [same]
    · change opened.input = InputService.retire state.input at retired
      rw [retired, retireGroups]
  have second : projectedInputGroups handled.input key = projectedInputGroups opened.input key := by
    rcases Frame.serviceHousekeeping_input opened turn with unchanged | responded | unavailable
    · change handled.input = opened.input at unchanged
      rw [unchanged]
    · obtain ⟨evidence, _, responded⟩ := responded
      change handled.input = _ at responded
      rw [responded]
      exact housekeepingGroups (Housekeeping.service_input_frame _ _ _ evidence) key
    · obtain ⟨_, unavailable⟩ := unavailable
      change handled.input = _ at unavailable
      rw [unavailable, Housekeeping.serviceWithoutResponse_input]
  let transported := (prepareTransport state turn).1
  have third : projectedInputGroups transported.input key = projectedInputGroups state.input key := by
    rw [show transported.input = _ from Frame.prepareTransport_input state turn]
    change projectedInputGroups (if opened.processLost then opened.input
      else if _ then InputService.retire handled.input else handled.input) key = _
    split
    · exact first
    · split
      · rw [retireGroups, second, first]
      · exact second.trans first
  change projectedInputGroups (if transported.processLost then transported.input
    else if turn.shutdown then Frame.shutdownPreparedInput (beginDirectorStatus transported turn).1 turn
    else (prepareInbox transported turn).state.input) key = _
  by_cases lost : transported.processLost = true
  · rw [ite_eq_left lost]
    exact third
  · rw [ite_eq_right lost]
    by_cases closing : turn.shutdown = true
    · rw [ite_eq_left closing]
      let director := (beginDirectorStatus transported turn).1
      have groups := shutdownTrailGroups (Frame.shutdown_input_trace director turn) key
      rw [(Frame.beginDirectorStatus_stable transported turn).2] at groups
      exact groups.trans third
    · rw [ite_eq_right closing, Frame.prepareInbox_input]
      exact third

private theorem stepEndInputExtends (reachable : Reachable turns prior state)
    (stepped : step state turn effects next)
    (unique : InputKeysUnique (Frame.evaluationInput state turn)) (key : OperationKey) :
    InputKeysUnique next.input ∧ InputKeyExtends key (Frame.evaluationInput state turn) next.input := by
  obtain ⟨_, serviced, retired, finished, _, _, _, ordinary⟩ :=
    Frame.evaluate_factor (Frame.reachableNonordinary reachable) stepped
  have servicedSafe : InputKeysUnique serviced ∧
      InputKeyExtends key (Frame.evaluationInput state turn) serviced := by
    rcases ordinary with ⟨unchanged, _⟩ | ⟨context, localEffects, agreement, _⟩
    · change serviced = Frame.evaluationInput state turn at unchanged
      rw [unchanged]
      exact ⟨unique, .refl key _⟩
    · exact InputKeyExtends.table_edit (InputService.service_table_edit agreement) unique key
  change (if retired then InputService.retire serviced else serviced) = next.input at finished
  rw [← finished]
  cases retired
  · exact servicedSafe
  · obtain ⟨valid, extended⟩ := retiringExtends servicedSafe.1 key
    exact ⟨valid, servicedSafe.2.trans extended⟩

private theorem stepInputExtends (reachable : Reachable turns prior state)
    (stepped : step state turn effects next) (unique : InputKeysUnique state.input) (key : OperationKey) :
    InputKeysUnique next.input ∧ InputKeyExtends key state.input next.input := by
  obtain ⟨evaluatedUnique, evaluated⟩ := evaluationInputExtends state turn unique key
  obtain ⟨nextUnique, followed⟩ := stepEndInputExtends reachable stepped evaluatedUnique key
  exact ⟨nextUnique, evaluated.trans followed⟩

private theorem create_input_empty (created : create scenario = .ok state) : state.input = {} := by
  by_cases invalid : scenario.recipient ≤ 0
  · simp [create, invalid] at created
    contradiction
  cases terminal : Terminal.initial scenario.rows scenario.cols with
  | error cause =>
      simp [create, invalid, terminal] at created
      contradiction
  | ok value =>
      cases outer : OuterInput.configureSubmit {} [13] with
      | error cause =>
          simp [create, invalid, terminal, outer] at created
          contradiction
      | ok initial =>
          simp [create, invalid, terminal, outer] at created
          let expected : State :=
            { scenario, terminal := value, outer := initial, requestChannel := scenario.invocation }
          change Except.ok expected = Except.ok state at created
          rw [← Except.ok.inj created]

theorem reachable_input_keys (reachable : Reachable turns effects state) :
    InputKeysUnique state.input := by
  induction reachable with
  | initial created =>
    rw [create_input_empty created]
    simp [InputKeysUnique]
  | extend previous stepped unique =>
    exact (stepInputExtends previous stepped unique ⟨⟨"", "", ⟨0, 0⟩⟩, 0, ""⟩).1

private theorem inputGroups_only_ordinary (key : OperationKey) (records : List WriteRecord) :
    inputAttemptIdentities key (Frame.ordinaryWrites records) = inputAttemptIdentities key records := by
  induction records with
  | nil => rfl
  | cons record rest ih =>
      cases target : record.request.target <;>
        simp [Frame.ordinaryWrites, Frame.isOrdinary, inputAttemptIdentities, OperationKey.matchesInput, target] at ih ⊢
      all_goals simp only [List.filterMap_cons, ih]

private theorem reachable_input_attempts_agree (reachable : Reachable turns effects state)
    (key : OperationKey) : InputAttemptsAgree state.input (Frame.ordinaryWrites state.writes) key := by
  induction reachable with
  | initial created =>
    have empty := create_input_empty created
    have noWrites := (create_message_fields created).2.2.1
    simp [InputAttemptsAgree, Frame.ordinaryWrites, noWrites, projectedInputGroups,
      InputService.State.entry, inputAttemptIdentities, empty] <;> rfl
  | @extend turns prior source turn emitted final previous stepped ih =>
    have valid := reachable_input_keys previous
    have prepared := (evaluationInputExtends source turn valid key).1
    have carried : InputAttemptsAgree (Frame.evaluationInput source turn)
        (Frame.ordinaryWrites source.writes) key := by
      unfold InputAttemptsAgree at ih ⊢
      rw [evaluationInputGroups]
      exact ih
    obtain ⟨_, serviced, retired, finished, added, writes, _, ordinary⟩ :=
      Frame.evaluate_factor (Frame.reachableNonordinary previous) stepped
    change Frame.ordinaryWrites final.writes = Frame.ordinaryWrites source.writes ++ added at writes
    have servicedAgree : InputAttemptsAgree serviced (Frame.ordinaryWrites source.writes ++ added) key := by
      rcases ordinary with ⟨same, empty⟩ | ⟨context, localEffects, called, _⟩
      · change serviced = Frame.evaluationInput source turn at same
        rw [same, empty, List.append_nil]
        exact carried
      · exact carried.edit prepared (InputService.service_accounting_edit called)
    change (if retired then InputService.retire serviced else serviced) = final.input at finished
    rw [writes, ← finished]
    cases retired
    · exact servicedAgree
    · unfold InputAttemptsAgree at servicedAgree ⊢
      change _ = projectedInputGroups (InputService.retire serviced) key
      rw [retireGroups]
      exact servicedAgree

def projectedInputAttempts (state : InputService.State) (key : OperationKey) : Nat :=
  ((state.entry key).map (fun entry => Input.attempts entry.history)).getD 0

theorem input_attempt_count (reachable : Reachable turns effects state) (key : OperationKey) :
    countAttempts key.matchesInput state.writes = projectedInputAttempts state.input key := by
  have correspondence := reachable_input_attempts_agree reachable key
  unfold InputAttemptsAgree at correspondence
  rw [inputGroups_only_ordinary] at correspondence
  change (inputAttemptIdentities key state.writes).eraseDups.length = _
  rw [correspondence]
  unfold projectedInputGroups projectedInputAttempts
  cases state.input.entry key with
  | none => rfl
  | some entry =>
      change entry.group.toList.length = Input.attempts entry.history
      rw [entry.groupExact]
      cases entry.group <;> rfl

theorem at_most_one_input_attempt (reachable : Reachable turns effects state) (key : OperationKey) :
    countAttempts key.matchesInput state.writes ≤ 1 := by
  rw [input_attempt_count reachable key]
  unfold projectedInputAttempts
  cases state.input.entry key with
  | none => decide
  | some entry => exact Input.atMostOneAttempt entry.reachable

private theorem InputKeyExtends.absent_before (extendsKey : InputKeyExtends key before after)
    (absent : after.entry key = none) : before.entry key = none := by
  cases found : before.entry key with
  | none => rfl
  | some old =>
    obtain ⟨_, _, afterFound, _, _, _⟩ := extendsKey old found
    rw [absent] at afterFound
    cases afterFound

private theorem stepWriteAuthorized {id : RequestId} (reachable : Reachable turns prior state)
    (stepped : step state turn effects next) (found : (id, write) ∈ inputWriteRequests key effects) :
    (Frame.evaluationInput state turn).authorizes write := by
  have wanted := (List.mem_filter.mp found).1
  obtain ⟨_, _, _, _, added, _, requests, ordinary⟩ :=
    Frame.evaluate_factor (Frame.reachableNonordinary reachable) stepped
  change (id, write) ∈ Frame.ordinaryRequests effects at wanted
  rcases ordinary with ⟨_, noWrites⟩ | ⟨context, localEffects, agreement, matched⟩
  · change Frame.ordinaryRequests effects = _ at requests
    rw [requests] at wanted
    simp [noWrites] at wanted
  · change Frame.ordinaryRequests effects = Frame.ordinaryRequests localEffects at matched
    rw [matched] at wanted
    have raw := (List.mem_filter.mp wanted).1
    obtain ⟨localEffect, present, request⟩ := List.mem_filterMap.mp raw
    cases localEffect with
    | request requestId operation =>
      cases operation <;> simp [InputService.writeRequestOfEffect] at request
      case ptyWrite issued =>
        obtain ⟨sameId, sameWrite⟩ := request
        cases sameId
        cases sameWrite
        exact InputService.service_write_authorized agreement present
    | _ => simp [InputService.writeRequestOfEffect] at request

private theorem matchingKey {key : OperationKey} {target : WriteTarget} (matched : key.matchesInput target) :
    ∃ inputId, target = .ordinary key inputId := by
  cases target <;> simp [OperationKey.matchesInput] at matched
  rename_i operation inputId
  exact ⟨inputId, by rw [matched]⟩

theorem input_unbound_no_requests (reachable : Reachable turns effects state)
    (key : OperationKey) (absent : state.input.entry key = none) :
    inputWriteRequests key effects = [] := by
  induction reachable with
  | initial _ => rfl
  | @extend priorTurns priorEffects source turn emitted final previous stepped ih =>
    have valid := reachable_input_keys previous
    have extended := (stepInputExtends previous stepped valid key).2
    have previousAbsent := extended.absent_before absent
    rw [input_write_requests_append, ih previousAbsent, List.nil_append]
    apply List.eq_nil_iff_forall_not_mem.mpr
    intro request present
    obtain ⟨id, write⟩ := request
    obtain ⟨_, addressed⟩ := matchingKey (List.mem_filter.mp present).2
    obtain ⟨entry, stored, target, _⟩ := stepWriteAuthorized previous stepped present
    have evaluatedUnique := (evaluationInputExtends source turn valid key).1
    have evaluatedAbsent := (stepEndInputExtends previous stepped evaluatedUnique key).2.absent_before absent
    have sameKey : entry.key = key := (WriteTarget.ordinary.inj (addressed.symm.trans target)).1.symm
    exact InputService.entry_absent evaluatedAbsent entry stored sameKey

private theorem InputKeyExtends.preserveSettled (extended : InputKeyExtends key before after)
    (bound : before.entry key = some old) (settled : old.current.row = .settled disposition) :
    ∃ next, after.entry key = some next ∧ next.identity = old.identity ∧
      next.current.row = .settled disposition ∧ next.current.live.permit = false := by
  obtain ⟨next, suffix, found, identity, _, trace⟩ := extended old bound
  obtain ⟨row, free, _⟩ := Input.settledContinuation old.reachable settled trace
  exact ⟨next, found, identity, row, free⟩

private theorem input_settled_step (reachable : Reachable turns prior state)
    (stepped : step state turn effects next) (key : OperationKey)
    (bound : state.input.entry key = some old) (settled : old.current.row = .settled disposition) :
    ∃ current, next.input.entry key = some current ∧ current.identity = old.identity ∧
      current.current.row = .settled disposition ∧ current.current.live.permit = false ∧
      inputWriteRequests key effects = [] := by
  have unique := reachable_input_keys reachable
  obtain ⟨current, found, identity, row, free⟩ :=
    (stepInputExtends reachable stepped unique key).2.preserveSettled bound settled
  refine ⟨current, found, identity, row, free, ?_⟩
  apply List.eq_nil_iff_forall_not_mem.mpr
  intro request present
  obtain ⟨id, write⟩ := request
  obtain ⟨_, addressed⟩ := matchingKey (List.mem_filter.mp present).2
  obtain ⟨entry, stored, target, permit⟩ := stepWriteAuthorized reachable stepped present
  obtain ⟨evaluatedUnique, projected⟩ := evaluationInputExtends state turn unique key
  obtain ⟨observed, atKey, _, _, idle⟩ := projected.preserveSettled bound settled
  have sameKey : entry.key = key := (WriteTarget.ordinary.inj (addressed.symm.trans target)).1.symm
  have liveEntry := memberLookup (Frame.evaluationInput state turn).entries entry evaluatedUnique stored
  change (Frame.evaluationInput state turn).entry entry.key = some entry at liveEntry
  rw [sameKey, atKey] at liveEntry
  have equal : observed = entry := Option.some.inj liveEntry
  rw [← equal, idle] at permit
  cases permit

theorem settled_input_continuation (reachable : Reachable before prior state)
    (following : Runner.Trace state turns effects next) (key : OperationKey)
    (bound : state.input.entry key = some old) (settled : old.current.row = .settled disposition) :
    ∃ current, next.input.entry key = some current ∧ current.identity = old.identity ∧
      current.current.row = .settled disposition ∧ current.current.live.permit = false ∧
      inputWriteRequests key effects = [] := by
  induction turns generalizing state before prior old effects with
  | nil =>
    have equal := Except.ok.inj following
    cases equal
    exact ⟨old, bound, rfl, settled,
      (Input.settledContinuation old.reachable settled (Input.Trace.nil (s := old.current))).2.1, rfl⟩
  | cons turn tail ih =>
    unfold Runner.Trace Runner.run at following
    cases advanced : evaluate state turn with
    | error cause =>
        rw [advanced] at following
        cases following
    | ok outcome =>
        obtain ⟨middle, firstEffects⟩ := outcome
        rw [advanced] at following
        change (do
          let (last, rest) ← run middle tail
          pure (last, firstEffects ++ rest)) = .ok (next, effects) at following
        cases continued : Runner.run middle tail with
        | error cause =>
            rw [continued] at following
            cases following
        | ok outcome =>
            obtain ⟨last, rest⟩ := outcome
            rw [continued] at following
            have equal : (last, firstEffects ++ rest) = (next, effects) :=
              Except.ok.inj following
            cases equal
            obtain ⟨intermediate, found, identity, stepSettled, _, silent⟩ :=
              input_settled_step reachable advanced key bound settled
            obtain ⟨current, final, finalIdentity, finalSettled, free, tailSilent⟩ :=
              ih (.extend reachable advanced) continued found stepSettled
            exact ⟨current, final, finalIdentity.trans identity, finalSettled, free,
              by simp [input_write_requests_append, silent, tailSilent]⟩

theorem input_projection_continuation (reachable : Reachable before prior state)
    (following : Runner.Trace state turns effects next) (key : OperationKey) :
    InputKeyExtends key state.input next.input := by
  induction turns generalizing state before prior effects with
  | nil =>
    have equal := Except.ok.inj following
    cases equal
    exact .refl key next.input
  | cons turn tail ih =>
    unfold Runner.Trace Runner.run at following
    cases advanced : evaluate state turn with
    | error cause =>
        rw [advanced] at following
        cases following
    | ok outcome =>
        obtain ⟨middle, firstEffects⟩ := outcome
        rw [advanced] at following
        change (do
          let (last, rest) ← run middle tail
          pure (last, firstEffects ++ rest)) = .ok (next, effects) at following
        cases continued : Runner.run middle tail with
        | error cause =>
            rw [continued] at following
            cases following
        | ok outcome =>
            obtain ⟨last, rest⟩ := outcome
            rw [continued] at following
            have equal : (last, firstEffects ++ rest) = (next, effects) :=
              Except.ok.inj following
            cases equal
            have first := (stepInputExtends reachable advanced (reachable_input_keys reachable) key).2
            exact first.trans (ih (.extend reachable advanced) continued)
theorem input_projection (_reachable : Reachable turns effects state) (key : OperationKey) :
    ∀ entry, state.input.entry key = some entry →
      Input.Trace entry.identity (Input.initial entry.identity) entry.history entry.current := by
  intro entry _
  exact entry.reachable

theorem projected_input_attempt_bound (reachable : Reachable turns effects state)
    (key : OperationKey) (bound : state.input.entry key = some entry) :
    Input.attempts entry.history ≤ 1 :=
  Input.atMostOneAttempt (input_projection reachable key entry bound)

theorem projected_input_settled_continuation (reachable : Reachable turns effects state)
    (key : OperationKey) (bound : state.input.entry key = some entry)
    (settled : entry.current.row = .settled disposition)
    (continuation : Input.Trace entry.identity entry.current suffix target) :
    target.row = .settled disposition ∧ target.live.permit = false ∧
      ∀ event ∈ suffix, event.grantsOrWrites = false :=
  Input.settledContinuation (input_projection reachable key entry bound) settled continuation

attribute [spec_entry] inputWriteRequests freshInputAttempts input_attempt_count_append
  input_write_requests_append input_attempts_append input_unknown_write_counts
  input_untouched_write_counts_zero input_suffix_does_not_add_attempt
  InputKeyExtends InputKeyExtends.refl InputKeyExtends.trans
  InputKeyExtends.retire InputKeyExtends.replace InputKeyExtends.insert
  input_projection input_projection_continuation reachable_input_keys InputKeysUnique
  InputKeyExtends.table_edit projectedInputAttempts input_attempt_count at_most_one_input_attempt
  input_unbound_no_requests settled_input_continuation projected_input_attempt_bound
  projected_input_settled_continuation

#print axioms input_projection
#print axioms input_attempt_count_append
#print axioms input_projection_continuation
#print axioms input_attempt_count
#print axioms at_most_one_input_attempt
#print axioms input_unbound_no_requests
#print axioms settled_input_continuation
#print axioms projected_input_attempt_bound
#print axioms projected_input_settled_continuation

end Runner

attribute [guide_entry] Runner.at_most_one_input_attempt Runner.input_unbound_no_requests
  Runner.settled_input_continuation Runner.input_projection
