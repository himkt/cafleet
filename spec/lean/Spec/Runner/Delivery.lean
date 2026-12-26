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
  plan : Option Detector.Plan
  verifiedComposer : Bool

private def operation : Input.Kind → Detector.Operation
  | .prompt => .prompt
  | .exec => .exec

def productionCapability (backend : Detector.Backend) (nativeVersion : Option String)
    (kind : Input.Kind) : Capability :=
  ⟨nativeVersion, some (Detector.submissionPlan backend .member (operation kind)), true⟩

structure Observation where
  backend : Detector.Backend
  frame : Terminal.Snapshot
  interaction : Interaction
  observerReady : Bool
  earlierInput : Bool
  remainingMs : Nat

inductive Method where
  | profile | fallback
  deriving DecidableEq, Repr

inductive StageKind where
  | escape | literal | submit
  deriving DecidableEq, Repr

structure Stage where
  kind : StageKind
  bytes : List UInt8
  settleAfterMs : Nat
  deriving DecidableEq, Repr

structure Program where
  method : Method
  reason : Option String
  verified : Bool
  nativeVersion : Option String
  stages : List Stage
  deriving DecidableEq, Repr

def Program.minimumAttemptMs (program : Program) : Nat :=
  (program.stages.map (·.settleAfterMs)).sum + Detector.stageMarginMs +
    (if program.verified then Detector.verificationMs else 0)

inductive Selection where
  | queued (reason : String)
  | held (reason : String)
  | plainLimit (detail : String)
  | ready (program : Program)
  deriving DecidableEq, Repr

private def prefixFor : Input.Kind → String
  | .prompt => ""
  | .exec => "! "

private def bytes (value : String) : List UInt8 := value.toUTF8.data.toList

private def stageBytes (kind : Input.Kind) (bracketed : Bool) (body : String) : List UInt8 :=
  bytes (prefixFor kind) ++ (if bracketed then bytes "\x1b[200~" else []) ++ bytes body ++
    (if bracketed then bytes "\x1b[201~" else [])

private def backendName : Detector.Backend → String
  | .claude => "claude"
  | .codex => "codex"
  | .opencode => "opencode"

private def limitError (backend : Detector.Backend) (plan : Detector.Plan)
    (kind : Input.Kind) (literal : String) (bracketed : Bool) : Option String := do
  if bracketed then none else
    let limit ← plan.limit
    let prefixSize := (prefixFor kind).utf8ByteSize
    let (actual, maximum, unit) := match limit with
      | .bytes max => (prefixSize + literal.utf8ByteSize, max, "bytes")
      | .scalars max => (prefixSize + literal.length, max, "characters")
    if actual ≤ maximum then none else
      let backend := backendName backend
      let reason := if plan.framing == .bracketedPaste then
          "the native CLI has not enabled bracketed paste"
        else s!"the {backend} profile has no bracketed-paste delivery"
      some s!"the input is {actual} {unit}, above the {backend} plain-input limit of {maximum} {unit}, and {reason}"

def fallbackProgram (observation : Observation) (version : Option String)
    (kind : Input.Kind) (literal : String) : Except String Program := do
  let literalBytes := stageBytes kind false literal
  if literalBytes.length + 1 > 65536 then throw "native composer payload exceeds 65536 bytes"
  pure ⟨.fallback, some "submission_plan_unavailable", false, version,
    [⟨.escape, [27], 500⟩, ⟨.literal, literalBytes, Detector.literalSettleMs observation.backend⟩,
      ⟨.submit, [13], 0⟩]⟩

def select (cap : Capability) (observation : Observation) (kind : Input.Kind)
    (literal : String) : Except String Selection := do
  let editor := Editor.inspect observation.backend .member observation.frame
  if !observation.observerReady then return .held "observer_unavailable"
  if let some reason := observation.interaction.reason then return .queued reason
  if editor.blocked then return .queued "interaction_open"
  if observation.earlierInput then return .queued "earlier_input"
  let some plan := cap.plan | do
    let program ← fallbackProgram observation cap.nativeVersion kind literal
    if observation.remainingMs < program.minimumAttemptMs then
      return .queued "delivery_budget_exhausted"
    return .ready program
  if observation.frame.rows < (Detector.geometry observation.backend).minRows ||
      observation.frame.cols < (Detector.geometry observation.backend).minCols then
    return .queued "composer_too_small"
  if !editor.ordinaryEligible kind then
    if cap.verifiedComposer && editor.editor.isNone then return .queued "composer_geometry_unavailable"
    return .queued "composer_busy"
  let bracketed := plan.framing == .bracketedPaste && observation.frame.bracketedPaste
  if let some detail := limitError observation.backend plan kind literal bracketed then
    return .plainLimit detail
  let literalBytes := stageBytes kind bracketed literal
  if literalBytes.length + plan.submit.length > 65536 then
    throw "native composer payload exceeds 65536 bytes"
  if cap.verifiedComposer && !editor.fitsOrdinary kind ((prefixFor kind) ++ literal) then
    return .queued "composer_too_small"
  if observation.remainingMs < Detector.minimumAttemptMs observation.backend true cap.verifiedComposer then
    return .queued "delivery_budget_exhausted"
  return .ready ⟨.profile, none, cap.verifiedComposer, cap.nativeVersion,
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

private def Active.literalStop (active : Active) (stage : Stage) (reason : String) : Decision :=
  let written := ByteArray.mk (stage.bytes.take active.stageOffset).toArray
  if active.program.method == .fallback && stage.kind == .literal &&
      (String.fromUTF8? written).isNone then
    .stop "short_write"
  else .stop reason

