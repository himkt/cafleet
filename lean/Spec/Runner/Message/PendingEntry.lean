import Spec.Runner.Message.LineageInbox
import Spec.Runner.Message.PendingClosing
import Spec.Runner.Message.PendingLate

namespace Runner

variable {before : State} {turn : Turn} {pending : Accounting} {wait : Nat}

theorem accountingRequest_entryFields {due : Due}
    (selected : accountingRequest before turn due = some (.account pending wait)) :
    before.pending = some pending ∧ before.status = .running ∧
      turn.owner = .verified before.scenario.owner ∧ before.fenced = false ∧
      pending.owner = before.scenario.owner := by
  change (before.pending.bind fun item =>
    if before.status == .running && due.regular && !turn.shutdown && before.owns turn &&
      turn.owner == .verified item.owner then some (Request.account item 0) else none) =
        some (Request.account pending wait) at selected
  cases waiting : before.pending with
  | none =>
    rw [waiting] at selected
    contradiction
  | some item =>
    rw [waiting] at selected
    change (if before.status == .running && due.regular && !turn.shutdown && before.owns turn &&
      turn.owner == .verified item.owner then some (Request.account item 0) else none) =
        some (Request.account pending wait) at selected
    split at selected
    · rename_i ready
      cases selected
      simp only [State.owns, Bool.and_eq_true, beq_iff_eq] at ready
      grind only
    · contradiction

private structure EntryFrame (before after : State) : Prop where
  pending : after.pending = before.pending
  owner : after.scenario.owner = before.scenario.owner
  fenced : after.fenced = before.fenced
  closing : before.closing = none → after.closing = none ∧ after.status = before.status

private theorem EntryFrame.same {after : State}
    (waiting : after.pending = before.pending) (owner : after.scenario.owner = before.scenario.owner)
    (fenced : after.fenced = before.fenced) (closing : after.closing = before.closing)
    (status : after.status = before.status) : EntryFrame before after :=
  ⟨waiting, owner, fenced, fun absent => ⟨closing.trans absent, status⟩⟩

private theorem EntryFrame.trans {middle after : State} (first : EntryFrame before middle)
    (second : EntryFrame middle after) : EntryFrame before after :=
  ⟨second.pending.trans first.pending, second.owner.trans first.owner,
    second.fenced.trans first.fenced, fun absent =>
      let entering := first.closing absent
      let leaving := second.closing entering.1
      ⟨leaving.1, leaving.2.trans entering.2⟩⟩

private theorem reopen_entryFrame (running : before.status = .running)
    (owned : turn.owner = .verified before.scenario.owner) (admitted : entryAdmissible before turn = true) :
    EntryFrame before (reopen before turn).1 := by
  cases opened : turn.reopen with
  | none => simpa only [reopen, opened, Id.run, Pure.pure] using
      (EntryFrame.same (before := before) (after := before) rfl rfl rfl rfl rfl)
  | some scenario =>
    have verified : turn.owner = .verified scenario.owner := by
      delta entryAdmissible at admitted
      simp only [opened] at admitted
      delta canReopen at admitted
      simp only [Bool.and_eq_true, beq_iff_eq] at admitted
      grind only
    have same := OwnerObservation.verified.inj (verified.symm.trans owned)
    have framed : EntryFrame before { before with scenario } := .same rfl same rfl rfl rfl
    simpa [reopen, opened, same, running, Id.run, Pure.pure] using framed

private theorem housekeeping_entryFrame (state : State) (turn : Turn) :
    EntryFrame state (serviceHousekeeping state turn).1 := by
  unfold serviceHousekeeping
  repeat' first | exact EntryFrame.same rfl rfl rfl rfl rfl | dsimp only | split

private theorem insert_entryFrame (state : State) (turn : Turn) (row : Storage.MessageRow) :
    EntryFrame state (insertMessage state turn row).1 := by
  unfold insertMessage
  split <;> exact .same rfl rfl rfl rfl rfl

private theorem late_entryFrame (state : State) (turn : Turn) (reply : Reply) :
    EntryFrame state (lateReply state turn reply false).1 := by
  have fields := lateReply_entryFields_false state turn reply
  exact ⟨lateReply_pending_false state turn reply,
    congrArg Scenario.owner (Identity.lateReply_scenario state turn reply false), fields.1, fields.2⟩

