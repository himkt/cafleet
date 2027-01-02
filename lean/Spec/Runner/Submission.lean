import Spec.Runner

namespace Runner.VerifiedSubmit

inductive Branch where
  | accepted
  | retained
  | shortMargin
  | cutoff
  | unlocked
  | clientCutoff
  | clientShortMargin
  | stale
  deriving DecidableEq, Repr

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨5, "start"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "runner"⟩

private def scenario : Scenario := ⟨.member, .codex, owner, 2, 1, 40, 120⟩

private def created : State :=
  match h : create scenario with
  | .ok state => state
  | .error _ => False.elim (by
      have succeeds : (match create scenario with | .ok _ => true | .error _ => false) = true := by decide
      simp [h] at succeeds)

private def bytes (text : String) : List UInt8 := text.toUTF8.data.toList

private def frame (content : String) (caret : Nat := content.length) : List UInt8 :=
  let border := String.ofList (List.replicate 120 '─')
  bytes s!"\x1b[2J\x1b[36;1H{border}\r\n\x1b[1m›\x1b[0m {content}\r\n{border}\r\n  GPT-6\x1b[37;{caret + 3}H"

private def bareFrame : List UInt8 := frame ""

private def initialFrame : List UInt8 :=
  bytes "\x1b[?1049h" ++ frame "\x1b[2mAsk Codex\x1b[0m" 0

private def key : OperationKey := ⟨owner.database, 3, "verified-echo"⟩

private def body : String := "echo test259"

private def rendered : Input.Kind → String
  | .prompt => "echo test259"
  | .exec => "! echo test259"

private def identity (kind : Input.Kind) : Input.Identity :=
  -- A fixed receipt digest lets the witness detect changes to the payload preimage.
  let digest := match kind with
    | .prompt => "a01fc5d93dd13169bd1817a0df97204e72331f40fe39a83a5598990cfe43723f"
    | .exec => "4fd0d9b3ac3f75f6797e3b0780d156bde9228a9271a75fae89335530fd09f28e"
  ⟨3, "verified-echo", 1, kind, digest, 0, 2, 4⟩

private def literal (kind : Input.Kind) : WriteRequest :=
  ⟨.ordinary key 1, .literal, 0, 0, bytes (rendered kind)⟩

private def enterRequest : WriteRequest := ⟨.ordinary key 1, .submit, 0, 0, [13]⟩

private def reply (atOccurrence : Nat) (operation : Request) (response : Response) : Reply :=
  ⟨⟨1, atOccurrence⟩, operation, response⟩

private def hostTurn (now : Nat) : Turn :=
  { now, owner := .verified owner, wallStamp := "2026-02-03T01:02:00+00:00" }

private def observe (state : Terminal.State) (now : Nat) (reads : List (List UInt8)) :
    Terminal.State × Turn :=
  let terminal := reads.foldl (fun term raw => (Terminal.feed term ⟨raw.toArray⟩).1) state
  (terminal, { hostTurn now with
    ptyReads := reads
    paneLocked := true
    drainedAt := some (Terminal.snapshot terminal).screenSeq
    drainAcquiredAt := some now
    drain := some (DrainInput.quiescent now) })

private def profileMetadata (cause : Option Events.StopCause := none) : ReceiptMetadata :=
  { method := some .profile, stopCause := cause }

private def record (kind : Input.Kind) (status : Input.Row) (atOccurrence : Nat)
    (cause : Option Events.StopCause := none) : Reply :=
  reply atOccurrence (.receipt (.record (identity kind) status (profileMetadata cause))) (.storage .committed)

private def settle (kind : Input.Kind) (status : Input.Row) (cause : Option Events.StopCause)
    (atOccurrence : Nat) : List Effect :=
  let metadata := profileMetadata cause
  [.request ⟨1, atOccurrence⟩ (.receipt (.record (identity kind) status metadata)),
    .inputResult key status (cause.map Events.StopCause.text) metadata]

private structure Suffix where
  turns : List Turn
  effects : List Effect
  row : Input.Row
  entered : Bool
  stopCause : Option Events.StopCause

