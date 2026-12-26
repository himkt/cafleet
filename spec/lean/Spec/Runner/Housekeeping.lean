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
  | .armed .deferred _ | .pending .beginAttempt _ | .pending .restore _ | .writing .. | .stopped _ => true
  | _ => false

private def isFinalizing (entry : InputService.Entry) : Bool :=
  match entry.current.live with
  | .pending (.settle _) _ => true
  | _ => false

private def needsCancellationRead (entry : InputService.Entry) : Bool :=
  match entry.current.live with
  | .pending .beginAttempt _ | .pending .restore _ => true
  | _ => false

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
    if entry.awaitingRead && receipt.row == .ready && receipt.metadata != entry.metadata then
      throw (.fatal s!"queued input {id} metadata changed")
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
  deadline : Nat
  keyUnchanged : next.key = entry.key
  identityUnchanged : next.identity = entry.identity
  historyExtended : next.history = entry.history ++ [.retain (.settle source)]
  groupUnchanged : next.group = entry.group
  pending : next.current = Input.owned entry.identity source.row (.pending (.settle source) deadline)
  trace : Input.Trace entry.identity entry.current [.retain (.settle source)] next.current

private def stageCancellation (entry : InputService.Entry) (source : Input.Source) (reason : String)
    (proof : Input.Step entry.identity entry.current (.retain (.settle source))
      (Input.owned entry.identity source.row (.pending (.settle source) deadline))) :
    Cancellation entry :=
  let advanced := entry.advance proof
  let retained := { advanced with
    payload := { advanced.payload with literal := "" }
    literal := none
    profile := none
    delivery := none
    pendingProgram := none
    closing := none
    verification := none
    awaitingRead := false
    finishReason := some reason }
  ⟨retained, source, deadline, rfl, rfl, rfl, rfl, rfl, .cons proof .nil⟩

private def cancelReadyOrArmed (entry : InputService.Entry)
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

structure ShutdownEdit (entry : InputService.Entry) where
  next : InputService.Entry
  events : List Input.Event
  keyUnchanged : next.key = entry.key
  identityUnchanged : next.identity = entry.identity
  groupUnchanged : next.group = entry.group
  historyExtended : next.history = entry.history ++ events
  trace : Input.Trace entry.identity entry.current events next.current

private theorem appendShutdownTrace (first : Input.Trace identity source firstEvents middle)
    (later : Input.Trace identity middle suffix destination) :
    Input.Trace identity source (firstEvents ++ suffix) destination := by
  induction first with
  | nil => exact later
  | cons step _ next => exact .cons step (next later)

private def checkShutdownReceipt (entry : InputService.Entry) (owner : Lifecycle.Ownership)
    (confirmed : Receipt) (row : Input.Row) (metadata : ReceiptMetadata) : Except String Unit := do
  unless entry.key.database == owner.database && entry.key.run == owner.runId &&
      entry.identity.run == owner.runId && entry.identity.epoch == owner.epoch && entry.identity.key == entry.key.key do
    throw "shutdown receipt ownership changed"
  unless confirmed == ⟨entry.key, entry.identity, row, metadata⟩ do
    throw "shutdown receipt differs from the exact committed result"

private def finishShutdownEntry (entry : InputService.Entry) (metadata : ReceiptMetadata)
    (reason : String := "runner_stopped") : InputService.Entry :=
  { entry with
    payload := { entry.payload with literal := "" }
    metadata
    literal := none
    profile := none
    delivery := none
    pendingProgram := none
    closing := none
    verification := none
    awaitingRead := false
    finishReason := some reason }

private def requireZeroByteShutdown (entry : InputService.Entry) : Except String Unit := do
  unless entry.group.isNone && entry.metadata.deferred.isSome && entry.metadata.stopCause.isNone do
    throw "shutdown cancellation requires deferred zero-byte provenance"

