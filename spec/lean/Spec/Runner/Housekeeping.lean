import Spec.Runner.InputService

namespace Runner.Housekeeping

structure Wait where
  inputId : Nat
  since : Nat
  emitted : Bool := false
  deriving DecidableEq, Repr

structure State where
  nextDue : Nat := 0
  fenced : Bool := false
  blocker : Option Wait := none
  head : Option Wait := none
  deriving DecidableEq, Repr

structure Outcome where
  state : State
  input : InputService.State
  actions : List Action := []
  failure : Option String := none

private def wait (old : Option Wait) (id now : Nat) : Wait :=
  match old with
  | some previous => if previous.inputId == id then previous else ⟨id, now, false⟩
  | none => ⟨id, now, false⟩

private def tickWait (old : Option Wait) (id now : Nat) (blocked : Bool) : Wait × List Action :=
  let current := wait old id now
  if !current.emitted && current.since + 180000 ≤ now then
    ({ current with emitted := true }, [.stalled id current.since now blocked])
  else (current, [])

private def blockerId (owner : Lifecycle.Ownership) (receipts : List Receipt) : Option Nat :=
  let candidates := receipts.filter fun receipt =>
    receipt.key.database == owner.database && receipt.key.run == owner.runId &&
      receipt.row == .uncertain
  ((candidates.map (·.identity.inputId)).mergeSort (· ≤ ·)).head?

private def fifoEntries (input : InputService.State) : Except String (List InputService.Entry) :=
  input.fifo.mapM fun key =>
    match input.entry key with
    | none => .error s!"queued operation {key.key} has no retained receipt"
    | some entry => .ok entry

private def isQueued (entry : InputService.Entry) : Bool :=
  match entry.current.live with
  | .queued => true
  | _ => false

private def isDeferredActive (entry : InputService.Entry) : Bool :=
  match entry.current.live with
  | .armed .deferred _ | .writing .. | .stopped _ => true
  | _ => false

private def isFinalizing (entry : InputService.Entry) : Bool :=
  match entry.current.live with
  | .pending (.settle _) _ => true
  | _ => false

def validateTarget (expected observed : Target) : Except ReadFailure (Option String) := do
  unless observed.owner == expected.owner && observed.running &&
      observed.owner.kind == .runner do
    throw (.fatal "input coordinator no longer owns a running run")
  if observed.runFingerprint != expected.runFingerprint ||
      observed.nativeVersion != expected.nativeVersion then return some "target_changed"
  if observed.memberFleet.isNone || observed.memberFleet != expected.memberFleet then
    return some "target_inactive"
  if !observed.ordinaryMember || observed.placement != expected.placement then
    return some "target_changed"
  observed.lockValid
  return none

private def rowText : Input.Row → String
  | .absent => "absent"
  | .ready => "ready"
  | .inProgress => "in_progress"
  | .accepted => "accepted"
  | .uncertain => "uncertain"
  | .settled _ => "settled"

def validateSweep (expected : Target) (queued : List InputService.Entry) (sweep : Sweep) :
    Except ReadFailure (Option (Nat × Input.Row) × Option String) := do
  let mut changed := none
  for entry in queued do
    let id := entry.identity.inputId
    let some receipt := sweep.receipts.lookup id | throw (.fatal s!"queued input {id} is missing")
    let receipt ← receipt
    unless receipt.identity == entry.identity && receipt.key == entry.key do
      throw (.fatal s!"queued input {id} identity changed")
    if changed.isNone && receipt.row != .ready then changed := some (id, receipt.row)
  let target ← validateTarget expected sweep.target
  sweep.committed
  return (changed, target)

def replaceEntry (input : InputService.State) (entry : InputService.Entry) :
    InputService.State :=
  { input with entries := input.entries.map (fun old => if old.key == entry.key then entry else old) }

private def cancelCheck (entry : InputService.Entry) (now : Nat) : Input.Check :=
  ⟨entry.identity, now, true, true, true, true, false, false, false⟩

structure Cancellation (entry : InputService.Entry) where
  next : InputService.Entry
  source : Input.Source
  keyUnchanged : next.key = entry.key
  identityUnchanged : next.identity = entry.identity
  historyExtended : next.history = entry.history ++ [.retain (.settle source)]
  groupUnchanged : next.group = entry.group
  trace : Input.Trace entry.identity entry.current [.retain (.settle source)] next.current

private def stageCancellation (entry : InputService.Entry) (source : Input.Source) (reason : String)
    (proof : Input.Step entry.identity entry.current (.retain (.settle source)) next) :
    Cancellation entry :=
  let advanced := entry.advance proof
  let retained := { advanced with
    payload := { advanced.payload with literal := "" }
    literal := none
    profile := none
    delivery := none
    closing := none
    awaitingRead := false
    finishReason := some reason }
  ⟨retained, source, rfl, rfl, rfl, rfl, .cons proof .nil⟩

