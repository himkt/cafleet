import Spec.OuterInput
import Spec.Terminal

namespace Drain

def quota : Nat := 16384
def roundLimit : Nat := 8
private def maxCounter : Nat := 18446744073709551615

structure Config where
  inputCapacity : Nat
  displayCapacity : Nat
  deriving DecidableEq, Repr

inductive Mode where
  | forward | retain
  deriving DecidableEq, Repr

structure Request where
  startedAt : Nat
  deadline : Nat
  mode : Mode := .forward
  verifiedChatAt : Option Nat := none
  deriving DecidableEq, Repr

inductive Eligibility where
  | composerEmpty | interaction | held
  deriving DecidableEq, Repr

inductive Visibility where
  | notVisible | visible | unknown
  deriving DecidableEq, Repr

structure Health where
  degraded : Bool
  pendingCount : Nat
  diagnostic : Option String
  eligibility : Eligibility
  visibility : Visibility
  deriving DecidableEq, Repr

structure Proof where
  private mk ::
  instanceId : Nat
  turn : Nat
  acquiredAt : Nat
  humanGeneration : Nat
  pointerGeneration : Nat
  outputSeq : Nat
  childOutputSeq : Nat
  resizeSeq : Nat
  health : Health
  deriving Repr

structure State where
  instanceId : Nat
  terminal : Terminal.State
  outer : OuterInput.State := {}
  display : List UInt8 := []
  deferredChild : List UInt8 := []
  observationRemainder : Option (List UInt8) := none
  parserFenced : Bool := false
  childEof : Bool := false
  childOutputSeq : Nat := 0
  resizeSeq : Nat := 0
  turn : Nat := 0
  proof : Option Proof := none

inductive Read where
  | bytes (data : List UInt8)
  | wouldBlock | interrupted | eof
  | failure (reason : String)
  deriving DecidableEq, Repr

inductive Write where
  | bytes (count : Nat)
  | wouldBlock | interrupted
  | failure (reason : String)
  deriving DecidableEq, Repr

inductive Callback where
  | complete | wouldBlock
  | failure (reason : String)
  deriving DecidableEq, Repr

inductive Endpoint where
  | humanRead (capacity : Nat)
  | manualWrite (bytes : List UInt8)
  | childRead (capacity : Nat)
  | observe (sequence : Nat)
  | parserFailure
  | displayWrite (bytes : List UInt8)
  | displayFlush
  | health
  deriving DecidableEq, Repr

inductive Reply where
  | read (response : Read)
  | write (response : Write)
  | callback (response : Callback)
  | health (response : Option Health)
  deriving DecidableEq, Repr

structure Fact where
  endpoint : Endpoint
  startedAt : Nat
  finishedAt : Nat
  reply : Reply
  deriving DecidableEq, Repr

structure Round where
  startedAt : Nat
  facts : List Fact
  checkedAt : Nat
  deriving DecidableEq, Repr

inductive Outcome where
  | pending (blocker : String)
  | quiescent
  | failed (reason : String) (diagnostics : List String := [])
  deriving DecidableEq, Repr

structure Result where
  state : State
  outcome : Outcome
  completedRounds : Nat
  humanDelta : Nat
  pointerDelta : Nat

structure Observations where
  frames : List (Nat × Terminal.Snapshot)
  fatalFailure : Option String

def outputSeq (state : State) : Nat := (Terminal.snapshot state.terminal).screenSeq

def invalidate (state : State) : Except String State :=
  if state.turn ≥ maxCounter then .error "input drain turn exhausted"
  else .ok { state with turn := state.turn + 1, proof := none }

private def observationComplete (state : State) : Bool :=
  !state.parserFenced && state.observationRemainder.isNone

private structure Budget where
  human : Nat := quota
  manual : Nat := quota
  child : Nat := quota
  display : Nat := quota

private structure Work where
  config : Config
  request : Request
  state : State
  budget : Budget := {}
  now : Nat
  round : Round
  facts : List Fact := []
  outcome : Option Outcome := none
  observed : Array (Nat × Terminal.Snapshot) := #[]
  fatalFailure : Option String := none

private abbrev Machine := StateT Work (Except String)

private def invalid (message : String) : Machine α := fun _ => .error message

private def finish (result : Outcome) : Machine Unit :=
  let fatalFailure := match result with | .failed reason _ => some reason | _ => none
  modify fun work => { work with outcome := some result, fatalFailure }

private def expire : Machine Unit :=
  modify fun work => { work with outcome := some (.failed "input drain deadline expired"), fatalFailure := none }

private def required (condition : Bool) (message : String) : Machine Unit :=
  unless condition do invalid message

private def active : Machine Bool := do
  return (← get).outcome.isNone