private def unsubmitted (kind : Input.Kind) (terminal : Terminal.State) (atMargin : Nat)
    (unlocked : Bool) : Suffix :=
  let shown := frame (rendered kind)
  let (terminal, compared) := observe terminal (if unlocked then atMargin else atMargin + 1) [shown]
  let first := if unlocked then { compared with paneLocked := false } else compared
  let late := if unlocked then [(observe terminal (atMargin + 1) []).2] else []
  let recorded := { hostTurn (atMargin + 2) with replies := [record kind .uncertain 2 (some .deadlineExpired)] }
  ⟨[first] ++ late ++ [recorded],
    [.forwardedOutput shown] ++ settle kind .uncertain (some .deadlineExpired) 2,
    .uncertain, false, some .deadlineExpired⟩

private def confirmed (kind : Input.Kind) (terminal : Terminal.State) (atMargin : Nat)
    (stale : Bool) : Suffix :=
  let firstTime := atMargin + 50
  let (terminal, first) := observe terminal firstTime [bareFrame]
  let (terminal, near) := observe terminal (firstTime + 49) [bareFrame]
  let (terminal, additional, preceding) :=
    if stale then
      let (terminal, next) := observe terminal (firstTime + 50) [bareFrame]
      (terminal, [{ next with resizePending := true }],
        [.forwardedOutput bareFrame])
    else (terminal, [], [])
  let nextTime := if stale then firstTime + 101 else firstTime + 50
  let (terminal, fresh) := if stale then observe terminal (firstTime + 51) [bareFrame]
    else (terminal, hostTurn nextTime)
  let last := (observe terminal nextTime [bareFrame]).2
  let last := { last with replies := [record kind .accepted 3] }
  let wait := if stale then [fresh] else []
  let resetEffects := if stale then [Effect.forwardedOutput bareFrame] else []
  ⟨[first, near] ++ additional ++ wait ++ [last],
    [.forwardedOutput bareFrame, .forwardedOutput bareFrame] ++ preceding ++ resetEffects ++
      [.forwardedOutput bareFrame] ++ settle kind .accepted none 3, .accepted, true, none⟩

private def unconfirmed (kind : Input.Kind) (terminal : Terminal.State) (atMargin : Nat)
    (hasDraft : Bool) : Suffix :=
  let cutoff := atMargin + 2000
  let (terminal, first) := observe terminal (atMargin + 50) [bareFrame]
  let draft := frame (rendered kind)
  let (terminal, middle, observed) : Terminal.State × List Turn × List Effect :=
    if hasDraft then
      let (terminal, retained) := observe terminal (atMargin + 75) [draft]
      let (terminal, again) := observe terminal (atMargin + 100) [bareFrame]
      let (terminal, near) := observe terminal (atMargin + 149) [bareFrame]
      let (terminal, retainedAgain) := observe terminal (atMargin + 150) [draft]
      (terminal, [retained, again, near, retainedAgain],
        [.forwardedOutput draft, .forwardedOutput bareFrame, .forwardedOutput bareFrame,
          .forwardedOutput draft])
    else
      let (terminal, _) := observe terminal (cutoff - 1) [bareFrame]
      let acquiredOutput := { hostTurn (cutoff - 1) with service := false, ptyReads := [bareFrame] }
      (terminal, [acquiredOutput], [.forwardedOutput bareFrame])
  let expiration := (observe terminal cutoff []).2
  let expiration := if hasDraft then expiration else { expiration with
    drainAcquiredAt := some (cutoff - 1), drain := some (DrainInput.quiescent (cutoff - 1)) }
  let recorded := { hostTurn (cutoff + 1) with replies := [record kind .uncertain 3 (some .submitUnconfirmed)] }
  ⟨[first] ++ middle ++ [expiration, recorded],
    [.forwardedOutput bareFrame] ++ observed ++ settle kind .uncertain (some .submitUnconfirmed) 3,
    .uncertain, true, some .submitUnconfirmed⟩