def cancelEntry (entry : InputService.Entry)
    (owner : Lifecycle.Ownership) (now : Nat) (reason : String) :
    Except String (Cancellation entry) := do
  unless entry.key.database == owner.database && entry.identity.epoch == owner.epoch &&
      entry.identity.run == owner.runId do
    throw "ordinary input ownership changed before zero-byte cancellation"
  let check := cancelCheck entry now
  have zero : check.zero entry.identity := ⟨⟨rfl, rfl⟩, rfl⟩
  match source : entry.current with
    | ⟨.ready, .queued, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        let proof : Input.Step entry.identity entry.current (.retain (.settle .ready))
            (Input.owned entry.identity .ready (.pending (.settle .ready) now)) := by
          rw [source]
          simpa [Input.owned, same, check, cancelCheck] using Input.Step.cancelQueued zero
        pure (stageCancellation entry .ready reason proof)
      else throw "queued input owner changed before zero-byte cancellation"
    | ⟨.inProgress, .armed .deferred deadline, some epoch⟩ =>
      if same : epoch = entry.identity.epoch then
        let proof : Input.Step entry.identity entry.current (.retain (.settle .inProgress))
            (Input.owned entry.identity .inProgress (.pending (.settle .inProgress) deadline)) := by
          rw [source]
          simpa [Input.owned, same] using Input.Step.cancelActive (d := deadline) zero
        pure (stageCancellation entry .inProgress reason proof)
      else throw "active input owner changed before zero-byte cancellation"
    | _ => throw "zero-byte cancellation requires a queued or unwritten deferred entry"

theorem cancellation_fragment {entry : InputService.Entry} {plan : Cancellation entry}
    (_result : cancelEntry entry owner now reason = .ok plan) :
    plan.next.key = entry.key ∧ plan.next.identity = entry.identity ∧
      plan.next.history = entry.history ++ [.retain (.settle plan.source)] ∧
      Input.Trace entry.identity entry.current [.retain (.settle plan.source)] plan.next.current :=
  ⟨plan.keyUnchanged, plan.identityUnchanged, plan.historyExtended, plan.trace⟩

theorem cancellation_group {entry : InputService.Entry} {plan : Cancellation entry}
    (_result : cancelEntry entry owner now reason = .ok plan) : plan.next.group = entry.group :=
  plan.groupUnchanged

inductive InputFrame (input : InputService.State) : InputService.State → Prop where
  | unchanged : InputFrame input input
  | canceled {entry : InputService.Entry} {owner : Lifecycle.Ownership} {now : Nat}
      {reason : String} {plan : Cancellation entry}
      (found : input.entry entry.key = some entry)
      (planned : cancelEntry entry owner now reason = .ok plan) :
      InputFrame input (replaceEntry input plan.next)

private structure Work where
  state : State
  actions : List Action := []
  failure : Option String := none

private def Work.outcome (work : Work) (input : InputService.State) : Outcome :=
  ⟨work.state, input, work.actions, work.failure⟩

private structure Framed (input : InputService.State) (evidence : Option Evidence) where
  output : Outcome
  frame : InputFrame input output.input
  unavailable : evidence = none → output.input = input

private def unchanged (input : InputService.State) (evidence : Option Evidence) (work : Work) :
    Framed input evidence :=
  ⟨work.outcome input, .unchanged, fun _ => rfl⟩

private def updateHead (outcome : Work) (queued : List InputService.Entry)
    (now : Nat) (evidence : Evidence) : Work :=
  let previous := outcome.state
  match queued.head? with
  | none => { outcome with state := { previous with head := none } }
  | some entry =>
    if evidence.interaction || previous.blocker.isSome || evidence.belowMinimum ||
        evidence.headTooSmall then { outcome with state := { previous with head := none } }
    else
      let (head, actions) := tickWait previous.head entry.identity.inputId now false
      { outcome with
        state := { previous with head := some head }
        actions := outcome.actions ++ actions }