private def checkpoint : Machine Bool := do
  let work ← get
  if work.outcome.isSome then return false
  if work.now < work.request.deadline then return true
  expire
  return false

private def next (endpoint : Endpoint) : Machine (Option Reply) := do
  unless ← checkpoint do return none
  let work ← get
  match work.facts with
  | [] =>
    if work.round.checkedAt ≥ work.request.deadline then
      set { work with now := work.round.checkedAt }
      expire
      return none
    invalid s!"missing required drain endpoint {repr endpoint}"
  | fact :: rest =>
    required (fact.endpoint == endpoint) s!"expected {repr endpoint}, got {repr fact.endpoint}"
    required (work.now ≤ fact.startedAt && fact.startedAt ≤ fact.finishedAt &&
      fact.startedAt < work.request.deadline && fact.finishedAt ≤ work.round.checkedAt)
      "nonmonotonic or expired drain endpoint"
    set { work with now := fact.finishedAt, facts := rest }
    return some fact.reply

private def afterEndpoint : Machine Unit := do
  let _ ← checkpoint

private def updateTransport (transform : State → State) : Machine Unit :=
  modify fun work => { work with state := transform work.state }

private def classify (event : OuterInput.Event) : Machine Unit := do
  let work ← get
  let outer := (OuterInput.step work.state.outer work.now event (outputSeq work.state)).1
  if outer.humanGeneration > maxCounter || outer.pointerGeneration > maxCounter then
    finish (.failed "outer input generation exhausted")
  else
    updateTransport fun state => { state with outer }

private def readEndpoint (endpoint : Endpoint) (limit : Nat) : Machine (Option Read) := do
  let reply ← next endpoint
  match reply with
  | none => return none
  | some (.read (.bytes bytes)) =>
    required (!bytes.isEmpty && bytes.length ≤ limit) "read byte count violates buffer capacity"
    return some (.bytes bytes)
  | some (.read (.failure reason)) =>
    finish (.failed reason)
    return none
  | some (.read read) => return some read
  | _ => invalid "read endpoint supplied a nonread response"

private def writeEndpoint (endpoint : Endpoint) (limit : Nat) : Machine Nat := do
  let reply ← next endpoint
  match reply with
  | none => return 0
  | some (.write (.bytes count)) =>
    required (count ≤ limit) "write accepted more bytes than offered"
    if count == 0 then finish (.failed "terminal write made no progress")
    return count
  | some (.write .wouldBlock) | some (.write .interrupted) => return 0
  | some (.write (.failure reason)) =>
    finish (.failed reason)
    return 0
  | _ => invalid "write endpoint supplied a nonwrite response"

private def checkedFlush : Machine Unit := do
  match ← next .displayFlush with
  | none | some (.callback .complete) | some (.callback .wouldBlock) => pure ()
  | some (.callback (.failure reason)) => finish (.failed reason)
  | _ => invalid "display flush supplied a noncallback response"

private def observeBytes (bytes : List UInt8) : Machine Unit := do
  let original := (← get).state
  if original.parserFenced then return
  unless ← checkpoint do
    updateTransport fun state => { state with observationRemainder := some bytes }
    return
  let start := outputSeq original
  if start + bytes.length > maxCounter then
    updateTransport fun state => { state with parserFenced := true }
    match ← next .parserFailure with
    | some (.callback (.failure diagnostic)) =>
      finish (.failed "terminal sequence exhausted" [diagnostic])
    | some (.callback .complete) => finish (.failed "terminal sequence exhausted")
    | none => pure ()
    | _ => invalid "parser failure notification supplied an invalid response"
    return
  let (terminal, frames) := Terminal.feed original.terminal (ByteArray.mk bytes.toArray)
  let frames := if bytes.isEmpty then [Terminal.snapshot original.terminal] else frames
  for frame in frames do
    let consumed := frame.screenSeq - start
    let reply ← next (.observe frame.screenSeq)
    match reply with
    | some (.callback .complete) =>
      modify fun work => { work with observed := work.observed.push (work.now, frame) }
      afterEndpoint
    | some (.callback (.failure reason)) => finish (.failed reason)
    | none => pure ()
    | _ => invalid "screen observer supplied an invalid response"
    unless ← active do
      let parser := Terminal.feedFinal original.terminal (ByteArray.mk (bytes.take consumed).toArray)
      updateTransport fun state => { state with
        terminal := parser
        observationRemainder := some (bytes.drop consumed)
        childOutputSeq := if consumed > 0 then frame.screenSeq else state.childOutputSeq }
      return
  updateTransport fun state => { state with
    terminal := terminal
    childOutputSeq := if bytes.isEmpty then state.childOutputSeq else (Terminal.snapshot terminal).screenSeq }