def nextRequest (active : Active) (obs : StageObservation) : Decision := Id.run do
  if let some reason := active.stopped then return .stop reason
  let some stage := active.program.stages[active.cursor]? | return .complete
  if active.deadline ≤ obs.now then
    return if active.written == 0 then .stop "delivery_budget_exhausted"
      else active.literalStop stage "deadline_expired"
  if !obs.ownerVerified then return .stop "target_changed"
  if let some reason := obs.interaction.reason then
    return if active.written == 0 then .requeue reason else active.literalStop stage reason
  if !obs.observerReady then
    return if active.written == 0 then .wait else .stop "observer_unavailable"
  if active.written == 0 && active.deadline - obs.now < active.program.minimumAttemptMs then
    return .requeue "delivery_budget_exhausted"
  if active.program.method == .fallback && stage.kind == .literal &&
      decide (Detector.literalCutoff active.deadline ≤ obs.now) then
    return active.literalStop stage "deadline_expired"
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

namespace Witness

private def key : OperationKey :=
  ⟨⟨"/cafleet.db", "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩, 3, "exec:fallback"⟩

private def program : Program :=
  ⟨.fallback, some "submission_plan_unavailable", false, some "0.177.3",
    [⟨.escape, [27], 500⟩, ⟨.literal, [33, 32, 116, 114, 117, 101], 1000⟩,
      ⟨.submit, [13], 0⟩]⟩

private def start : Active := Active.start program key 1 7 0 5000
private def escape : WriteRequest := ⟨.ordinary key 1, .literal, 7, 0, [27]⟩
private def body : WriteRequest := ⟨.ordinary key 1, .literal, 7, 1, [33, 32, 116, 114, 117, 101]⟩
private def enter : WriteRequest := ⟨.ordinary key 1, .submit, 7, 0, [13]⟩

private def available (time : Nat) : StageObservation := ⟨time, true, true, true, true, .clear⟩

private def accepted (time : Nat) (write : WriteRequest) : Turn :=
  ⟨available time, some (write, .accepted write.bytes.length)⟩

private def blocked : Turn := ⟨{ available 0 with paneLocked := false }, none⟩
private def first : Turn := accepted 1000 escape

def fallbackTrace : List Turn :=
  [blocked, first, ⟨available 1499, none⟩, accepted 1500 body,
    ⟨available 2499, none⟩, accepted 2500 enter]

def fallbackExpected : List StepView :=
  [⟨.wait, .noEffect, false⟩, ⟨.write escape, .firstBytes 1, true⟩,
    ⟨.wait, .noEffect, true⟩, ⟨.write body, .suffix 6, true⟩,
    ⟨.wait, .noEffect, true⟩, ⟨.write enter, .suffix 1, false⟩]

def interactionTrace : List Turn :=
  [blocked, first, ⟨{ available 1500 with interaction := .candidate }, none⟩]

def interactionExpected : List StepView :=
  [⟨.wait, .noEffect, false⟩, ⟨.write escape, .firstBytes 1, true⟩,
    ⟨.stop "interaction_candidate", .noEffect, false⟩]

theorem fallback_settles : replay start fallbackTrace = .ok fallbackExpected := by rfl

theorem fallback_rechecks : replay start interactionTrace = .ok interactionExpected := by rfl

theorem fallback_blocks_first_escape :
    nextRequest start { available 1000 with interaction := .openForm } = .requeue "interaction_open" :=
  rfl

def check : Except String Unit := do
  let empty ← Terminal.initial 8 80
  let raw : Observation := ⟨.codex, Terminal.snapshot empty, .clear, true, false, 5000⟩
  let missing : Capability := ⟨some "0.177.3", none, false⟩
  let shipped := productionCapability .codex (some "0.177.3") .exec
  let border := String.ofList (List.replicate 80 '─')
  let composer := s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n{border}\r\n  GPT-6\x1b[6;3H"
  let eligible := { raw with frame := Terminal.snapshot (Terminal.feedFinal empty composer.toUTF8) }
  let stages : List Stage :=
    [⟨.literal, "! \x1b[200~true\x1b[201~".toUTF8.data.toList, 1000⟩, ⟨.submit, [13], 0⟩]
  let profile : Program := ⟨.profile, none, true, some "0.177.3", stages⟩
  unless (← select shipped eligible .exec "true") == .ready profile do
    throw "eligible profile does not select exact plan bytes"
  unless (← select shipped { eligible with remainingMs := 3249 } .exec "true") ==
      .queued "delivery_budget_exhausted" do
    throw "profile admitted below its complete attempt budget"
  let small ← Terminal.initial 4 80
  unless (← select shipped { raw with frame := Terminal.snapshot small } .exec "true") ==
      .queued "composer_too_small" do
    throw "profile admitted an undersized composer"
  let fallback ← select missing raw .exec "true"
  unless fallback == .ready program do throw "missing exec capability does not select the exact fallback"
  unless (← select missing { raw with interaction := .candidate } .exec "true") ==
      .queued "interaction_candidate" do
    throw "candidate interaction allowed selection"
  unless (← select shipped { raw with earlierInput := true } .exec "true") == .queued "earlier_input" do
    throw "an earlier receipt did not hold selection"
  unless (← replay start fallbackTrace) == fallbackExpected do
    throw "fallback transcript, settle timing or pane ownership differs"
  unless (← replay start interactionTrace) == interactionExpected do
    throw "a candidate interaction after Escape authorized a later stage"

end Witness

attribute [spec_entry] productionCapability fallbackProgram select Program.minimumAttemptMs Active.start Active.holdsPane
  nextRequest advance preserves_attempt step replay Witness.fallbackTrace Witness.interactionTrace
  Witness.fallback_settles Witness.fallback_rechecks Witness.fallback_blocks_first_escape Witness.check

end Runner.Delivery

attribute [guide_entry] Runner.Delivery.select Runner.Delivery.step Runner.Delivery.Witness.check
