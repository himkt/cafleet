import Spec.Runner

namespace Runner.DeferredWitness

structure EntryView where
  receipt : Receipt
  permit : Bool
  pending : Option Input.Change
  awaitingRead : Bool
  deriving DecidableEq, Repr

structure Observation where
  entries : List EntryView
  fifo : List OperationKey
  effects : List Effect
  deriving DecidableEq, Repr

def observe (state : State) (effects : List Effect) : Observation :=
  ⟨state.input.entries.map (fun entry =>
    ⟨entry.receipt, entry.current.live.permit,
      (match entry.current.live with
      | .pending change _ => some change
      | _ => none), entry.awaitingRead⟩), state.input.fifo,
    effects.filter (fun effect => match effect with | .housekeeping _ => false | _ => true)⟩

structure Branch where
  turns : List Turn
  expected : List Observation

def replay (start : State) : List Turn → Except String (List Observation)
  | [] => .ok []
  | turn :: rest => do
    let (next, effects) ← evaluate start turn
    let following ← replay next rest
    pure (observe next effects :: following)

def check (start : State) (branch : Branch) : Except String Unit := do
  let actual ← replay start branch.turns
  unless actual == branch.expected do
    let checked := actual.zip branch.expected
    let first := (checked.findIdx? (fun (seen, expected) => seen != expected)).getD checked.length
    throw s!"deferred observations differ at turn {first + 1}"

inductive Observes : State → List Turn → List Observation → List Effect → State → Prop where
  | nil : Observes s [] [] [] s
  | cons (advance : step s turn emitted next)
      (rest : Observes next turns observations effects final) :
      Observes s (turn :: turns) (observe next emitted :: observations)
        (emitted ++ effects) final

theorem replay_observes (h : replay start turns = .ok expected) :
    ∃ final effects, Observes start turns expected effects final := by
  induction turns generalizing start expected with
  | nil =>
    have equal : ([] : List Observation) = expected := Except.ok.inj h
    cases equal
    exact ⟨start, [], .nil⟩
  | cons turn turns ih =>
    unfold replay at h
    cases advanced : evaluate start turn with
    | error cause => rw [advanced] at h; cases h
    | ok pair =>
      obtain ⟨next, emitted⟩ := pair
      rw [advanced] at h
      change (do
        let rest ← replay next turns
        pure (observe next emitted :: rest)) = .ok expected at h
      cases following : replay next turns with
      | error cause => rw [following] at h; cases h
      | ok rest =>
        rw [following] at h
        have equal : observe next emitted :: rest = expected := Except.ok.inj h
        cases equal
        obtain ⟨final, effects, proof⟩ := ih following
        exact ⟨final, emitted ++ effects, .cons advanced proof⟩

theorem Observes.trace (proof : Observes start turns expected effects final) :
    Trace start turns effects final := by
  induction proof with
  | nil => rfl
  | cons advanced _ ih =>
    unfold Trace run
    unfold step at advanced
    unfold Trace at ih
    rw [advanced]
    change (do
      let (finish, rest) ← run _ _
      pure (finish, _ ++ rest)) = _
    rw [ih]
    rfl

theorem Observes.replay (proof : Observes start turns expected effects final) :
    replay start turns = .ok expected := by
  induction proof with
  | nil => rfl
  | cons advanced _ ih =>
    unfold DeferredWitness.replay
    unfold step at advanced
    rw [advanced]
    change (do
      let rest ← DeferredWitness.replay _ _
      pure (observe _ _ :: rest)) = _
    rw [ih]
    rfl