private def recoverObservation : Machine Unit := do
  let work ← get
  if let some remainder := work.state.observationRemainder then
    required (remainder.length ≤ work.budget.child) "observation remainder exceeds child drain quota"
    modify fun work => { work with
      budget := { work.budget with child := work.budget.child - remainder.length }
      state := { work.state with observationRemainder := none } }
    observeBytes remainder

private def readHuman : Machine (Option Read) := do
  let work ← get
  let capacity := min work.budget.human (work.config.inputCapacity - work.state.outer.retained.length)
  if work.state.outer.outerEof || capacity == 0 then return none
  let read ← readEndpoint (.humanRead capacity) capacity
  match read with
  | some (.bytes bytes) =>
    modify fun work => { work with budget := { work.budget with human := work.budget.human - bytes.length } }
    classify (.read bytes)
  | some .eof => classify .eof
  | _ => pure ()
  afterEndpoint
  return read

private def writeManual : Machine Unit := do
  let work ← get
  let offered := work.state.outer.retained.take work.budget.manual
  if work.request.mode != .forward || offered.isEmpty then return
  let count ← writeEndpoint (.manualWrite offered) offered.length
  let sequence := outputSeq work.state
  let outer ← match OuterInput.forward work.state.outer count sequence (work.request.verifiedChatAt == some sequence) with
    | .ok outer => pure outer
    | .error error => invalid error
  modify fun work => { work with
    budget := { work.budget with manual := work.budget.manual - count }
    state := { work.state with outer } }
  afterEndpoint

private def readChild : Machine (Option Read) := do
  let work ← get
  let capacity := min work.budget.child (work.config.displayCapacity - work.state.display.length)
  if work.state.childEof || capacity == 0 then return none
  let read ← if work.state.deferredChild.isEmpty then readEndpoint (.childRead capacity) capacity else do
    let bytes := work.state.deferredChild.take capacity
    updateTransport fun state => { state with deferredChild := state.deferredChild.drop bytes.length }
    pure (some (.bytes bytes))
  match read with
  | some (.bytes bytes) =>
    modify fun work => { work with
      budget := { work.budget with child := work.budget.child - bytes.length }
      state := { work.state with display := work.state.display ++ bytes } }
    observeBytes bytes
  | some .eof => updateTransport fun state => { state with childEof := true }
  | _ => pure ()
  afterEndpoint
  return read

private def writeDisplay : Machine Unit := do
  let work ← get
  let offered := work.state.display.take work.budget.display
  if offered.isEmpty then return
  let count ← writeEndpoint (.displayWrite offered) offered.length
  modify fun work => { work with
    budget := { work.budget with display := work.budget.display - count }
    state := { work.state with display := work.state.display.drop count } }
  afterEndpoint

private def candidate (human child : Option Read) : Machine Unit := do
  let work ← get
  let state := work.state
  if human == some .interrupted || child == some .interrupted then
    finish (.pending "terminal input interrupted")
  else if state.outer.outerEof then finish (.pending "outer terminal closed")
  else if state.childEof then finish (.pending "native output closed")
  else if work.request.mode == .retain && child == some .wouldBlock &&
      OuterInput.manualPending state.outer state.childOutputSeq then
    finish (.pending "outer input pending")
  else if human == some .wouldBlock && child == some .wouldBlock && state.outer.retained.isEmpty &&
      state.deferredChild.isEmpty && state.display.length < work.config.displayCapacity then
    if OuterInput.hasPendingPrefix state.outer then finish (.pending "terminal reply pending")
    else if OuterInput.manualPending state.outer state.childOutputSeq then
      finish (.pending "outer input pending")
    else if !observationComplete state then finish (.pending "observation incomplete")
    else
      let response ← next .health
      unless ← checkpoint do return
      match response with
      | some (.health none) => finish (.pending "observation health unavailable")
      | some (.health (some health)) =>
        if health.degraded then
          finish (.pending (health.diagnostic.elim "observation degraded" ("observation degraded: " ++ ·)))
        else if health.pendingCount != 0 then finish (.pending "observation transitions pending")
        else
          modify fun work => { work with now := work.round.checkedAt }
          unless ← checkpoint do return
          let atMs := (← get).now
          updateTransport fun state => { state with proof := some ⟨state.instanceId, state.turn, atMs,
            state.outer.humanGeneration, state.outer.pointerGeneration, outputSeq state,
            state.childOutputSeq, state.resizeSeq, health⟩ }
          finish .quiescent
      | _ => invalid "missing or invalid observation-health response"