private def afterLiteral (kind : Input.Kind) (branch : Branch) (terminal : Terminal.State)
    (atMargin : Nat) : Suffix :=
  match branch with
  | .shortMargin | .clientShortMargin => unsubmitted kind terminal atMargin false
  | .unlocked => unsubmitted kind terminal atMargin true
  | _ =>
    let shown := frame (rendered kind)
    let (terminal, compared) := observe terminal atMargin [shown]
    let submit := { compared with replies := [reply 2 (.ptyWrite enterRequest) (.write (.accepted 1))] }
    let next := match branch with
      | .retained => unconfirmed kind terminal atMargin true
      | .cutoff => unconfirmed kind terminal atMargin false
      | .stale => confirmed kind terminal atMargin true
      | _ => confirmed kind terminal atMargin false
    { next with
      turns := submit :: next.turns
      effects := [.forwardedOutput shown, .request ⟨1, 2⟩ (.ptyWrite enterRequest)] ++ next.effects }

def scenarioCase (kind : Input.Kind) (branch : Branch) : Example :=
  let start := created
  let clipped := branch == .clientCutoff || branch == .clientShortMargin
  let expiry := if clipped then 4500 else 7000
  let atMargin := (if clipped then 4500 else 5000) - 2250
  let insert := Request.receipt (.insert (identity kind) .immediate profileMetadata)
  let write := literal kind
  let (terminal, proposal) := observe start.terminal 0 [initialFrame]
  let proposal := { proposal with
    submissions := [⟨key.key, kind, body, expiry⟩]
    replies := [reply 0 insert (.storage .committed)] }
  let literalAt := atMargin - (Detector.literalSettleMs .codex + 100)
  let written := (observe terminal literalAt []).2
  let written := { written with replies := [reply 1 (.ptyWrite write) (.write (.accepted write.bytes.length))] }
  let echoed := frame (rendered kind)
  let settleAt := literalAt + Detector.literalSettleMs .codex
  let (terminal, early) := observe terminal (settleAt - 1) [echoed]
  let next := afterLiteral kind branch terminal atMargin
  let duplicate := { hostTurn (atMargin + 3000) with
    submissions := [⟨key.key, kind, body, atMargin + 8000⟩] }
  let effects : List Effect := [.forwardedOutput initialFrame, .request ⟨1, 0⟩ insert,
    .request ⟨1, 1⟩ (.ptyWrite write), .forwardedOutput echoed]
  let writes : List WriteRecord := [⟨⟨1, 1⟩, write, .accepted write.bytes.length⟩] ++
    (if next.entered then [⟨⟨1, 2⟩, enterRequest, .accepted 1⟩] else [])
  let metadata := profileMetadata next.stopCause
  let visible : Visible := ⟨[], none, none, false, [], [⟨key, identity kind, next.row, metadata⟩], writes⟩
  ⟨start.scenario, start, [proposal, written, early] ++ next.turns ++ [duplicate],
    ⟨effects ++ next.effects ++ [.inputResult key next.row none metadata], visible, .running⟩⟩

def caseMatrix : List (Input.Kind × Branch) :=
  [(.prompt, .accepted), (.exec, .accepted), (.exec, .retained), (.prompt, .shortMargin),
    (.prompt, .cutoff), (.exec, .unlocked), (.prompt, .clientCutoff),
    (.exec, .clientShortMargin), (.prompt, .stale)]

def expectedEnterCount (branch : Branch) : Nat :=
  if branch == .shortMargin || branch == .clientShortMargin || branch == .unlocked then 0 else 1

def enterCount (effects : List Effect) : Nat :=
  effects.countP fun effect =>
    match effect with
    | .request _ (.ptyWrite write) => write.stage == .submit
    | _ => false

def checkCases : Except String Unit := do
  for (kind, branch) in caseMatrix do
    let witness := scenarioCase kind branch
    let label := s!"{inputKind kind} {repr branch}"
    let (last, effects) ← (run witness.start witness.turns).mapError (fun cause => s!"{label}: {cause}")
    unless effects == witness.observation.effects && last.visible == witness.observation.visible &&
        last.status == witness.observation.status do
      throw s!"{label}: runner observation differs"
    let some entry := last.input.entry key | throw s!"{label}: receipt disappeared"
    let .stopped (.positive bytesWritten) := entry.current.live
      | throw s!"{label}: the receipt lost its positive progress"
    let enters := expectedEnterCount branch
    unless entry.submitted == (enters == 1) && enterCount effects == enters &&
        bytesWritten == (literal kind).bytes.length + enters do
      throw s!"{label}: stopped progress, submitted stage or Enter count differs"