private theorem fold_entryFrame {α : Type} (items : List α) (initial : State × List Effect)
    (emit : State → α → State × List Effect)
    (framed : ∀ state item, EntryFrame state (emit state item).1) :
    EntryFrame initial.1 (items.foldl (fun accumulated item =>
      let next := emit accumulated.1 item
      (next.1, accumulated.2 ++ next.2)) initial).1 := by
  induction items generalizing initial with
  | nil => exact .same rfl rfl rfl rfl rfl
  | cons item rest ih =>
    let next := emit initial.1 item
    exact (framed initial.1 item).trans (ih (next.1, initial.2 ++ next.2))

private theorem prepareTransport_entryFrame
    (selected : accountingRequest before turn (entryDue before turn) = some (.account pending wait))
    (admitted : entryAdmissible before turn = true) : EntryFrame before (prepareTransport before turn).1 := by
  obtain ⟨waiting, running, owned, _, _⟩ := accountingRequest_entryFields selected
  let opening := (reopen before turn).1
  let housed := (serviceHousekeeping opening turn).1
  let ingested := (ingest housed turn).1
  let observed := if observedLost ingested turn then
    { ingested with input := InputService.retire ingested.input } else ingested
  have continued : EntryFrame ingested observed := by
    unfold observed
    split <;> exact .same rfl rfl rfl rfl rfl
  have output : EntryFrame housed ingested := .same rfl rfl rfl rfl rfl
  have throughInput : EntryFrame before observed :=
    ((reopen_entryFrame running owned admitted).trans (housekeeping_entryFrame opening turn)).trans
      (output.trans continued)
  let inserted := turn.inserts.foldl (fun accumulated row =>
    let next := insertMessage accumulated.1 turn row
    (next.1, accumulated.2 ++ next.2)) (observed, [])
  have inserts : EntryFrame observed inserted.1 :=
    fold_entryFrame turn.inserts (observed, []) (fun state row => insertMessage state turn row)
      (fun state row => insert_entryFrame state turn row)
  have noLiteralCompletion : before.pending.isNone = false := by simp [waiting]
  unfold prepareTransport
  dsimp only
  split
  · exact reopen_entryFrame running owned admitted
  rw [noLiteralCompletion]
  exact throughInput.trans (inserts.trans (fold_entryFrame turn.replies (inserted.1, [])
    (fun state reply => lateReply state turn reply false) (fun state reply => late_entryFrame state turn reply)))

theorem accountingRequest_prepareInbox
    (selected : accountingRequest before turn (entryDue before turn) = some (.account pending wait))
    (admitted : entryAdmissible before turn = true) :
    let prepared := prepareInbox (prepareTransport before turn).1 turn
    prepared.state.pending = some pending ∧ prepared.state.scenario.owner = before.scenario.owner := by
  have transported := prepareTransport_entryFrame selected admitted
  have prepared := prepareInbox_fields (prepareTransport before turn).1 turn
  exact ⟨prepared.pending.trans (transported.pending.trans (accountingRequest_entryFields selected).1),
    (congrArg Scenario.owner prepared.scenario).trans transported.owner⟩

theorem accountingRequest_prepareInbox_unfenced
    (selected : accountingRequest before turn (entryDue before turn) = some (.account pending wait))
    (admitted : entryAdmissible before turn = true) :
    (prepareInbox (prepareTransport before turn).1 turn).state.fenced = false :=
  (prepareInbox_fields (prepareTransport before turn).1 turn).fenced.trans
    ((prepareTransport_entryFrame selected admitted).fenced.trans (accountingRequest_entryFields selected).2.2.2.1)

theorem accountingRequest_prepareInbox_running
    (selected : accountingRequest before turn (entryDue before turn) = some (.account pending wait))
    (admitted : entryAdmissible before turn = true) :
    (prepareInbox (prepareTransport before turn).1 turn).state.status = .running := by
  have waiting := (accountingRequest_entryFields selected).1
  have transported := (prepareTransport_entryFrame selected admitted).closing (State.pending_noClosing waiting)
  exact (prepareInbox_status_of_no_closing (prepareTransport before turn).1 turn transported.1).trans
    (transported.2.trans (accountingRequest_entryFields selected).2.1)

attribute [spec_entry] accountingRequest_entryFields accountingRequest_prepareInbox
  accountingRequest_prepareInbox_unfenced accountingRequest_prepareInbox_running

#print axioms accountingRequest_prepareInbox
#print axioms accountingRequest_prepareInbox_unfenced
#print axioms accountingRequest_prepareInbox_running

end Runner
