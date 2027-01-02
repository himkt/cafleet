import Spec.Runner.Timing

namespace Runner

def pasteOpen : List UInt8 := [27, 91, 50, 48, 48, 126]
def pasteClose : List UInt8 := [27, 91, 50, 48, 49, 126]

structure Literal where
  bytes : List UInt8
  bracketed : Bool
  deriving DecidableEq, Repr

def Literal.pin (snapshot : Terminal.Snapshot) (supportsPaste : Bool) (body : String) : Literal :=
  let bytes := body.toUTF8.data.toList
  if snapshot.bracketedPaste && supportsPaste then ⟨pasteOpen ++ bytes ++ pasteClose, true⟩
  else ⟨bytes, false⟩

structure ActiveWrite where
  target : WriteTarget
  attempt : Nat
  literal : Literal
  offset : Nat := 0
  deadline : Nat
  deriving DecidableEq, Repr

def ActiveWrite.request (active : ActiveWrite) (now : Nat) : Option WriteRequest :=
  let cutoff := match active.target with
    | .ordinary .. => literalCutoff active.deadline
    | _ => active.deadline
  if now < cutoff && active.offset < active.literal.bytes.length then
    some ⟨active.target, .literal, active.attempt, active.offset, active.literal.bytes.drop active.offset⟩
  else none

theorem ActiveWrite.request_matches {active : ActiveWrite} {now : Nat} {write : WriteRequest}
    (issued : active.request now = some write) :
    write.target = active.target ∧ write.stage = .literal ∧ write.attempt = active.attempt ∧
      write.offset = active.offset ∧ write.bytes = active.literal.bytes.drop active.offset := by
  cases target : active.target <;> simp only [ActiveWrite.request, target] at issued <;> split at issued
  all_goals simp only [Option.some.injEq, reduceCtorEq] at issued
  all_goals rw [← issued]; exact ⟨rfl, rfl, rfl, rfl, rfl⟩

inductive WriteAdvance where
  | pending (active : ActiveWrite) | complete (active : ActiveWrite) | stopped (unknown : Bool)
  deriving DecidableEq, Repr

def ActiveWrite.advance (active : ActiveWrite) (request : WriteRequest) (result : WriteResult) :
    Except String WriteAdvance := do
  if request.target ≠ active.target || request.stage ≠ .literal || request.attempt ≠ active.attempt ||
      request.offset ≠ active.offset || request.bytes ≠ active.literal.bytes.drop active.offset then
    throw "PTY result does not match the pinned literal and offset"
  match result with
  | .noIO => return match active.target with
    | .message _ => .stopped false
    | _ => .pending active
  | .accepted count =>
    if count = 0 then return .pending active
    if request.bytes.length < count then throw "PTY accepted more bytes than requested"
    let advanced := { active with offset := active.offset + count }
    return if count = request.bytes.length then .complete advanced else .pending advanced
  | .possibleIO => return .stopped true
  | .failed => return .stopped false

structure Closing where
  target : WriteTarget
  attempt : Nat
  offset : Nat
  deadline : Nat
  deriving DecidableEq, Repr

def closeInterrupted (active : ActiveWrite) (now : Nat) (unknown : Bool) :
    Except String (Option Closing) := do
  if !active.literal.bracketed then return none
  if unknown then throw "uncertain bracketed paste framing"
  if active.offset = 0 || active.offset = active.literal.bytes.length then return none
  match active.target with
  | .ordinary .. =>
    let execPrefix : List UInt8 := [33, 32]
    let openingOffset := if active.literal.bytes.take execPrefix.length == execPrefix then execPrefix.length else 0
    if active.offset < openingOffset + pasteOpen.length then return none
    if active.deadline ≤ now then throw "closing bracketed paste timed out"
    return some ⟨active.target, active.attempt, 0, active.deadline⟩
  | .message _ =>
    if active.offset < pasteOpen.length then throw "interrupted paste opening marker"
    let closerOffset := active.offset - (active.literal.bytes.length - pasteClose.length)
    return some ⟨active.target, active.attempt, closerOffset, now + 250⟩
  | _ => throw "input target has no paste cleanup authority"

def Closing.request (closing : Closing) (now : Nat) : Option WriteRequest :=
  if now < closing.deadline && closing.offset < pasteClose.length then
    some ⟨closing.target, .closePaste, closing.attempt, closing.offset, pasteClose.drop closing.offset⟩
  else none

inductive CleanupOutcome where
  | resume (closing : Closing) | shortWrite | writeFailed | relayFailed
  deriving DecidableEq, Repr

def Closing.advance (closing : Closing) (request : WriteRequest) (result : WriteResult) :
    Except String CleanupOutcome := do
  if request.target ≠ closing.target || request.stage ≠ .closePaste ||
      request.attempt ≠ closing.attempt || request.offset ≠ closing.offset ||
      request.bytes ≠ pasteClose.drop closing.offset then
    throw "PTY result does not match the authorized paste closer"
  if let .accepted n := result then
    if n > request.bytes.length then throw "PTY accepted more closer bytes than requested"
    if n = request.bytes.length && 0 < n then return .shortWrite
  match closing.target, result with
  | .message _, .accepted n =>
    return if n = 0 then .relayFailed else .resume { closing with offset := closing.offset + n }
  | .message _, .noIO => return .resume closing
  | .ordinary .., .noIO => return .resume closing
  | .message _, _ => return .relayFailed
  | _, _ => return .writeFailed

structure WriteRecord where
  requestId : RequestId
  request : WriteRequest
  result : WriteResult
  deriving DecidableEq, Repr

def WriteRecord.possiblyEffective (event : WriteRecord) : Bool :=
  match event.result with
  | .possibleIO => true
  | .accepted n => n > 0
  | _ => false