private def executeRound : Machine Unit := do
  unless ← checkpoint do return
  classify .tick
  unless ← active do return
  let human ← readHuman
  unless ← active do return
  writeManual
  unless ← active do return
  recoverObservation
  unless ← active do return
  let child ← readChild
  unless ← active do return
  writeDisplay
  unless ← active do return
  checkedFlush
  afterEndpoint
  unless ← active do return
  candidate human child

@[spec_entry] def runObserved (config : Config) (initial : State) (request : Request) (trace : List Round) :
    Except String (Result × Observations) := do
  if config.inputCapacity == 0 || config.displayCapacity == 0 then throw "drain capacities must be positive"
  if initial.outer.retained.length > config.inputCapacity || initial.display.length > config.displayCapacity then
    throw "initial drain queues exceed capacity"
  if trace.length > roundLimit then throw "more than eight drain rounds"
  let state ← invalidate initial
  let mut work : Work := { config, request, state, now := request.startedAt, round := ⟨0, [], 0⟩ }
  let mut completed := 0
  if request.startedAt ≥ request.deadline then
    work := { work with outcome := some (.failed "input drain deadline expired") }
  for round in trace do
    if work.outcome.isSome then throw "drain trace continues after its outcome"
    if work.now > round.startedAt || round.startedAt > round.checkedAt then
      throw "nonmonotonic drain round"
    let (_, nextWork) ← executeRound.run { work with round, now := round.startedAt, facts := round.facts }
    if !nextWork.facts.isEmpty then throw "unused drain endpoint response"
    work := { nextWork with now := round.checkedAt }
    if work.outcome.isNone && work.now ≥ request.deadline then
      work := { work with outcome := some (.failed "input drain deadline expired") }
    match work.outcome with
    | some (.failed _ _) => pure ()
    | _ => completed := completed + 1
  if work.outcome.isNone && completed != roundLimit then throw "unfinished drain trace"
  let outcome := work.outcome.getD (.pending "terminal output still arriving")
  return (⟨work.state, outcome, completed, work.state.outer.humanGeneration - initial.outer.humanGeneration,
    work.state.outer.pointerGeneration - initial.outer.pointerGeneration⟩,
    ⟨work.observed.toList, work.fatalFailure⟩)

def run (config : Config) (initial : State) (request : Request) (trace : List Round) : Except String Result :=
  (runObserved config initial request trace).map Prod.fst

def take (state : State) : State × Option Proof := ({ state with proof := none }, state.proof)

def validate (config : Config) (state : State) (proof : Proof) (consumer : OuterInput.Consumer)
    (now deadline : Nat) : Except String Unit := do
  if now ≥ deadline || proof.acquiredAt > now then throw "input drain deadline expired"
  if state.instanceId != proof.instanceId || state.turn != proof.turn || outputSeq state != proof.outputSeq ||
      state.childOutputSeq != proof.childOutputSeq || state.resizeSeq != proof.resizeSeq ||
      state.outer.humanGeneration != proof.humanGeneration then throw "input drain binding changed"
  if (consumer == .verified || consumer == .permission) && state.outer.pointerGeneration != proof.pointerGeneration then
    throw "input drain pointer binding changed"
  OuterInput.validateQuiescence state.outer
  if OuterInput.manualPending state.outer state.childOutputSeq ||
      !observationComplete state || state.childEof || !state.deferredChild.isEmpty ||
      state.display.length ≥ config.displayCapacity then throw "input transport is no longer quiescent"
  if proof.health.degraded || proof.health.pendingCount != 0 || proof.health.diagnostic.isSome then
    throw "observation drain is not healthy"

def authorizeComposer (proof : Proof) : Except String Unit :=
  if proof.health.eligibility == .composerEmpty && proof.health.visibility == .notVisible then .ok ()
  else .error "input drain is not eligible for composer input"

structure Activity where
  humanDelta : Nat
  pointerDelta : Nat
  outputSeq : Nat
  bracketedPaste : Bool
  deriving DecidableEq, Repr

def activity (result : Result) : Activity :=
  let snapshot := Terminal.snapshot result.state.terminal
  ⟨result.humanDelta, result.pointerDelta, snapshot.screenSeq, snapshot.bracketedPaste⟩

def combineAuthority (progress : Result) (keyboard pointer : Except String Unit) : Result :=
  let error := fun code => match code with | .ok () => [] | .error message => [message]
  match error keyboard ++ error pointer with
  | [] => progress
  | first :: rest =>
    let outcome := match progress.outcome with
      | .failed reason diagnostics => .failed reason (diagnostics ++ first :: rest)
      | _ => .failed first rest
    { progress with outcome, state := { progress.state with proof := none } }

attribute [spec_entry] quota roundLimit run invalidate take validate authorizeComposer activity combineAuthority

end Drain

attribute [guide_entry] Drain.runObserved Drain.run Drain.validate