def confirmShutdownReady (entry : InputService.Entry) (owner : Lifecycle.Ownership)
    (observed : Receipt) : Except String Unit := do
  requireZeroByteShutdown entry
  checkShutdownReceipt entry owner observed .ready entry.metadata

private def stagePendingCancellation {source : Input.Source} {change : Input.Change} {deadline : Nat}
    (entry : InputService.Entry) (now : Nat) (reason : String)
    (current : entry.current = Input.owned entry.identity source.row (.pending change deadline))
    (unresolved : change = .beginAttempt ∨ change = .restore)
    (exactRow : source.row = change.source ∨ source.row = change.destination) : Cancellation entry :=
  let check := cancelCheck entry now
  have zero : check.zero entry.identity := ⟨⟨rfl, rfl⟩, rfl⟩
  let staged : Input.Step entry.identity entry.current (.retain (.settle source))
      (Input.owned entry.identity source.row (.pending (.settle source) deadline)) :=
    current.symm ▸ Input.Step.shutdownPending zero unresolved exactRow
  stageCancellation entry source reason staged

private def cancelPending (entry : InputService.Entry) (owner : Lifecycle.Ownership) (now : Nat)
    (reason : String) (observed : Receipt) : Except String (Cancellation entry) := do
  requireZeroByteShutdown entry
  checkShutdownReceipt entry owner observed entry.current.row entry.metadata
  match current : entry.current with
  | ⟨row, .pending change deadline, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      if unresolved : change = .beginAttempt ∨ change = .restore then
        if ready : row = .ready then
          have exactRow : Input.Source.ready.row = change.source ∨ Input.Source.ready.row = change.destination := by
            rcases unresolved with beginning | restoring
            · exact .inl (by rw [beginning]; rfl)
            · exact .inr (by rw [restoring]; rfl)
          return stagePendingCancellation entry now reason (source := .ready)
            (change := change) (deadline := deadline) (by simp [current, ready, same, Input.owned, Input.Source.row])
            unresolved exactRow
        if progress : row = .inProgress then
          have exactRow : Input.Source.inProgress.row = change.source ∨
              Input.Source.inProgress.row = change.destination := by
            rcases unresolved with beginning | restoring
            · exact .inr (by rw [beginning]; rfl)
            · exact .inl (by rw [restoring]; rfl)
          return stagePendingCancellation entry now reason (source := .inProgress)
            (change := change) (deadline := deadline)
            (by simp [current, progress, same, Input.owned, Input.Source.row])
            unresolved exactRow
        throw "unresolved shutdown receipt has an unexpected source or destination row"
      else throw "shutdown staging requires an unresolved begin or restore"
    else throw "pending shutdown receipt belongs to a different epoch"
  | _ => throw "shutdown staging requires an owned pending receipt"

def cancelEntry (entry : InputService.Entry) (owner : Lifecycle.Ownership) (now : Nat)
    (reason : String) (observed : Option Receipt := none) : Except String (Cancellation entry) :=
  match observed with
  | none => cancelReadyOrArmed entry owner now reason
  | some receipt => cancelPending entry owner now reason receipt

theorem cancellation_fragment {entry : InputService.Entry} {plan : Cancellation entry}
    (_result : cancelEntry entry owner now reason = .ok plan) :
    plan.next.key = entry.key ∧ plan.next.identity = entry.identity ∧
      plan.next.history = entry.history ++ [.retain (.settle plan.source)] ∧
      Input.Trace entry.identity entry.current [.retain (.settle plan.source)] plan.next.current :=
  ⟨plan.keyUnchanged, plan.identityUnchanged, plan.historyExtended, plan.trace⟩

theorem cancellation_group {entry : InputService.Entry} {plan : Cancellation entry}
    (_result : cancelEntry entry owner now reason = .ok plan) : plan.next.group = entry.group :=
  plan.groupUnchanged