theorem successor_outcomes (passed : check start branch = .ok ()) :
    (∃ final effects, Observes start branch.turns branch.expected effects final) ∧
    ∀ final effects, Trace start branch.turns effects final →
      Observes start branch.turns branch.expected effects final := by
  unfold check at passed
  cases observed : replay start branch.turns with
  | error cause => rw [observed] at passed; cases passed
  | ok actual =>
    have equal : actual = branch.expected := by
      by_cases same : actual = branch.expected
      · exact same
      · rw [observed] at passed
        change (if (actual == branch.expected) = true then Except.ok () else Except.error _) =
          Except.ok () at passed
        have different : (actual == branch.expected) ≠ true := fun proof => same (eq_of_beq proof)
        simp [different] at passed
    obtain ⟨last, emitted, observation⟩ := replay_observes (observed.trans (congrArg Except.ok equal))
    refine ⟨⟨last, emitted, observation⟩, ?_⟩
    intro final effects trace
    have same := Except.ok.inj (observation.trace.symm.trans trace)
    obtain ⟨rfl, rfl⟩ := Prod.mk.inj same
    exact observation

theorem reachable_outcomes (prior : Reachable inherited before start)
    (passed : check start branch = .ok ()) :
    ∃ final effects, Reachable (inherited ++ branch.turns) (before ++ effects) final ∧
      Observes start branch.turns branch.expected effects final := by
  obtain ⟨⟨final, effects, proof⟩, _⟩ := successor_outcomes passed
  exact ⟨final, effects, prior.extend_trace proof.trace, proof⟩

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "0123456789abcdef0123456789abcdef", ⟨1, 2⟩⟩,
    3, 4, .runner, ⟨5, "start"⟩, ⟨1, 6⟩, ⟨1, 7⟩, "runner"⟩

def scenario : Scenario := ⟨.member, .codex, owner, 2, 1, 8, 80⟩

