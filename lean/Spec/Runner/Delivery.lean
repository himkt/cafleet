import Spec.Detector.Submission
import Spec.Runner.Editor
import Spec.Runner.Types

namespace Runner.Delivery

inductive Interaction where
  | clear | candidate | openForm | obscured
  deriving DecidableEq, Repr

def Interaction.reason : Interaction → Option String
  | .clear => none
  | .candidate => some "interaction_candidate"
  | .openForm | .obscured => some "interaction_open"

structure Capability where
  nativeVersion : Option String
  plan : Detector.Plan

private def operation : Input.Kind → Detector.Operation
  | .prompt => .prompt
  | .exec => .exec

def productionCapability (backend : Detector.Backend) (nativeVersion : Option String)
    (kind : Input.Kind) : Capability :=
  ⟨nativeVersion, Detector.submissionPlan backend .member (operation kind)⟩

structure Observation where
  backend : Detector.Backend
  frame : Terminal.Snapshot
  interaction : Interaction
  observerReady : Bool
  earlierInput : Bool
  remainingMs : Nat

inductive StageKind where
  | literal | submit
  deriving DecidableEq, Repr

structure Stage where
  kind : StageKind
  bytes : List UInt8
  settleAfterMs : Nat
  deriving DecidableEq, Repr

structure Program where
  nativeVersion : Option String
  stages : List Stage
  deriving DecidableEq, Repr

def Program.minimumAttemptMs (program : Program) : Nat :=
  (program.stages.map (·.settleAfterMs)).sum + Detector.stageMarginMs +
    Detector.verificationMs

inductive Selection where
  | queued (reason : String)
  | held (reason : String)
  | plainLimit (detail : String)
  | ready (program : Program)
  deriving DecidableEq, Repr

private def bytes (value : String) : List UInt8 := value.toUTF8.data.toList

private def stageBytes (operationPrefix : String) (bracketed : Bool) (body : String) : List UInt8 :=
  bytes operationPrefix ++ (if bracketed then bytes "\x1b[200~" else []) ++ bytes body ++
    (if bracketed then bytes "\x1b[201~" else [])

private def backendName : Detector.Backend → String
  | .claude => "claude"
  | .codex => "codex"
  | .opencode => "opencode"

private def limitError (backend : Detector.Backend) (plan : Detector.Plan)
    (literal : String) (bracketed : Bool) : Option String := do
  if bracketed then none else
    let limit ← plan.limit
    let prefixSize := plan.operationPrefix.utf8ByteSize
    let (actual, maximum, unit) := match limit with
      | .bytes max => (prefixSize + literal.utf8ByteSize, max, "bytes")
      | .scalars max => (plan.operationPrefix.length + literal.length, max, "characters")
    if actual ≤ maximum then none else
      let backend := backendName backend
      let reason := if plan.framing == .bracketedPaste then
          "the native CLI has not enabled bracketed paste"
        else s!"the {backend} profile has no bracketed-paste delivery"
      some s!"the input is {actual} {unit}, above the {backend} plain-input limit of {maximum} {unit}, and {reason}"

def select (cap : Capability) (observation : Observation) (kind : Input.Kind)
    (literal : String) : Except String Selection := do
  let editor := Editor.inspect observation.backend .member observation.frame
  if !observation.observerReady then return .held "observer_unavailable"
  if let some reason := observation.interaction.reason then return .queued reason
  if editor.blocked then return .queued "interaction_open"
  if observation.earlierInput then return .queued "earlier_input"
  let plan := cap.plan
  if observation.frame.rows < (Detector.geometry observation.backend).minRows ||
      observation.frame.cols < (Detector.geometry observation.backend).minCols then
    return .queued "composer_too_small"
  if !editor.ordinaryEligible kind then
    if editor.editor.isNone then return .queued "composer_geometry_unavailable"
    return .queued "composer_busy"
  let bracketed := plan.framing == .bracketedPaste && observation.frame.bracketedPaste
  if let some detail := limitError observation.backend plan literal bracketed then
    return .plainLimit detail
  let literalBytes := stageBytes plan.operationPrefix bracketed literal
  if literalBytes.length + plan.submit.length > 65536 then
    throw "native composer payload exceeds 65536 bytes"
  if !editor.fitsOrdinary kind (plan.operationPrefix ++ literal) then
    return .queued "composer_too_small"
  if observation.remainingMs < Detector.minimumAttemptMs observation.backend then
    return .queued "delivery_budget_exhausted"
  return .ready ⟨cap.nativeVersion,
    [⟨.literal, literalBytes, Detector.literalSettleMs observation.backend⟩, ⟨.submit, plan.submit, 0⟩]⟩