def shutdownPending (entry : InputService.Entry) (owner : Lifecycle.Ownership) (now : Nat)
    (observed : Receipt) : Except String (ShutdownEdit entry) := do
  let plan ← cancelPending entry owner now "runner_stopped" observed
  return ⟨plan.next, [.retain (.settle plan.source)], plan.keyUnchanged, plan.identityUnchanged,
    plan.groupUnchanged, plan.historyExtended, plan.trace⟩

private def shutdownPublish {before : Input.Source} {deadline : Nat}
    (entry : InputService.Entry) (metadata : ReceiptMetadata) (reason : String)
    (source : entry.current = Input.owned entry.identity (.settled .notSubmitted)
      (.pending (.settle before) deadline)) : ShutdownEdit entry :=
  let check := cancelCheck entry 0
  let publish : Input.Step entry.identity entry.current .publish
      (Input.owned entry.identity (.settled .notSubmitted) .cached) :=
    source.symm ▸ Input.Step.publish (g := check) rfl
  let next := finishShutdownEntry (entry.advance publish) metadata reason
  ⟨next, [.publish], rfl, rfl, rfl, rfl, .cons publish .nil⟩

private def shutdownCommit {before : Input.Source} {deadline : Nat}
    (entry : InputService.Entry) (metadata : ReceiptMetadata) (reason : String)
    (now : Nat) (lostAck publish : Bool)
    (source : entry.current = Input.owned entry.identity before.row
      (.pending (.settle before) deadline)) : ShutdownEdit entry := by
  let change := Input.Change.settle before
  let event := if lostAck then Input.Event.lostAck change else .commit change
  let check := cancelCheck entry now
  have zero : check.zero entry.identity := ⟨⟨rfl, rfl⟩, rfl⟩
  have due : change.due check deadline := trivial
  have stored : Input.Step entry.identity entry.current event
      (Input.owned entry.identity (.settled .notSubmitted) (.pending change deadline)) := by
    rw [source]
    cases lostAck
    · exact .commit zero due
    · exact .lostAck zero due
  have quiet : event.attempts = 0 := by cases lostAck <;> rfl
  let durable := { finishShutdownEntry (entry.advance stored quiet) metadata reason with awaitingRead := true }
  let published := shutdownPublish durable metadata reason (before := before) (deadline := deadline) rfl
  have history : published.next.history = entry.history ++ (event :: published.events) := by
    rw [published.historyExtended]
    change (entry.history ++ [event]) ++ published.events = _
    rw [List.append_assoc]
    rfl
  exact if publish then
    ⟨published.next, event :: published.events, published.keyUnchanged, published.identityUnchanged,
      published.groupUnchanged, history, .cons stored published.trace⟩
  else ⟨durable, [event], rfl, rfl, rfl, rfl, .cons stored .nil⟩

private def shutdownZeroByteResult (entry : InputService.Entry) (owner : Lifecycle.Ownership) (now : Nat)
    (committed : Receipt) (lostAck publish : Bool) : Except String (ShutdownEdit entry) := do
  requireZeroByteShutdown entry
  match state : entry.current with
  | ⟨row, .pending (.settle source) deadline, some epoch⟩ =>
    let reason := entry.finishReason.getD "runner_stopped"
    let metadata := entry.metadata.cancel reason
    checkShutdownReceipt entry owner committed (.settled .notSubmitted) metadata
    if same : epoch = entry.identity.epoch then
      if first : row = source.row then
        return shutdownCommit entry metadata reason now lostAck publish
          (before := source) (deadline := deadline) (by simp [state, first, same, Input.owned])
      if done : row = .settled .notSubmitted then
        if publish then
          return shutdownPublish entry metadata reason (before := source) (deadline := deadline)
            (by simp [state, done, same, Input.owned])
        else
          let next := { finishShutdownEntry entry metadata reason with awaitingRead := true }
          return ⟨next, [], rfl, rfl, rfl, (List.append_nil _).symm, .nil⟩
      throw "pending shutdown settlement has an unexpected receipt row"
    else throw "pending shutdown settlement belongs to a different epoch"
  | _ =>
    let reason := "runner_stopped"
    let metadata := entry.metadata.cancel reason
    checkShutdownReceipt entry owner committed (.settled .notSubmitted) metadata
    let staged ← cancelEntry entry owner now reason
    let published := shutdownCommit staged.next metadata reason now lostAck publish
      (before := staged.source) (deadline := staged.deadline) (by rw [staged.identityUnchanged]; exact staged.pending)
    let events := [.retain (.settle staged.source)] ++ published.events
    have history : published.next.history = entry.history ++ events := by
      rw [published.historyExtended, staged.historyExtended, List.append_assoc]
    return ⟨published.next, events, published.keyUnchanged.trans staged.keyUnchanged,
      published.identityUnchanged.trans staged.identityUnchanged, published.groupUnchanged.trans staged.groupUnchanged,
      history, appendShutdownTrace staged.trace (staged.identityUnchanged ▸ published.trace)⟩