private def serviceWith (state : State) (input : InputService.State) (now : Nat)
    (owner : Lifecycle.Ownership) (evidence : Option Evidence) :
    Framed input evidence := Id.run do
  let keep := unchanged input evidence
  if state.fenced || now < state.nextDue then return keep ⟨state, [], none⟩
  let start : Work := ⟨{ state with nextDue := now + 1000 }, [], none⟩
  let entries ← match fifoEntries input with
    | .error cause => return keep { start with failure := some cause }
    | .ok entries => pure entries
  let queued := entries.filter isQueued
  let last := start.state
  let blocked ← if queued.isEmpty then
      pure { start with state := { last with blocker := none } }
    else
      let requested := { start with actions := [.readBlocker owner.runId 1000] }
      match evidence.elim (.error .deadline) Evidence.blocker with
      | .error (.fatal cause) => return keep { requested with failure := some cause }
      | .error _ => pure requested
      | .ok receipts =>
        match blockerId owner receipts with
        | none => pure { requested with state := { last with blocker := none } }
        | some id =>
          let (blocker, actions) := tickWait last.blocker id now true
          pure { requested with
            state := { last with blocker := some blocker }
            actions := requested.actions ++ actions }
  if entries.any isFinalizing then return keep blocked
  let active := entries.find? isDeferredActive
  let unwritten := active.filter (fun entry => match entry.current.live with
    | .armed .deferred _ => true
    | _ => false)
  if queued.isEmpty && unwritten.isNone then return keep blocked
  let requested := { blocked with
    actions := blocked.actions ++ [.readSweep (queued.map (·.identity.inputId)) 1000] }
  match present : evidence with
  | none => return keep requested
  | some observed =>
    match observed.sweep >>= validateSweep observed.expected queued with
    | .error (.fatal cause) => return keep { requested with failure := some cause }
    | .error _ => return keep (updateHead requested queued now observed)
    | .ok (some (id, row), _) =>
      let last := requested.state
      return keep { requested with
        state := { last with fenced := true }
        failure := some s!"queued input {id} changed to {rowText row} outside the runner queue" }
    | .ok (none, reason) =>
      let selected := unwritten.or (if active.isNone then queued.head? else none)
      match reason, selected with
      | some reason, some selected =>
        match found : input.entry selected.key with
        | none => return keep { requested with failure := some "selected queue entry disappeared" }
        | some entry =>
          if same : entry.key = selected.key then
            match planned : cancelEntry entry observed.expected.owner now reason with
            | .error cause => return keep { requested with failure := some cause }
            | .ok plan =>
              let action := Action.finalize entry.key entry.identity plan.source reason
              let work := { requested with actions := requested.actions ++ [action] }
              let frame : InputFrame input (replaceEntry input plan.next) :=
                .canceled (by simpa [same] using found) planned
              return ⟨work.outcome (replaceEntry input plan.next), frame, by
                intro missing
                rw [present] at missing
                cases missing⟩
          else return keep { requested with failure := some "selected queue key changed" }
      | _, _ => return keep (updateHead requested queued now observed)

def service (state : State) (input : InputService.State) (now : Nat) (evidence : Evidence) :
    Outcome :=
  (serviceWith state input now evidence.expected.owner (some evidence)).output

def serviceWithoutResponse (state : State) (input : InputService.State) (now : Nat)
    (owner : Lifecycle.Ownership) : Outcome :=
  (serviceWith state input now owner none).output

theorem service_input_frame (state : State) (input : InputService.State) (now : Nat)
    (evidence : Evidence) : InputFrame input (service state input now evidence).input :=
  (serviceWith state input now evidence.expected.owner (some evidence)).frame

theorem serviceWithoutResponse_input (state : State) (input : InputService.State) (now : Nat)
    (owner : Lifecycle.Ownership) : (serviceWithoutResponse state input now owner).input = input :=
  (serviceWith state input now owner none).unavailable rfl

def deferredPreflight (input : InputService.State) : List Action :=
  (input.entries.find? isFinalizing).toList.map (fun entry => .retryFinalization entry.key)

def recordFinalizationFailure (outcome : Outcome) (key : OperationKey)
    (failure : ReadFailure) : Outcome :=
  match outcome.input.entry key with
  | some entry =>
    if isFinalizing entry then
      match failure with
      | .fatal cause => { outcome with
          state := { outcome.state with fenced := true }
          failure := some cause }
      | _ => { outcome with actions := outcome.actions ++ [.retryFinalization key] }
    else { outcome with failure := some "finalization failure refers to a different operation state" }
  | none => { outcome with failure := some "finalization failure refers to an unknown operation" }

def dispatchBlocked (input : InputService.State) (owner : Lifecycle.Ownership) : Bool :=
  input.receipts.any fun receipt =>
    receipt.key.database == owner.database && receipt.key.run == owner.runId &&
      (receipt.row == .inProgress || receipt.row == .uncertain)

