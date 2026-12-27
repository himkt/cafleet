import Spec.Runner

namespace Runner.InterruptedPaste

inductive Path where
  | prompt | exec | notification
  deriving DecidableEq, Repr

inductive Branch where
  | splitOpener | closeComplete | closeFailed | closeShort | closeTimeout | utf8Split
  | closeRetry | utf8Retry
  deriving DecidableEq, Repr

private def owner : Lifecycle.Ownership :=
  ⟨⟨"/cafleet.db", "instance", ⟨1, 2⟩⟩, 3, 4, .runner, ⟨5, "start"⟩,
    ⟨1, 6⟩, ⟨1, 7⟩, "runner"⟩

private def scenario (path : Path) : Scenario :=
  ⟨if path == .notification then .director else .member, .codex, owner, 2, 1, 12, 120⟩

private def created (path : Path) : {state : State // create (scenario path) = .ok state} :=
  match built : create (scenario path) with
  | .ok state => ⟨state, rfl⟩
  | .error _ => False.elim (by
    have succeeds : (match create (scenario path) with | .ok _ => true | .error _ => false) = true := by
      cases path <;> rfl
    simp [built] at succeeds)

private def bytes (value : String) : List UInt8 := value.toUTF8.data.toList

private def initialFrame : List UInt8 :=
  let border := String.ofList (List.replicate 120 '─')
  bytes s!"\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[8;1H{border}\r\n\x1b[1m›\x1b[0m \x1b[2mAsk Codex\x1b[0m\r\n{border}\r\n  GPT-6\x1b[9;3H"

private def paintedSeq (start : State) : Nat :=
  (Terminal.snapshot (Terminal.feedFinal start.terminal (ByteArray.mk initialFrame.toArray))).screenSeq

private def stateCheckFrame : List UInt8 := bytes (
  "\x1b[2J\x1b[1;1H  Would you like to run the following command?\r\n" ++
  "  Environment: local\r\n  Reason: Confirm the native permission form\r\n  $ true\r\n\r\n\r\n" ++
  "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
  "  Press enter to confirm or esc to cancel")

private def stamp : String := "2026-02-03T01:02:00+00:00"

private def turn (now : Nat) : Turn := { now, owner := .verified owner, wallStamp := stamp }

private def drained (now sequence : Nat) : Turn := { turn now with
  paneLocked := true
  drainedAt := some sequence
  drainAcquiredAt := some now
  drain := some (DrainInput.quiescent now) }

private def drainedModal (now sequence : Nat) : Turn :=
  let quiet := DrainInput.quiescent now
  let rounds := quiet.rounds.map fun round =>
    let facts := round.facts.map fun fact =>
      if fact.endpoint == .health then
        { fact with reply := .health (some ⟨false, 0, none, .interaction, .visible⟩) }
      else fact
    { round with facts }
  { drained now sequence with drain := some { quiet with rounds } }

private def reply (occurrence : Nat) (request : Request) (response : Response) : Reply :=
  ⟨⟨1, occurrence⟩, request, response⟩

private def record (occurrence : Nat) (write : WriteRequest) (result : WriteResult) : WriteRecord :=
  ⟨⟨1, occurrence⟩, write, result⟩

private def writeReply (entry : WriteRecord) : Reply :=
  ⟨entry.requestId, .ptyWrite entry.request, .write entry.result⟩

private def writeEffect (entry : WriteRecord) : Effect :=
  .request entry.requestId (.ptyWrite entry.request)

private def literalBody : String := "界a"

private def framed (operationPrefix body : String) : List UInt8 :=
  bytes (operationPrefix ++ "\x1b[200~" ++ body ++ "\x1b[201~")

private def literalWrite (target : WriteTarget) (attempt : Nat) (frame : List UInt8) (offset : Nat) : WriteRequest :=
  ⟨target, .literal, attempt, offset, frame.drop offset⟩

private def operationKey : OperationKey := ⟨owner.database, 3, "interrupted-paste"⟩

private def identity (kind : Input.Kind) : Input.Identity :=
  let digest := match kind with
    | .prompt => "5360e0153085431dd0018c69696d0b2c7438cf2491204c87c977572e4f86d027"
    | .exec => "4d5b90edc104dceda824612f71a610ba4cb8273ba557aef3bde316e090a44d38"
  ⟨3, operationKey.key, 1, kind, digest, 0, 2, 4⟩

private def ordinaryResult (branch : Branch) : WriteResult :=
  match branch with
  | .closeFailed => .failed
  | .closeShort => .accepted 5
  | _ => .accepted 6

private def retrying (branch : Branch) : Bool := [.closeRetry, .utf8Retry].contains branch

private def brokenScalar (branch : Branch) : Bool := [.utf8Split, .utf8Retry].contains branch

private def ordinaryCase (path : Path) (branch : Branch) : Example :=
  let start := (created path).val
  let seq := paintedSeq start
  let (kind, operationPrefix) : Input.Kind × String := if path == .exec then (.exec, "! ") else (.prompt, "")
  let id := identity kind
  let selected : ReceiptMetadata := { method := some .profile }
  let insert := Request.receipt (.insert id .immediate selected)
  let propose := { drained 0 seq with
    ptyReads := [initialFrame]
    submissions := [⟨operationKey.key, kind, literalBody, 5000⟩]
    replies := [reply 0 insert (.storage .committed)] }
  let target := WriteTarget.ordinary operationKey 1
  let frame := framed operationPrefix literalBody
  let openerOffset := operationPrefix.utf8ByteSize + 2
  let interruptedOffset := if brokenScalar branch then operationPrefix.utf8ByteSize + 7
    else if branch == .closeRetry then frame.length - 6 else frame.length - 4
  let first := record 1 (literalWrite target 0 frame 0) (.accepted openerOffset)
  let more := record 2 (literalWrite target 0 frame openerOffset) (.accepted (interruptedOffset - openerOffset))
  let firstTurn := { drained 1 seq with replies := [writeReply first] }
  let moreTurn := { drained 2 seq with replies := [writeReply more] }
  let checkReads := if retrying branch then [] else [stateCheckFrame]
  let atCheck := seq + (checkReads.map List.length).sum
  let evidence := fun now => if retrying branch then drained now atCheck else drainedModal now atCheck
  let cutoff := { evidence 4800 with ptyReads := checkReads }
  let opened := branch != .splitOpener
  let closeRequest : WriteRequest := ⟨target, .closePaste, 0, 0, [27, 91, 50, 48, 49, 126]⟩
  let close := record 3 closeRequest (if retrying branch then .noIO else ordinaryResult branch)
  let closeTurn := { evidence 4800 with replies := [writeReply close] }
  let retry := record 4 closeRequest (.accepted 6)
  let retryTurn := { evidence 4900 with replies := [writeReply retry] }
  let last := if !opened then 2 else if retrying branch then 5 else 4
  let (reason, cause) : String × Events.StopCause :=
    if branch == .closeFailed || branch == .closeShort then ("write_failed", .writeFailed)
    else if branch == .closeRetry then ("deadline_expired", .deadlineExpired)
    else ("short_write", .shortWrite)
  let metadata := { selected with stopCause := some cause }
  let final := Request.receipt (.record id .uncertain metadata)
  let settled := { turn (if retrying branch then 4901 else 4801) with replies := [reply last final (.storage .committed)] }
  let literalWrites := [first] ++ (if opened then [more] else [])
  let cleanup := if !opened then [] else if retrying branch then [close, retry] else [close]
  let writes := literalWrites ++ cleanup
  let turns := [propose, firstTurn] ++ (if opened then [moreTurn, cutoff, closeTurn] else [cutoff]) ++
    (if retrying branch then [retryTurn] else []) ++ [settled]
  let effects : List Effect := [.forwardedOutput initialFrame, .request ⟨1, 0⟩ insert] ++
    literalWrites.map writeEffect ++ checkReads.map Effect.forwardedOutput ++ cleanup.map writeEffect ++
    [.request ⟨1, last⟩ final, .inputResult operationKey .uncertain (some reason) metadata]
  ⟨start.scenario, start, turns,
    ⟨effects, ⟨[], none, none, false, [], [⟨operationKey, id, .uncertain, metadata⟩], writes⟩, .running⟩⟩

private def message : Storage.MessageRow :=
  { id := 1, sender := 3, recipient := 2, createdAt := stamp, status := "queued", statusTimestamp := stamp,
    text := literalBody }

private def reservation : Queue.Reservation := ⟨2, 1, stamp⟩

private def notificationTarget : MessageTarget := ⟨⟨owner.database, 2⟩, 1⟩

private def messageBody : String := "[cafleet #1 from #3] resume your work if something was running | body: 界a"

private def directorIdentity : DirectorStatus.Identity := Witness.directorTestIdentity owner 2

private def directorTurn (input : Turn) (publish : Bool) : Turn :=
  { input with directorStatus := some (Witness.directorTestHost directorIdentity input.now publish) }

private def firstPublication : List Effect :=
  let sample : DirectorStatus.Sample := ⟨stamp, ⟨12, 120⟩, some ⟨5, 40⟩, ⟨.ready, "ready", some 1⟩, none⟩
  Witness.directorTestPublicationEffects directorIdentity 4600 sample

private structure RelaySuffix where
  turns : List Turn
  effects : List Effect
  writes : List WriteRecord
  status : Status

private def relaySuffix (branch : Branch) : RelaySuffix :=
  if branch == .splitOpener then
    ⟨[], [.diagnostic "interrupted paste opening marker", .exit 1], [], .completed 1⟩
  else
    let target := WriteTarget.message notificationTarget
    let offset := if branch == .utf8Split then 0 else 2
    let closer : List UInt8 := if branch == .utf8Split then [27, 91, 50, 48, 49, 126] else [50, 48, 49, 126]
    let short := branch == .closeShort || branch == .closeTimeout
    let result := if branch == .closeFailed then WriteResult.failed
      else .accepted (if short then 1 else closer.length)
    let close := record 4 ⟨target, .closePaste, 1, offset, closer⟩ result
    let continueClose := record 5 ⟨target, .closePaste, 1, offset + 1, closer.drop 1⟩ (.accepted (closer.length - 1))
    let humanId := if short then 6 else 5
    let human := record humanId ⟨.human, .forward, humanId, 0, [120]⟩ (.accepted 1)
    if branch == .closeFailed then
      ⟨[{ turn 4800 with replies := [writeReply close] }], [writeEffect close, .exit 1], [close], .completed 1⟩
    else if branch == .closeTimeout then
      ⟨[{ turn 4800 with replies := [writeReply close] }, directorTurn (turn 5050) false],
        [writeEffect close, .exit 1] ++ Witness.directorTestOpening directorIdentity 5050, [close], .completed 1⟩
    else if short then
      ⟨[{ turn 4800 with replies := [writeReply close] },
        directorTurn { turn 5049 with replies := [writeReply continueClose, writeReply human] } false],
        [writeEffect close, writeEffect continueClose, writeEffect human] ++ Witness.directorTestOpening directorIdentity 5049,
        [close, continueClose, human], .running⟩
    else
      ⟨[{ turn 4800 with replies := [writeReply close, writeReply human] }],
        [writeEffect close, writeEffect human], [close, human], .running⟩

private def notificationCase (branch : Branch) : Example :=
  let start := (created .notification).val
  let seq := paintedSeq start
  let frame := framed "" messageBody
  let target := WriteTarget.message notificationTarget
  let interruptedOffset := if branch == .utf8Split then 6 + (bytes "[cafleet #1 from #3] resume your work if something was running | body: ").length + 1
    else frame.length - 4
  let reserve := Request.reserve owner reservation
  let first := record 1 (literalWrite target 1 frame 0) (.accepted 2)
  let more := record 2 (literalWrite target 1 frame 2) (.accepted (interruptedOffset - 2))
  let staged := directorTurn { drained 4600 seq with
    ptyReads := [initialFrame]
    inserts := [message]
    headAssociation := some (.ordinary owner.database message.id)
    replies := [reply 0 reserve (.storage .committed), writeReply first] } true
  let continued := { drained 4601 seq with replies := [writeReply more] }
  let opened := branch != .splitOpener
  let transactionId := if opened then 3 else 2
  let transaction := Request.uncertain owner reservation stamp
  let cutoff := { turn 4800 with
    outerReads := [[120]]
    replies := [reply transactionId transaction (.storage .committed)] }
  let suffix := relaySuffix branch
  let turns := [staged] ++ (if opened then [continued] else []) ++ [cutoff] ++ suffix.turns
  let writes := [first] ++ (if opened then [more] else [])
  let effects := [.forwardedOutput initialFrame] ++ Witness.directorTestOpening directorIdentity 4600 ++
    [.request ⟨1, 0⟩ reserve, writeEffect first] ++ firstPublication ++
    (if opened then [writeEffect more] else []) ++ [.request ⟨1, transactionId⟩ transaction] ++ suffix.effects
  let uncertain := { message with status := "uncertain" }
  let occupancy : Occupied := { target := notificationTarget }
  ⟨start.scenario, start, turns,
    ⟨effects, ⟨[uncertain], some occupancy, none, false, [], [], writes ++ suffix.writes⟩, suffix.status⟩⟩

def scenarioCase (path : Path) (branch : Branch) : Example :=
  if path == .notification then notificationCase branch else ordinaryCase path branch

def matrix : List (Path × Branch) :=
  ([.prompt, .exec] : List Path).flatMap (fun path =>
    [.splitOpener, .closeComplete, .closeFailed, .closeShort, .utf8Split, .closeRetry, .utf8Retry].map (path, ·)) ++
  [.splitOpener, .closeComplete, .closeFailed, .closeShort, .closeTimeout, .utf8Split].map (.notification, ·)

def prefixLength (path : Path) : Nat := if path == .notification then 1 else 2

theorem common_prefix (path : Path) (first second : Branch) :
    (scenarioCase path first).turns.take (prefixLength path) =
      (scenarioCase path second).turns.take (prefixLength path) := by
  cases path <;> rfl

def acceptedBytes (records : List WriteRecord) : List UInt8 :=
  records.flatMap fun entry => match entry.result with
    | .accepted count => entry.request.bytes.take count
    | _ => []

theorem start_reachable (path : Path) (branch : Branch) : Reachable [] [] (scenarioCase path branch).start := by
  cases path <;> exact .initial (created _).property

theorem checked_accepts (path : Path) (branch : Branch)
    (verified : let e := scenarioCase path branch; check e.scenario e.start e.turns e.observation = .ok ()) :
    let e := scenarioCase path branch; Accepts e.scenario e.start e.turns e.observation :=
  ⟨⟨[], [], start_reachable path branch⟩, verified⟩

def certifiedCase (path : Path) (branch : Branch) :
    Except String {e : Example // Accepts e.scenario e.start e.turns e.observation} :=
  let e := scenarioCase path branch
  match verified : check e.scenario e.start e.turns e.observation with
  | .ok () => .ok ⟨e, checked_accepts path branch verified⟩
  | .error error => .error error

def checkExamples : Except String Unit := do
  for (path, branch) in matrix do
    let label := s!"{repr path} {repr branch}"
    let certified ← (certifiedCase path branch).mapError (fun error => s!"{label}: {error}")
    let e := certified.val
    let (final, _) ← run e.start e.turns
    let actual := final.writes
    let child := acceptedBytes actual
    unless child == acceptedBytes e.observation.visible.writes &&
        !actual.any (·.request.stage == .submit) do
      throw s!"{label}: child bytes or suppressed submit key differ"
    if brokenScalar branch && (String.fromUTF8? (ByteArray.mk child.toArray)).isSome then
      throw s!"{label}: cleanup lost the interrupted UTF-8 byte"
    if path == .notification then
      let relayed := actual.any (·.request.stage == .forward)
      let shouldRelay := [.closeComplete, .closeShort, .utf8Split].contains branch
      unless relayed == shouldRelay && final.outer.retained == (if shouldRelay then [] else [120]) do
        throw s!"{label}: retained input or relay boundary differs"
    else
      let some entry := final.input.entry operationKey | throw s!"{label}: missing receipt"
      let .stopped (.positive literalCount) := entry.current.live
        | throw s!"{label}: interrupted literal lost its recorded prefix"
      let writtenLiteral := acceptedBytes (actual.filter (·.request.stage == .literal))
      unless !entry.submitted && entry.current.row == .uncertain && literalCount == writtenLiteral.length do
        throw s!"{label}: interrupted literal did not settle from the partial stage"

theorem checked_successor (path : Path) (branch : Branch)
    (verified : let e := scenarioCase path branch; check e.scenario e.start e.turns e.observation = .ok ()) :
    let e := scenarioCase path branch
    ∃ next, Trace e.start e.turns e.observation.effects next ∧
      next.visible = e.observation.visible ∧ next.status = e.observation.status := by
  let e := scenarioCase path branch
  change check e.scenario e.start e.turns e.observation = .ok () at verified
  change ∃ next, Trace e.start e.turns e.observation.effects next ∧
    next.visible = e.observation.visible ∧ next.status = e.observation.status
  have matching : e.start.scenario = e.scenario := by cases path <;> rfl
  cases evaluated : run e.start e.turns with
  | error cause => simp [check, matching, evaluated, Bind.bind, Except.bind] at verified
  | ok pair =>
    obtain ⟨next, emitted⟩ := pair
    by_cases effectsMatch : e.observation.effects = emitted
    · by_cases visibleMatch : e.observation.visible = next.visible
      · by_cases statusMatch : e.observation.status = next.status
        · exact ⟨next, by simpa [Trace, effectsMatch] using evaluated, visibleMatch.symm, statusMatch.symm⟩
        · simp [check, matching, evaluated, Bind.bind, Except.bind, effectsMatch, visibleMatch, statusMatch] at verified
      · simp [check, matching, evaluated, Bind.bind, Except.bind, effectsMatch, visibleMatch] at verified
    · simp [check, matching, evaluated, Bind.bind, Except.bind, effectsMatch] at verified

theorem checked_all_successors (path : Path) (branch : Branch)
    (verified : let e := scenarioCase path branch; check e.scenario e.start e.turns e.observation = .ok ())
    (replayed : let e := scenarioCase path branch; Trace e.start e.turns effects next) :
    let e := scenarioCase path branch
    effects = e.observation.effects ∧ next.visible = e.observation.visible ∧ next.status = e.observation.status := by
  obtain ⟨expected, accepted, visible, status⟩ := checked_successor path branch verified
  unfold Trace at replayed accepted
  have same := Except.ok.inj (replayed.symm.trans accepted)
  cases same
  exact ⟨rfl, visible, status⟩

def submitRequests (effects : List Effect) : Nat :=
  effects.countP fun effect => match effect with
    | .request _ (.ptyWrite write) => write.stage == .submit
    | _ => false

theorem checked_no_submit (path : Path) (branch : Branch)
    (verified : let e := scenarioCase path branch; check e.scenario e.start e.turns e.observation = .ok ())
    (replayed : let e := scenarioCase path branch; Trace e.start e.turns effects next) :
    submitRequests effects = 0 := by
  rw [(checked_all_successors path branch verified replayed).1]
  cases path <;> cases branch <;> first
    | rfl
    | simp [scenarioCase, notificationCase, relaySuffix, firstPublication, submitRequests,
        writeEffect, record, literalWrite,
        Witness.directorTestOpening, Witness.directorTestPublicationEffects, List.countP_append, List.countP_map]

attribute [spec_entry] scenarioCase certifiedCase checkExamples common_prefix start_reachable checked_accepts
  checked_successor checked_all_successors checked_no_submit

end Runner.InterruptedPaste

attribute [guide_entry] Runner.InterruptedPaste.checked_accepts
  Runner.InterruptedPaste.checkExamples Runner.InterruptedPaste.checked_successor
  Runner.InterruptedPaste.checked_no_submit