def shutdownZeroByte (entry : InputService.Entry) (owner : Lifecycle.Ownership) (now : Nat)
    (confirmed : Receipt) (lostAck : Bool := false) : Except String (ShutdownEdit entry) :=
  shutdownZeroByteResult entry owner now confirmed lostAck true

def shutdownZeroByteCommitted (entry : InputService.Entry) (owner : Lifecycle.Ownership) (now : Nat)
    (committed : Receipt) : Except String (ShutdownEdit entry) :=
  shutdownZeroByteResult entry owner now committed true false

private def shutdownWritten (entry : InputService.Entry) (metadata : ReceiptMetadata)
    (source : entry.current = Input.owned entry.identity .inProgress (.writing deadline offset)) :
    ShutdownEdit entry := by
  have interrupted : Input.Step entry.identity entry.current .interrupt
      (Input.owned entry.identity .inProgress (.stopped (.positive offset))) := source.symm ▸ Input.Step.interrupt
  let stopped := entry.advance interrupted
  let check := cancelCheck entry 0
  have recorded : Input.Step entry.identity stopped.current .uncertain
      (Input.owned entry.identity .uncertain (.stopped (.positive offset))) := .uncertain (g := check) rfl
  let next := finishShutdownEntry (stopped.advance recorded) metadata
  refine ⟨next, [.interrupt, .uncertain], rfl, rfl, rfl, ?_, .cons interrupted (.cons recorded .nil)⟩
  change (entry.history ++ [.interrupt]) ++ [.uncertain] = _
  rw [List.append_assoc]
  rfl

private def shutdownStopped (entry : InputService.Entry) (metadata : ReceiptMetadata)
    (source : entry.current = Input.owned entry.identity .inProgress (.stopped progress)) :
    ShutdownEdit entry :=
  let check := cancelCheck entry 0
  let recorded : Input.Step entry.identity entry.current .uncertain
      (Input.owned entry.identity .uncertain (.stopped progress)) := source.symm ▸ Input.Step.uncertain (g := check) rfl
  let next := finishShutdownEntry (entry.advance recorded) metadata
  ⟨next, [.uncertain], rfl, rfl, rfl, rfl, .cons recorded .nil⟩

def shutdownPossible (entry : InputService.Entry) (owner : Lifecycle.Ownership)
    (confirmed : Receipt) : Except String (ShutdownEdit entry) := do
  unless entry.group.isSome do throw "shutdown uncertainty requires a possible PTY effect"
  let metadata := { entry.metadata with stopCause := some .runnerStopped }
  checkShutdownReceipt entry owner confirmed .uncertain metadata
  match source : entry.current with
  | ⟨.inProgress, .writing deadline offset, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      return shutdownWritten entry metadata (by simpa [Input.owned, same] using source)
    else throw "shutdown writer epoch changed"
  | ⟨.inProgress, .stopped .unknown, some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      return shutdownStopped entry metadata (by simpa [Input.owned, same] using source)
    else throw "shutdown writer epoch changed"
  | ⟨.inProgress, .stopped (.positive offset), some epoch⟩ =>
    if same : epoch = entry.identity.epoch then
      return shutdownStopped entry metadata (by simpa [Input.owned, same] using source)
    else throw "shutdown writer epoch changed"
  | _ => throw "shutdown uncertainty requires a writing or interrupted ordinary receipt"