theorem submit_request_exact (active : ActiveWrite) (now : Nat) (comparison : ComposerComparison)
    (locked : Bool) (keys : List UInt8) (request : WriteRequest) :
    submitRequest active now comparison locked keys = some request ↔
      active.offset = active.literal.bytes.length ∧ 0 < active.offset ∧ locked = true ∧
        comparison = .complete ∧ now + 2250 ≤ active.deadline ∧ keys.isEmpty = false ∧
        request = ⟨active.target, .submit, active.attempt, 0, keys⟩ := by
  have before (margin : now + 2250 ≤ active.deadline) : now < active.deadline := by omega
  unfold submitRequest
  split
  · rename_i ready
    simp [submitHasMargin] at ready
    obtain ⟨⟨⟨⟨⟨⟨complete, positive⟩, lock⟩, _⟩, exactMatch⟩, margin⟩, nonempty⟩ := ready
    constructor
    · intro issued
      exact ⟨complete, positive, lock, exactMatch, margin, by simpa using nonempty,
        (Option.some.inj issued).symm⟩
    · rintro ⟨_, _, _, _, _, _, rfl⟩
      rfl
  · rename_i blocked
    simp [submitHasMargin] at blocked
    simpa using fun complete positive lock exactMatch margin nonempty _ =>
      nonempty (blocked complete positive lock (before margin) exactMatch margin)

theorem accepts_fresh (verification : Verification) (acquiredAt evaluatedAt outputSeq : Nat)
    (comparison : ComposerComparison) (editor : Option BareEditor) :
    verifySubmit verification acquiredAt evaluatedAt outputSeq comparison editor = .accepted ↔
      acquiredAt ≤ evaluatedAt ∧ evaluatedAt < verification.cutoff ∧
        verification.submittedSeq < outputSeq ∧
        (comparison = .suggestion ∨ comparison = .bare ∧ editor = verification.bareEditor ∧
          ∃ first, verification.firstBare = some first ∧ first + 50 ≤ evaluatedAt) := by
  by_cases late : verification.cutoff ≤ evaluatedAt
  · simp [verifySubmit, late, Nat.not_lt.mpr late]
  by_cases future : evaluatedAt < acquiredAt
  · simp [verifySubmit, late, future, Nat.not_le.mpr future]
  by_cases stale : outputSeq ≤ verification.submittedSeq
  · simp [verifySubmit, late, future, stale, Nat.not_lt.mpr stale]
  cases comparison <;> simp [verifySubmit, late, future, stale, Nat.lt_of_not_ge late,
    Nat.le_of_not_gt future, Nat.lt_of_not_ge stale]
  by_cases same : editor = verification.bareEditor
  · cases saved : verification.firstBare <;>
      simp [same, Detector.corroborateBare] <;> split <;> simp_all
  · simp [same, Detector.corroborateBare]

theorem waiting_evidence (saved : Verification) (acquired now output : Nat)
    (comparison : ComposerComparison) (editor : Option BareEditor) (before : now < saved.cutoff)
    (pending : verifySubmit saved acquired now output comparison editor ≠ .accepted) :
    verifySubmit saved acquired now output comparison editor =
      if acquired ≤ now ∧ saved.submittedSeq < output ∧ comparison = .bare then
        let first := if editor = saved.bareEditor then saved.firstBare.getD now else now
        .wait { saved with firstBare := some first, bareEditor := editor }
      else .wait { saved with firstBare := none, bareEditor := none } := by
  have early := Nat.not_le.mpr before
  by_cases future : now < acquired
  · simp [verifySubmit, early, future, Nat.not_le.mpr future, Verification.clearBare]
  by_cases stale : output ≤ saved.submittedSeq
  · simp [verifySubmit, early, future, stale, Nat.not_lt.mpr stale, Verification.clearBare]
  cases comparison <;> simp [verifySubmit, early, future, stale, Nat.le_of_not_gt future,
    Nat.lt_of_not_ge stale, Verification.clearBare, Detector.corroborateBare] at pending ⊢
  split <;> simp_all

attribute [spec_entry] scenarioCase caseMatrix checkCases submit_request_exact accepts_fresh waiting_evidence

end Runner.VerifiedSubmit