private def root : { state : State // create scenario = .ok state } :=
  match eq : create scenario with
  | .ok state => ⟨state, rfl⟩
  | .error _ => False.elim (by
      have success : (match create scenario with
        | .ok _ => true
        | .error _ => false) = true := by rfl
      simp [eq] at success)

def initial : State := root.val

theorem initial_reachable : Reachable [] [] initial := .initial root.property

private def head : OperationKey := ⟨owner.database, owner.runId, "prompt:head"⟩
private def later : OperationKey := ⟨owner.database, owner.runId, "prompt:later"⟩

private def original : Submission := ⟨head.key, .prompt, "alpha", 6000⟩
private def following : Submission := ⟨later.key, .prompt, "bravo", 6000⟩
private def replacement : Submission := { original with literal := "changed" }

private def alphaDigest : String :=
  "40d466b4a7c87ce901c1e832f8b8ee7b3b17e77f4e46156ecaa111a916f1763a"
private def bravoDigest : String :=
  "7cd4ecca4095324ba443d7085269ec47d74b3a6af501830f8be0f2323d9dbbd7"
private def changedDigest : String :=
  "b223b9ddfe20ffe35873da4306522eaf07df647bd58fc892ebf97e663d3687c6"

private def inputId (key : OperationKey) (id : Nat) (digest : String) (now : Int) :
    Input.Identity :=
  ⟨key.run, key.key, id, .prompt, digest, now, 2, owner.epoch⟩

private def first : Input.Identity := inputId head 1 alphaDigest 0
private def second : Input.Identity := inputId later 2 bravoDigest 1
private def old : Input.Identity := inputId head 1 alphaDigest 1
private def changed : Input.Identity := inputId head 1 changedDigest 2

private def firstEntry (row : Input.Row) (pending : Option Input.Change := none)
    (reading : Bool := false) (permit : Bool := false) : EntryView :=
  ⟨⟨head, first, row⟩, permit, pending, reading⟩

private def secondEntry : EntryView := ⟨⟨later, second, .ready⟩, false, none, false⟩

private def outcome (first : EntryView) (effects : List Effect := []) : Observation :=
  ⟨[first, secondEntry], [head, later], effects⟩

private def viewReady : EntryView := firstEntry .ready

private def requestId (ordinal : Nat) : RequestId := ⟨scenario.invocation, ordinal⟩

private def turn (time : Nat) : Turn :=
  { now := time, owner := .verified owner, wallStamp := "2026-02-03T01:02:00+00:00" }

private def issued (ordinal : Nat) (request : ReceiptRequest) : Effect :=
  .request (requestId ordinal) (.receipt request)

private def reply (ordinal : Nat) (request : ReceiptRequest) (response : Response) : Reply :=
  ⟨requestId ordinal, .receipt request, response⟩

private def emit (key : OperationKey) (row : Input.Row) (reason : Option String := none) : Effect :=
  .inputResult key row reason

private def border : String := String.ofList (List.replicate 80 '─')

private def editorFrame (text : String) (caret : Nat) : List UInt8 :=
  s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[5;1H{border}\r\n\x1b[1m›\x1b[0m {text}\r\n{border}\r\n  GPT-6\x1b[6;{caret + 3}H".toUTF8.data.toList

private def emptyFrame : List UInt8 := editorFrame "\x1b[2mAsk Codex\x1b[0m" 0

private def screenIndex (frames : List (List UInt8)) : Nat :=
  let screen := frames.foldl (fun terminal output =>
    (Terminal.feed terminal ⟨output.toArray⟩).1) initial.terminal
  (Terminal.snapshot screen).screenSeq

private def pane (time : Nat) (frames : List (List UInt8) := [emptyFrame]) : Turn :=
  { turn time with
    paneLocked := true
    drainedAt := some (screenIndex frames)
    drainAcquiredAt := some time
    drain := some (DrainInput.quiescent time) }

private def queueEntry (time ordinal : Nat) (payload : Submission) (identity : Input.Identity) : Turn :=
  { pane time [] with
    submissions := [payload]
    replies := [reply ordinal (.insert identity .deferred) (.storage .committed)] }

def commonQueue : Branch :=
  ⟨[queueEntry 0 0 original first, queueEntry 1 1 following second],
   [⟨[viewReady], [head], [issued 0 (.insert first .deferred), emit head .ready]⟩,
    outcome viewReady [issued 1 (.insert second .deferred), emit later .ready]]⟩

private def extend (left right : Branch) : Branch :=
  ⟨left.turns ++ right.turns, left.expected ++ right.expected⟩

private def beginTurn : Turn := { pane 2 with ptyReads := [emptyFrame] }

private def beginAck (committed : Bool) : Branch :=
  let pending := Input.Change.beginAttempt
  let row := if committed then Input.Row.inProgress else .ready
  ⟨[beginTurn, { pane 3 with
       replies := [reply 2 (.deferred first pending) (.storage (.lostReply committed))] },
      { pane 4 with replies := [reply 3 (.read first) .noResponse] }],
    [outcome (firstEntry .ready (some pending)) [.forwardedOutput emptyFrame],
     outcome (firstEntry row (some pending) true) [issued 2 (.deferred first pending)],
     outcome (firstEntry row (some pending) true) [issued 3 (.read first)]]⟩

private def literal (identity : Input.Identity) (attempt : Nat) (body : String) : WriteRequest :=
  ⟨.ordinary head identity.inputId, .literal, attempt, 0,
    ("\x1b[200~" ++ body ++ "\x1b[201~").toUTF8.data.toList⟩

private def writeTurn (time ordinal : Nat) (write : WriteRequest) : Turn :=
  { pane time with replies := [⟨requestId ordinal, .ptyWrite write,
      .write (.accepted write.bytes.length)⟩] }

private def recordedWrite (ordinal : Nat) (write : WriteRequest) : Effect :=
  .request (requestId ordinal) (.ptyWrite write)

def recoveredBegin (committed : Bool) : Branch :=
  let pending := Input.Change.beginAttempt
  let read := ReceiptRequest.read first
  let before := if committed then
      { pane 5 with replies := [reply 4 read (.receipt (some (first, .inProgress)))] }
    else { pane 5 with replies := [reply 4 read (.receipt (some (first, .ready)))] }
  let armed := firstEntry .inProgress none false true
  let prefixBranch := extend commonQueue (beginAck committed)
  if committed then
    let write := literal first 4 original.literal
    extend prefixBranch ⟨[before, writeTurn 6 5 write],
      [outcome armed [issued 4 read], outcome armed [recordedWrite 5 write]]⟩
  else
    let update := ReceiptRequest.deferred first pending
    let write := literal first 6 original.literal
    extend prefixBranch
      ⟨[before, { pane 6 with replies := [reply 5 update (.storage .committed)] },
        { pane 7 with replies := [reply 6 read (.receipt (some (first, .inProgress)))] },
        writeTurn 8 7 write],
       [outcome (firstEntry .ready (some pending)) [issued 4 read],
        outcome (firstEntry .inProgress (some pending) true) [issued 5 update],
        outcome armed [issued 6 read], outcome armed [recordedWrite 7 write]]⟩

def expiredBegin (committed : Bool) : Branch :=
  let source := if committed then Input.Source.inProgress else .ready
  let settlement := Input.Change.settle source
  let read := ReceiptRequest.read first
  let update := ReceiptRequest.deferred first settlement
  let settled := Input.Row.settled .notSubmitted
  extend (extend commonQueue (beginAck committed))
    ⟨[{ pane 5002 with replies := [reply 4 read (.receipt (some (first, source.row)))] },
      { pane 5003 with replies := [reply 5 update (.storage .committed)] },
      { pane 5004 with replies := [reply 6 read (.receipt (some (first, settled)))] }],
     [outcome (firstEntry source.row (some settlement)) [issued 4 read],
      outcome (firstEntry settled (some settlement) true) [issued 5 update],
      ⟨[firstEntry settled, secondEntry], [later],
        [issued 6 read, emit head settled (some "storage_unavailable")]⟩]⟩

def ineligibleHead : Branch :=
  extend commonQueue ⟨[pane 2 []], [outcome viewReady]⟩

def atDeadline : Branch :=
  let expiration := Input.Change.settle .ready
  let terminal := Input.Row.settled .notSubmitted
  let update := ReceiptRequest.deferred first expiration
  let read := ReceiptRequest.read first
  extend commonQueue ⟨[{ turn 2 with ptyReads := [emptyFrame] }, pane 5002,
      { pane 5003 with replies := [reply 2 update (.storage .committed)] },
      { pane 5004 with replies := [reply 3 read (.receipt (some (first, terminal)))] }],
    [outcome viewReady [.forwardedOutput emptyFrame],
      outcome (firstEntry .ready (some expiration)),
      outcome (firstEntry terminal (some expiration) true) [issued 2 update],
      ⟨[firstEntry terminal, secondEntry], [later],
        [issued 3 read, emit head terminal (some "delivery_budget_exhausted")]⟩]⟩

def conflictingReread : Branch :=
  let read := ReceiptRequest.read first
  let conflict := { first with digest := changedDigest }
  extend (extend commonQueue (beginAck true))
    ⟨[{ pane 5 with replies := [reply 4 read (.receipt (some (conflict, .inProgress)))] }],
     [outcome (firstEntry .inProgress none true)
       [issued 4 read, emit head .inProgress (some "deferred input state changed")]]⟩

inductive FirstAttempt where
  | held | rolledBack | committed
  deriving DecidableEq

def identityReuse (branch : FirstAttempt) : Branch :=
  let visible := { pane 0 with ptyReads := [emptyFrame] }
  let common : Branch := ⟨[visible], [⟨[], [], [.forwardedOutput emptyFrame]⟩]⟩
  let request := ReceiptRequest.insert old .immediate
  let originalBound : EntryView := ⟨⟨head, old, .inProgress⟩, false, none, false⟩
  let firstTurn := { pane 1 with submissions := [original] }
  let changedTurn := { pane 2 with submissions := [replacement] }
  if branch == .committed then
    let committed := { firstTurn with replies := [reply 0 request (.storage (.lostReply true))] }
    let conflict := emit head .inProgress (some "conflicting input operation key reuse")
    let nextOwner := { owner with epoch := owner.epoch + 1, process := ⟨8, "new-start"⟩ }
    let nextScenario := { scenario with owner := nextOwner, invocation := 2 }
    let reopened := { turn 3 with
      owner := .verified nextOwner
      reopen := some nextScenario
      priorOwner := .absent
      submissions := [replacement] }
    extend common ⟨[committed, changedTurn, reopened],
      [⟨[originalBound], [], [issued 0 request,
        emit head .inProgress (some "receipt insertion reply lost")]⟩,
       ⟨[originalBound], [], [conflict]⟩, ⟨[originalBound], [], [conflict]⟩]⟩
  else
    let (firstTurn, firstEffects, ordinal) := if branch == .held then
        ({ firstTurn with drainedAt := none, drainAcquiredAt := none, drain := none },
         [emit head .absent (some "ordinary input is held before insertion")], 0)
      else
        ({ firstTurn with replies := [reply 0 request (.storage .rolledBack)] },
         [issued 0 request, emit head .absent (some "ordinary input insertion did not commit")], 1)
    let insertion := ReceiptRequest.insert changed .immediate
    let bound : EntryView := ⟨⟨head, changed, .inProgress⟩, true, none, false⟩
    let write := literal changed ordinal replacement.literal
    let submittedFrame := editorFrame replacement.literal replacement.literal.length
    let submit : WriteRequest := ⟨.ordinary head changed.inputId, .submit, ordinal, 0, [13]⟩
    let submitTurn := { pane 1003 [emptyFrame, submittedFrame] with
      ptyReads := [submittedFrame]
      replies := [⟨requestId (ordinal + 2), .ptyWrite submit, .write (.accepted 1)⟩] }
    let record := ReceiptRequest.record changed .accepted
    let confirm := { pane 1053 [emptyFrame, submittedFrame, emptyFrame] with
      ptyReads := [emptyFrame]
      replies := [reply (ordinal + 3) record (.storage .committed)] }
    let accepted : EntryView := ⟨⟨head, changed, .accepted⟩, false, none, false⟩
    extend common ⟨[firstTurn,
        { changedTurn with replies := [reply ordinal insertion (.storage .committed)] },
        writeTurn 3 (ordinal + 1) write, submitTurn, confirm],
      [⟨[], [], firstEffects⟩, ⟨[bound], [], [issued ordinal insertion]⟩,
       ⟨[bound], [], [recordedWrite (ordinal + 1) write]⟩,
       ⟨[bound], [], [.forwardedOutput submittedFrame, recordedWrite (ordinal + 2) submit]⟩,
       ⟨[accepted], [], [.forwardedOutput emptyFrame, issued (ordinal + 3) record,
         emit head .accepted]⟩]⟩

private def fallbackKey : OperationKey := ⟨owner.database, owner.runId, "exec:fallback"⟩

private def fallbackIdentity : Input.Identity := ⟨fallbackKey.run, fallbackKey.key, 1, .exec,
  "b2bf4efd6d2a3dec4c1b4236a8a616e03d188cd5696cf5ac6c59d508667e9564", 1, 2, owner.epoch⟩

def fallbackExec : Branch :=
  let payload : Submission := ⟨fallbackKey.key, .exec, "true", 6000⟩
  let insertion := ReceiptRequest.insert fallbackIdentity .immediate
  let target := WriteTarget.ordinary fallbackKey fallbackIdentity.inputId
  let escape : WriteRequest := ⟨target, .literal, 0, 0, [27]⟩
  let stagedLiteral : WriteRequest := ⟨target, .literal, 0, 1, "! true".toUTF8.data.toList⟩
  let submit : WriteRequest := ⟨target, .submit, 0, 0, [13]⟩
  let record := ReceiptRequest.record fallbackIdentity .accepted
  let missing (turn : Turn) := { turn with nativeCapability := some ⟨some "0.177.3", [.prompt]⟩ }
  let bound : EntryView := ⟨⟨fallbackKey, fallbackIdentity, .inProgress⟩, true, none, false⟩
  let accepted : EntryView := ⟨⟨fallbackKey, fallbackIdentity, .accepted⟩, false, none, false⟩
  ⟨[{ pane 0 with ptyReads := [emptyFrame] },
    missing { pane 1 with submissions := [payload], replies := [reply 0 insertion (.storage .committed)] },
    missing (writeTurn 2 1 escape), { turn 501 with paneLocked := true }, writeTurn 502 2 stagedLiteral,
    pane 1501, writeTurn 1502 3 submit,
    { pane 1503 with replies := [reply 4 record (.storage .committed)] }],
   [⟨[], [], [.forwardedOutput emptyFrame]⟩,
    ⟨[bound], [], [issued 0 insertion]⟩,
    ⟨[bound], [], [recordedWrite 1 escape]⟩,
    ⟨[bound], [], []⟩,
    ⟨[bound], [], [recordedWrite 2 stagedLiteral]⟩,
    ⟨[bound], [], []⟩,
    ⟨[bound], [], [recordedWrite 3 submit]⟩,
    ⟨[accepted], [], [issued 4 record, emit fallbackKey .accepted]⟩]⟩

private def fallbackMenu : List UInt8 :=
  "\x1b[2J\x1b[4;1H  Would you like to run the following command?\r\n\x1b[1m› 1. Yes, proceed\x1b[0m".toUTF8.data.toList

def fallbackBeforeEscape : Branch :=
  let frames := [emptyFrame, fallbackMenu]
  let ready : EntryView := ⟨⟨fallbackKey, fallbackIdentity, .ready⟩, false, none, false⟩
  let requeue := ReceiptRequest.record fallbackIdentity .ready
  let blockedTurn := { pane 2 frames with
    ptyReads := [fallbackMenu]
    replies := [reply 1 requeue (.storage .committed)] }
  extend ⟨fallbackExec.turns.take 2, fallbackExec.expected.take 2⟩
    ⟨[blockedTurn],
     [⟨[ready], [fallbackKey], [.forwardedOutput fallbackMenu, issued 1 requeue,
       emit fallbackKey .ready (some "interaction_open")]⟩]⟩

def fallbackInterrupted : Branch :=
  let frames := [emptyFrame, fallbackMenu]
  let inProgress : EntryView := ⟨⟨fallbackKey, fallbackIdentity, .inProgress⟩, false, none, false⟩
  let uncertain : EntryView := ⟨⟨fallbackKey, fallbackIdentity, .uncertain⟩, false, none, false⟩
  let record := ReceiptRequest.record fallbackIdentity .uncertain
  extend ⟨fallbackExec.turns.take 3, fallbackExec.expected.take 3⟩
    ⟨[{ pane 502 frames with ptyReads := [fallbackMenu] },
      { pane 503 frames with replies := [reply 2 record (.storage .committed)] }],
     [⟨[inProgress], [], [.forwardedOutput fallbackMenu]⟩,
      ⟨[uncertain], [], [issued 2 record, emit fallbackKey .uncertain (some "interaction_open")]⟩]⟩

def checkAll : Except String Unit := do
  for (name, witness) in [("common FIFO", commonQueue), ("ineligible", ineligibleHead),
      ("at deadline", atDeadline), ("committed lost reply before expiry", recoveredBegin true),
      ("unchanged lost reply before expiry", recoveredBegin false),
      ("committed lost reply at expiry", expiredBegin true),
      ("unchanged lost reply at expiry", expiredBegin false),
      ("conflicting reread", conflictingReread),
      ("identity reuse after hold", identityReuse .held),
      ("identity reuse after rollback", identityReuse .rolledBack),
      ("identity reuse after commit", identityReuse .committed), ("fallback exec", fallbackExec),
      ("fallback requeued before Escape", fallbackBeforeEscape),
      ("fallback interrupted after Escape", fallbackInterrupted)] do
    (check initial witness).mapError (fun cause => s!"{name}: {cause}")

attribute [spec_entry] observe replay check successor_outcomes reachable_outcomes initial_reachable
  commonQueue recoveredBegin expiredBegin ineligibleHead atDeadline conflictingReread identityReuse
  fallbackExec fallbackBeforeEscape fallbackInterrupted checkAll

end Runner.DeferredWitness
