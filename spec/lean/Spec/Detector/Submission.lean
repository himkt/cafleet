import Spec.Detector.Text

namespace Detector

structure Stages where
  escape : Option ByteArray
  literal : ByteArray
  submit : ByteArray
  framing : Framing

inductive PlanFailure where
  | composerTooSmall | composerGeometryUnavailable | plainLimitExceeded | payloadTooLarge
  deriving BEq, Repr

private def hasRoom (limit : Limit) (text : String) : Bool :=
  match limit with
  | .scalars count => text.length ≤ count
  | .bytes count => text.utf8ByteSize ≤ count

def pasteOpen : ByteArray := "\x1b[200~".toUTF8
def pasteClose : ByteArray := "\x1b[201~".toUTF8

def selectStages (nativePlan : Option Plan) (operation : Operation) (body : String)
    (bracketedMode : Bool) (verifiedFit : Option Bool) (requiresVerification : Bool) :
    Except PlanFailure Stages := do
  let operationPrefix := if operation == .exec then "! " else ""
  let defaultPlan : Plan := ⟨operationPrefix, .plain, none, [13]⟩
  let plan := nativePlan.getD defaultPlan
  let rendered := plan.operationPrefix ++ body
  let bracketed := plan.framing == .bracketedPaste && bracketedMode
  if !bracketed && !plan.limit.all (hasRoom · rendered) then throw .plainLimitExceeded
  if requiresVerification then
    match verifiedFit with
    | none => throw .composerGeometryUnavailable
    | some false => throw .composerTooSmall
    | some true => pure ()
  let submit := ByteArray.mk plan.submit.toArray
  let size := rendered.utf8ByteSize + (if bracketed then 12 else 0) + submit.size
  if size > 65536 then throw .payloadTooLarge
  let literal := if bracketed then plan.operationPrefix.toUTF8 ++ pasteOpen ++ body.toUTF8 ++ pasteClose
    else rendered.toUTF8
  return ⟨(if nativePlan.isNone then some (ByteArray.mk #[27]) else none), literal, submit,
    if bracketed then .bracketedPaste else .plain⟩

private def fit (backend : Backend) (screen : Screen) (role : Role) (literal : String)
    (explicit : Bool) : Option Bool := do
  let raw ← rawTextEditor backend screen
  let layout := inspectEditor backend screen
  let extraMargin := if backend == .claude && layout.isSome then 1 else 0
  let needed ← requiredRows backend (screen.cols - extraMargin) literal
  let model := geometry backend
  let budget := model.visibleRows screen.rows explicit
  let reserved := if backend == .claude && raw.bottom < screen.rows then
      let last := if role == .director then screen.rows else
        let rows := (List.range (screen.rows - raw.bottom - 1)).reverse.map (· + raw.bottom + 1)
        ((rows.find? (fun row => !(screen.at row).isEmpty)).map (· + 1)).getD (raw.bottom + 1)
      1 + last - raw.bottom
    else model.reserved screen.rows
  let budget := budget - (reserved - model.reserved screen.rows)
  let budget := if backend == .codex && layout.isSome then
      min budget (min screen.rows (max 8 (screen.rows * 2 / 3)) - 2)
    else budget
  return needed ≤ budget

def explicitFit (backend : Backend) (screen : Screen) (literal : String) : Option Bool :=
  fit backend screen .member literal true

def notificationFitFor (backend : Backend) (screen : Screen) (role : Role) (literal : String) : Option Bool :=
  fit backend screen role literal false

def notificationFit (backend : Backend) (screen : Screen) (literal : String) : Option Bool :=
  notificationFitFor backend screen .member literal

def attemptMs : Nat := 5000
def fallbackSettleMs : Nat := 500
def verificationMs : Nat := 2000
def pasteReserveMs : Nat := 250
def stageMarginMs : Nat := 250
def preSubmitMs : Nat := 1000

def maySubmit (now expiry : Nat) (verified exact : Bool) : Bool :=
  now < expiry && (!verified || (exact && now + verificationMs + stageMarginMs ≤ expiry))

def literalCutoff (expiry : Nat) : Nat := expiry - pasteReserveMs

def needsPasteClose (framing : Framing) (operationPrefixBytes literalBytes written : Nat) : Bool :=
  framing == .bracketedPaste && operationPrefixBytes + pasteOpen.size ≤ written &&
    written < literalBytes

inductive Retention where
  | clear | draft | retainedLiteral | trailingNewline | possiblePartial | unreadable
  deriving BEq, Repr

structure VerificationSample where
  acquiredAt : Nat
  evaluatedAt : Nat
  afterSubmitOutput : Bool
  healthy : Bool
  retention : Retention
  suggestion : Bool
  bare : Bool
  blocking : Bool
  newMeasuredInteraction : Bool

structure Verification where
  clearedAt : Option Nat := none
  accepted : Bool := false
  deriving BEq, Repr

def corroborateBare (clearedAt : Option Nat) (evaluatedAt : Nat) : Verification :=
  let first := clearedAt.getD evaluatedAt
  ⟨some first, first + 50 ≤ evaluatedAt⟩

def verifySubmission (cutoff : Nat) (state : Verification) (sample : VerificationSample) : Verification :=
  if state.accepted then state
  else if !sample.healthy || !sample.afterSubmitOutput || sample.acquiredAt > sample.evaluatedAt ||
      sample.evaluatedAt ≥ cutoff || sample.acquiredAt ≥ cutoff || sample.retention != .clear then {}
  else if sample.newMeasuredInteraction || (!sample.blocking && sample.suggestion) then ⟨none, true⟩
  else if sample.bare && !sample.blocking then corroborateBare state.clearedAt sample.evaluatedAt
  else {}

theorem submit_at_reserve (now : Nat) : maySubmit now (now + 2250) true true = true := by
  simp [maySubmit, verificationMs, stageMarginMs]

theorem submit_below_reserve (now expiry : Nat) (short : expiry < now + 2250) :
    maySubmit now expiry true true = false := by
  have insufficient : ¬ now + 2000 + 250 ≤ expiry := by omega
  simp [maySubmit, verificationMs, stageMarginMs, insufficient]

attribute [spec_entry] selectStages explicitFit notificationFitFor notificationFit maySubmit literalCutoff needsPasteClose
  verifySubmission submit_at_reserve submit_below_reserve

end Detector

attribute [guide_entry] Detector.explicitFit Detector.notificationFit Detector.selectStages
  Detector.verifySubmission