theorem ActiveWrite.advance_fields {active : ActiveWrite} {write : WriteRequest} {result : WriteResult}
    {outcome : WriteAdvance} (advanced : active.advance write result = .ok outcome) :
    let effective := ∀ id, (⟨id, write, result⟩ : WriteRecord).possiblyEffective = true
    match outcome with
    | .pending next => next.target = active.target ∧ next.attempt = active.attempt ∧
        (next.offset = active.offset ∨ effective)
    | .complete next => next.target = active.target ∧ next.attempt = active.attempt ∧ effective
    | .stopped _ => True := by
  unfold ActiveWrite.advance at advanced
  dsimp only [Bind.bind, Except.bind, Pure.pure, Except.pure] at advanced
  split at advanced
  · cases advanced
  · repeat' first | contradiction | split at advanced
    all_goals cases advanced <;> simp_all [WriteRecord.possiblyEffective, Nat.pos_iff_ne_zero]

def countAttempts (matchesTarget : WriteTarget → Bool) (history : List WriteRecord) : Nat :=
  ((history.filterMap fun record =>
    if matchesTarget record.request.target && record.possiblyEffective then
      some (record.requestId.invocation, record.request.attempt)
    else none).eraseDups).length

def messageTarget (key : RecipientKey) (id : Int) : WriteTarget → Bool
  | .message actual => actual == ⟨key, id⟩
  | _ => false

private def attemptIdentity (record : WriteRecord) : Nat × Nat :=
  (record.requestId.invocation, record.request.attempt)

private def effectiveIdentifiers (target : WriteTarget → Bool) (records : List WriteRecord) : List (Nat × Nat) :=
  records.filterMap fun record =>
    if target record.request.target && record.possiblyEffective then some (attemptIdentity record) else none

def messageAttemptSeen (notificationDestination : MessageTarget) (before : List WriteRecord) (record : WriteRecord) : Bool :=
  (effectiveIdentifiers (messageTarget notificationDestination.key notificationDestination.id) before).contains (attemptIdentity record)

def firstMessageEffect (key : RecipientKey) (before : List WriteRecord) (record : WriteRecord) :
    Option Int := do
  let .message notificationDestination := record.request.target | none
  if notificationDestination.key != key || !record.possiblyEffective then none
  else if messageAttemptSeen notificationDestination before record then none
  else some notificationDestination.id

theorem firstMessageEffect_of_target (notificationDestination : MessageTarget) (before : List WriteRecord) (record : WriteRecord)
    (target : record.request.target = .message notificationDestination) :
    firstMessageEffect notificationDestination.key before record =
      if record.possiblyEffective && !messageAttemptSeen notificationDestination before record then some notificationDestination.id
      else none := by
  simp [firstMessageEffect, target]
  cases record.possiblyEffective <;> cases messageAttemptSeen notificationDestination before record <;> rfl

private theorem count_append (target : WriteTarget → Bool) (before : List WriteRecord) (record : WriteRecord) :
    countAttempts target (before ++ [record]) = countAttempts target before +
      if target record.request.target && record.possiblyEffective &&
        !(effectiveIdentifiers target before).contains (attemptIdentity record) then 1 else 0 := by
  change (effectiveIdentifiers target (before ++ [record])).eraseDups.length =
    (effectiveIdentifiers target before).eraseDups.length + _
  have appended : effectiveIdentifiers target (before ++ [record]) =
      effectiveIdentifiers target before ++ effectiveIdentifiers target [record] := by
    simp [effectiveIdentifiers, List.filterMap_append]
  rw [appended, List.eraseDups_append, List.length_append]
  by_cases counted : (target record.request.target && record.possiblyEffective) = true
  · have one : effectiveIdentifiers target [record] = [attemptIdentity record] := by
      simp only [effectiveIdentifiers, List.filterMap_cons, counted, ite_true, List.filterMap_nil]
    rw [one]
    by_cases earlier : (attemptIdentity record) ∈ effectiveIdentifiers target before <;>
      simp [List.cons_removeAll, List.contains_eq_mem, earlier, counted, List.eraseDups_cons]
  · have notCounted : (target record.request.target && record.possiblyEffective) = false := by
      cases h : (target record.request.target && record.possiblyEffective) <;> simp_all
    have zero : effectiveIdentifiers target [record] = [] := by
      simp only [effectiveIdentifiers, List.filterMap_cons, notCounted, Bool.false_eq_true, ite_false, List.filterMap_nil]
    simp [zero, notCounted]

theorem message_count_append (key : RecipientKey) (id : Int)
    (before : List WriteRecord) (record : WriteRecord) :
    countAttempts (messageTarget key id) (before ++ [record]) =
      countAttempts (messageTarget key id) before +
        if firstMessageEffect key before record = some id then 1 else 0 := by
  rw [count_append]
  cases target : record.request.target with
  | ordinary _ _ | permission _ _ | human => simp [firstMessageEffect, messageTarget, target]
  | message actual =>
    cases actual with
    | mk recipient message =>
      by_cases owner : recipient = key
      · subst recipient
        by_cases sameId : message = id
        · subst message
          by_cases maybeIO : record.possiblyEffective
          · simp [firstMessageEffect, messageAttemptSeen, messageTarget, target, maybeIO]
          · simp [firstMessageEffect, messageTarget, target, maybeIO]
        · simp [firstMessageEffect, messageTarget, target, sameId]
      · simp [firstMessageEffect, messageTarget, target, owner]

attribute [spec_entry] messageTarget firstMessageEffect messageAttemptSeen message_count_append
attribute [spec_entry] Literal.pin ActiveWrite.request ActiveWrite.advance closeInterrupted
  Closing.request Closing.advance WriteRecord.possiblyEffective countAttempts

end Runner