structure Active where
  program : Program
  target : WriteTarget
  attempt : Nat
  deadline : Nat
  cursor : Nat := 0
  stageOffset : Nat := 0
  written : Nat := 0
  readyAt : Nat
  stopped : Option String := none
  deriving DecidableEq, Repr

def Active.start (program : Program) (key : OperationKey) (inputId attempt now deadline : Nat) :
    Active :=
  { program, target := .ordinary key inputId, attempt, deadline, readyAt := now }

structure StageObservation where
  now : Nat
  ownerVerified : Bool
  paneLocked : Bool
  drainVerified : Bool
  observerReady : Bool
  interaction : Interaction
  deriving DecidableEq, Repr

inductive Decision where
  | wait | requeue (reason : String) | stop (reason : String) | complete
  | write (request : WriteRequest)
  deriving DecidableEq, Repr

def Active.holdsPane (active : Active) : Bool :=
  active.written > 0 && active.stopped.isNone && active.cursor < active.program.stages.length

def nextRequest (active : Active) (obs : StageObservation) : Decision := Id.run do
  if let some reason := active.stopped then return .stop reason
  let some stage := active.program.stages[active.cursor]? | return .complete
  if active.deadline ≤ obs.now then
    return if active.written == 0 then .stop "delivery_budget_exhausted"
      else .stop "deadline_expired"
  if !obs.ownerVerified then return .stop "target_changed"
  if let some reason := obs.interaction.reason then
    return if active.written == 0 then .requeue reason else .stop reason
  if !obs.observerReady then
    return if active.written == 0 then .wait else .stop "observer_unavailable"
  if active.written == 0 && active.deadline - obs.now < active.program.minimumAttemptMs then
    return .requeue "delivery_budget_exhausted"
  if !obs.paneLocked then
    return if active.holdsPane then .stop "pane_input_busy" else .wait
  if !obs.drainVerified || obs.now < active.readyAt then return .wait
  let remaining := stage.bytes.drop active.stageOffset
  if remaining.isEmpty then return .stop "ordinary delivery stage is empty"
  let nativeStage := if stage.kind == .submit then WriteStage.submit else .literal
  let offset := if stage.kind == .submit then active.stageOffset else active.written
  return .write ⟨active.target, nativeStage, active.attempt, offset, remaining⟩

inductive Progress where
  | noEffect | firstBytes (count : Nat) | suffix (count : Nat) | unknownFirst | unknownSuffix
  deriving DecidableEq, Repr

structure Advanced where
  next : Active
  progress : Progress
  deriving DecidableEq, Repr

private structure CheckedAdvance (active : Active) where
  output : Advanced
  attempt : output.next.attempt = active.attempt
  target : output.next.target = active.target