inductive InputFrame (input : InputService.State) : InputService.State → Prop where
  | unchanged : InputFrame input input
  | canceled {entry : InputService.Entry} {owner : Lifecycle.Ownership} {now : Nat}
      {reason : String} {observed : Option Receipt} {plan : Cancellation entry}
      (found : input.entry entry.key = some entry)
      (planned : cancelEntry entry owner now reason observed = .ok plan) :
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
  if state.fenced || now < state.nextDue || input.pendingAdmission.isSome || input.admissionFenced then
    return keep ⟨state, [], none⟩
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
    | .armed .deferred _ | .pending .beginAttempt _ | .pending .restore _ => true
    | _ => false)
  if queued.isEmpty && unwritten.isNone then return keep blocked
  let readIds := (queued ++ (unwritten.filter needsCancellationRead).toList).map (·.identity.inputId)
  let requested := { blocked with actions := blocked.actions ++ [.readSweep readIds 1000] }
  match present : evidence with
  | none => return keep requested
  | some observed =>
    match observed.sweep >>= fun sweep => do
      let result ← validateSweep observed.expected queued sweep
      pure (sweep, result) with
    | .error (.fatal cause) => return keep { requested with failure := some cause }
    | .error _ => return keep (updateHead requested queued now observed)
    | .ok (_, some (id, row), _) =>
      let last := requested.state
      return keep { requested with
        state := { last with fenced := true }
        failure := some s!"queued input {id} changed to {rowText row} outside the runner queue" }
    | .ok (sweep, none, reason) =>
      let selected := unwritten.or (if active.isNone then queued.head? else none)
      match reason, selected with
      | some reason, some selected =>
        match found : input.entry selected.key with
        | none => return keep { requested with failure := some "selected queue entry disappeared" }
        | some entry =>
          if same : entry.key = selected.key then
            let receipt ← if needsCancellationRead entry then
                match sweep.receipts.lookup entry.identity.inputId with
                | some (.ok receipt) => pure (some receipt)
                | some (.error (.fatal cause)) => return keep { requested with failure := some cause }
                | _ => return keep requested
              else pure none
            match planned : cancelEntry entry observed.expected.owner now reason receipt with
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


theorem service_before_due (state : State) (input : InputService.State) (now : Nat)
    (evidence : Evidence) (early : now < state.nextDue) :
    service state input now evidence = ⟨state, input, [], none⟩ := by
  simp [service, serviceWith, early]
  rfl

theorem bookkeeping_at_deadline (deadline : Nat) :
    bookkeepingDeadline deadline deadline = deadline + 1000 := by
  simp [bookkeepingDeadline]

attribute [spec_entry] validateSweep service serviceWithoutResponse
  cancelEntry cancellation_fragment cancellation_group deferredPreflight recordFinalizationFailure dispatchBlocked
  InputFrame replaceEntry service_input_frame serviceWithoutResponse_input
  reconcileReady service_before_due bookkeeping_at_deadline
  ShutdownEdit shutdownPending shutdownZeroByte shutdownZeroByteCommitted shutdownPossible

end Runner.Housekeeping

attribute [guide_entry] Runner.Housekeeping.bookkeeping_at_deadline Runner.Housekeeping.InputFrame
  Runner.Housekeeping.replaceEntry Runner.Housekeeping.service
  Runner.Housekeeping.serviceWithoutResponse Runner.Housekeeping.validateSweep