def reconcileReady (input : InputService.State) (key : OperationKey) (check : Input.Check)
    (outcome : TransactionResult) : Except String InputService.State := do
  let some entry := input.entry key | throw "queued input is missing"
  unless input.fifo.contains key do throw "input is not queued"
  if !outcome.didCommit then return input
  match source : entry.current with
  | ⟨.ready, .queued, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      if guard : check.observed = entry.identity ∧ check.exclusive = true ∧
          check.paneLocked = true ∧ check.synchronized = true ∧ check.zeroBytes = true then
        let transition : Input.Step entry.identity entry.current (.reconcile .notSubmitted)
            (Input.owned entry.identity (.settled .notSubmitted) .cached) := by
          rw [source]
          simpa [Input.owned, same] using (Input.Step.reconcile (i := entry.identity)
            (l := .queued) (a := .notSubmitted) ⟨⟨guard.1, guard.2.1⟩, guard.2.2.1,
              guard.2.2.2.1⟩ .ready rfl trivial rfl (fun _ => guard.2.2.2.2))
        let advanced := entry.advance transition
        let next := replaceEntry input { advanced with payload := { advanced.payload with literal := "" } }
        return { next with fifo := next.fifo.filter (· != key) }
    throw "queued input ownership or zero-byte proof changed"
  | _ => throw "queued input is no longer ready"

inductive Stage where
  | zeroBytes | partialBytes | unknown | submitted
  deriving DecidableEq, Repr

structure FailureBookkeeping where
  entry : InputService.Entry
  original : String
  diagnostic : Option String := none
  request : Option (Nat × ReceiptRequest) := none
  publish : Option (Stage × Nat × String) := none

def bookkeepingDeadline (now deadline : Nat) : Nat :=
  if now < deadline then deadline else now + 1000

private def failedWrite (entry : InputService.Entry) (now deadline : Nat) (source : String)
    (write : Except String Unit) (progress : Input.Progress)
    (stopped : entry.current = Input.owned entry.identity .inProgress (.stopped progress)) :
    FailureBookkeeping :=
  let (stage, count) := match progress with
    | .zero => (Stage.zeroBytes, 0)
    | .unknown => (.unknown, 0)
    | .positive n => (if entry.submitted then .submitted else .partialBytes, n)
  if stage == .zeroBytes then ⟨entry, source, none, none, none⟩
  else
    let stop := entry.finishReason.getD "write_failed"
    let operation := some (bookkeepingDeadline now deadline, ReceiptRequest.record entry.identity .uncertain)
    match write with
    | .error diagnostic =>
      let proof : Input.Step entry.identity entry.current .bookkeepingFailed entry.current := by
        rw [stopped]
        exact .bookkeepingFailed
      ⟨entry.advance proof, source, some diagnostic, operation, none⟩
    | .ok () =>
      let check := cancelCheck entry now
      let proof : Input.Step entry.identity entry.current .uncertain
          (Input.owned entry.identity .uncertain (.stopped progress)) := by
        rw [stopped]
        exact .uncertain (g := check) rfl
      let next := { entry.advance proof with
        literal := none
        profile := none
        delivery := none
        verification := none
        finishReason := some stop }
      ⟨next, source, none, operation, some (stage, count, stop)⟩

def immediateFailure (entry : InputService.Entry) (now deadline : Nat) (original : String)
    (write : Except String Unit) : FailureBookkeeping := Id.run do
  if entry.deferredAttemptStarted then return ⟨entry, original, none, none, none⟩
  match status : entry.current with
  | ⟨.inProgress, .writing due count, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      let interrupt : Input.Step entry.identity entry.current .interrupt
          (Input.owned entry.identity .inProgress (.stopped (.positive count))) := by
        rw [status]
        simpa [Input.owned, same] using
          (Input.Step.interrupt (i := entry.identity) (d := due) (n := count))
      let stopped := entry.advance interrupt
      return failedWrite stopped now deadline original write (.positive count) rfl
    else return ⟨entry, original, none, none, none⟩
  | ⟨.inProgress, .stopped progress, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      return failedWrite entry now deadline original write progress (by simpa [Input.owned, same] using status)
    else return ⟨entry, original, none, none, none⟩
  | _ => return ⟨entry, original, none, none, none⟩

theorem service_before_due (state : State) (input : InputService.State) (now : Nat)
    (evidence : Evidence) (early : now < state.nextDue) :
    service state input now evidence = ⟨state, input, [], none⟩ := by
  simp [service, serviceWith, early]
  rfl

theorem bookkeeping_at_deadline (deadline : Nat) :
    bookkeepingDeadline deadline deadline = deadline + 1000 := by
  simp [bookkeepingDeadline]

attribute [spec_entry] validateTarget validateSweep service serviceWithoutResponse
  cancelEntry cancellation_fragment cancellation_group deferredPreflight recordFinalizationFailure dispatchBlocked
  InputFrame replaceEntry service_input_frame serviceWithoutResponse_input
  reconcileReady bookkeepingDeadline immediateFailure service_before_due bookkeeping_at_deadline

end Runner.Housekeeping