private def advanceChecked (active : Active) (obs : StageObservation) (request : WriteRequest)
    (result : WriteResult) : Except String (CheckedAdvance active) := do
  unless nextRequest active obs == .write request do
    throw "ordinary write result does not match current stage authority"
  let some stage := active.program.stages[active.cursor]? | throw "ordinary delivery already completed"
  match result with
  | .noIO | .accepted 0 => return ⟨⟨active, .noEffect⟩, rfl, rfl⟩
  | .failed => return ⟨⟨{ active with stopped := some "write_failed" }, .noEffect⟩, rfl, rfl⟩
  | .possibleIO =>
    return ⟨⟨{ active with stopped := some "write_failed" },
      if active.written == 0 then .unknownFirst else .unknownSuffix⟩, rfl, rfl⟩
  | .accepted (count + 1) =>
    let count := count + 1
    unless count ≤ request.bytes.length do throw "PTY accepted more bytes than requested"
    let next := { active with written := active.written + count }
    let progress := if active.written == 0 then Progress.firstBytes count else .suffix count
    if count == request.bytes.length then
      return ⟨⟨{ next with
        cursor := active.cursor + 1
        stageOffset := 0
        readyAt := obs.now + stage.settleAfterMs }, progress⟩, rfl, rfl⟩
    if stage.kind == .submit then
      return ⟨⟨{ next with stopped := some "short_write" }, progress⟩, rfl, rfl⟩
    return ⟨⟨{ next with stageOffset := active.stageOffset + count }, progress⟩, rfl, rfl⟩

def advance (active : Active) (obs : StageObservation) (request : WriteRequest)
    (result : WriteResult) : Except String Advanced :=
  (advanceChecked active obs request result).map CheckedAdvance.output

theorem preserves_attempt (result : advance active obs request written = .ok advanced) :
    advanced.next.attempt = active.attempt ∧ advanced.next.target = active.target := by
  unfold advance at result
  cases intermediate : advanceChecked active obs request written with
  | error cause =>
    rw [intermediate] at result
    cases result
  | ok checked =>
    rw [intermediate] at result
    have same : checked.output = advanced := Except.ok.inj result
    rw [← same]
    exact ⟨checked.attempt, checked.target⟩

theorem short_submit_stops {active : Active} {obs : StageObservation} {request : WriteRequest}
    {stage : Stage} {count : Nat} (authority : nextRequest active obs = .write request)
    (scheduled : active.program.stages[active.cursor]? = some stage) (submit : stage.kind = .submit)
    (positive : 0 < count) (short : count < request.bytes.length) :
    ∃ advanced, advance active obs request (.accepted count) = .ok advanced ∧
      advanced.next.written = active.written + count ∧
      ∀ later, nextRequest advanced.next later = .stop "short_write" := by
  cases count with
  | zero => contradiction
  | succ count =>
    let next := { active with written := active.written + (count + 1), stopped := some "short_write" }
    let progress := if active.written == 0 then Progress.firstBytes (count + 1) else .suffix (count + 1)
    refine ⟨⟨next, progress⟩, ?_, rfl, fun _ => rfl⟩
    simp [advance, advanceChecked, authority, scheduled, submit, Nat.le_of_lt short,
      Nat.ne_of_lt short, next, progress, Except.map, Pure.pure, Except.pure]

structure Turn where
  observation : StageObservation
  reply : Option (WriteRequest × WriteResult) := none

structure StepView where
  decision : Decision
  progress : Progress
  holdsPane : Bool
  deriving DecidableEq, Repr

def step (active : Active) (turn : Turn) : Except String (Active × StepView) := do
  let decision := nextRequest active turn.observation
  let result ← match decision, turn.reply with
    | .write request, some (reply, outcome) => do
      unless request == reply do throw "ordinary stage response identifies another request"
      advance active turn.observation request outcome
    | .write _, none => throw "ordinary stage has no syscall outcome"
    | .stop cause, none | .requeue cause, none =>
      pure ⟨{ active with stopped := some cause }, .noEffect⟩
    | .complete, none | .wait, none => pure ⟨active, .noEffect⟩
    | _, some _ => throw "ordinary write outcome has no authorized request"
  return (result.next, ⟨decision, result.progress, result.next.holdsPane⟩)

def replay (start : Active) : List Turn → Except String (List StepView)
  | [] => .ok []
  | turn :: rest => do
    let (next, observed) ← step start turn
    return observed :: (← replay next rest)

attribute [spec_entry] productionCapability select Program.minimumAttemptMs Active.start Active.holdsPane
  nextRequest advance preserves_attempt short_submit_stops step replay

end Runner.Delivery
