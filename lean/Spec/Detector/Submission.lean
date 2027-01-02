import Spec.Detector.Text

namespace Detector

structure Stages where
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

def selectStages (plan : Plan) (body : String)
    (bracketedMode : Bool) (verifiedFit : Option Bool) (requiresVerification : Bool) :
    Except PlanFailure Stages := do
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
  return ⟨literal, submit,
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
def verificationMs : Nat := 2000
def pasteReserveMs : Nat := 250
def stageMarginMs : Nat := 250
def preSubmitMs : Nat := 1000

def maySubmit (now expiry : Nat) (exact : Bool) : Bool :=
  now < expiry && exact && now + verificationMs + stageMarginMs ≤ expiry

def literalCutoff (expiry : Nat) : Nat := expiry - pasteReserveMs

def needsPasteClose (framing : Framing) (operationPrefixBytes literalBytes written : Nat) : Bool :=
  framing == .bracketedPaste && operationPrefixBytes + pasteOpen.size ≤ written &&
    written < literalBytes

inductive Retention where
  | clear | draft | retainedLiteral | trailingNewline | possiblePartial | unreadable
  deriving BEq, DecidableEq, Repr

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

theorem maySubmit_exact (now expiry : Nat) (exact : Bool) :
    maySubmit now expiry exact = true ↔ exact = true ∧ now + 2250 ≤ expiry := by
  have margin : now + 2250 ≤ expiry → now < expiry := by omega
  simp [maySubmit, verificationMs, stageMarginMs, decide_eq_true_eq]
  exact ⟨fun h => ⟨h.1.2, of_decide_eq_true h.2⟩,
    fun h => ⟨⟨margin h.2, h.1⟩, decide_eq_true h.2⟩⟩

theorem verifySubmission_fresh (cutoff : Nat) (state : Verification) (sample : VerificationSample)
    (pending : state.accepted = false) :
    (verifySubmission cutoff state sample).accepted = true ↔
      sample.healthy = true ∧ sample.afterSubmitOutput = true ∧
        sample.acquiredAt ≤ sample.evaluatedAt ∧ sample.evaluatedAt < cutoff ∧
        sample.retention = .clear ∧
        (sample.newMeasuredInteraction = true ∨ sample.blocking = false ∧
          (sample.suggestion = true ∨ sample.bare = true ∧
            ∃ first, state.clearedAt = some first ∧ first + 50 ≤ sample.evaluatedAt)) := by
  have notClear : (sample.retention != .clear) = true ↔ sample.retention ≠ .clear := by
    cases sample.retention <;> decide
  have threshold : sample.acquiredAt ≤ sample.evaluatedAt → sample.evaluatedAt < cutoff →
      sample.acquiredAt < cutoff := by omega
  have bare : (corroborateBare state.clearedAt sample.evaluatedAt).accepted = true ↔
      ∃ first, state.clearedAt = some first ∧ first + 50 ≤ sample.evaluatedAt := by
    cases state.clearedAt <;> simp [corroborateBare]
  simp only [verifySubmission, pending, Bool.false_eq_true, ↓reduceIte]
  split <;> rename_i invalid
  · simp only [Bool.or_eq_true, Bool.not_eq_true', decide_eq_true_eq, notClear] at invalid
    simp only [Bool.false_eq_true, false_iff]
    rintro ⟨healthy, output, acquired, before, clear, _⟩
    simp [healthy, output, Nat.not_lt.mpr acquired, Nat.not_le.mpr before,
      Nat.not_le.mpr (threshold acquired before), clear] at invalid
  · simp only [Bool.or_eq_true, Bool.not_eq_true', decide_eq_true_eq, notClear, not_or,
      Bool.not_eq_false, Nat.not_lt, Nat.not_le, Decidable.not_not] at invalid
    obtain ⟨⟨⟨⟨⟨healthy, output⟩, acquired⟩, before⟩, _⟩, clear⟩ := invalid
    simp only [healthy, output, acquired, before, clear, true_and]
    split <;> rename_i immediate
    · simp only [Bool.or_eq_true, Bool.and_eq_true, Bool.not_eq_true'] at immediate
      grind
    · simp only [Bool.or_eq_true, Bool.and_eq_true, Bool.not_eq_true'] at immediate
      split <;> rename_i empty
      · simp only [Bool.and_eq_true, Bool.not_eq_true'] at empty
        rw [bare]
        grind
      · simp only [Bool.and_eq_true, Bool.not_eq_true'] at empty
        grind

attribute [spec_entry] selectStages explicitFit notificationFitFor notificationFit maySubmit literalCutoff needsPasteClose
  verifySubmission maySubmit_exact verifySubmission_fresh

end Detector
