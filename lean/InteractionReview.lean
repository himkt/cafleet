import Spec.Runner.Checked
import Spec.Runner.Deferred
import Spec.Runner.Submission
import ReviewSupport

open Runner ReviewSupport

private def run (label : String) (start : Checked.State) (turns : List Checked.Turn) :
    IO (Checked.State × List Effect) :=
  match Checked.run start turns with
  | .ok (final, effects, _) => pure (final, effects)
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

private def rawTurns (turns : List Turn) : List Checked.Turn :=
  turns.map fun turn => (turn, [])

private def served (template : Turn) (now : Nat) (reads : List (List UInt8) := []) : Turn :=
  { now, owner := template.owner, wallStamp := template.wallStamp, ptyReads := reads,
    paneLocked := true, drainAcquiredAt := some now, drain := some (DrainInput.quiescent now) }

private def requestedWrites (effects : List Effect) : List (RequestId × WriteRequest) :=
  effects.filterMap fun
    | .request id (.ptyWrite write) => some (id, write)
    | _ => none

private def recordStop (label : String) (stopped : Checked.State) (entry : InputService.Entry)
    (turn : Turn) (cause : Events.StopCause) : IO Checked.State := do
  let current := stopped.planning.runner
  let metadata := { entry.metadata with stopCause := some cause }
  let request := Request.receipt (.record entry.identity .uncertain metadata)
  let (recorded, effects) ← run label stopped
    [({ turn with replies := [⟨current.nextId, request, .storage .committed⟩] }, [])]
  expectExact label effects [.request current.nextId request,
    .inputResult entry.key .uncertain (some (Events.StopCause.text cause)) metadata]
  expectExact s!"{label}: durable receipt" recorded.planning.runner.input.receipts
    [⟨entry.key, entry.identity, .uncertain, metadata⟩]
  return recorded

private def checkReceiptStage (label : String) (start : Checked.State) (template : Turn) (now : Nat)
    (stage : Events.Stage) : IO Unit := do
  let state := start.planning.runner
  let receipt ← fixtureItem state.input.receipts 0
  let read := Request.receipt (.read receipt.identity 1000)
  let query := { served template now with
    receiptControl := some (.query receipt.key receipt.identity (now + 1000))
    replies := [⟨state.nextId, read, .receipt (some (receipt.identity, receipt.row)) receipt.metadata⟩] }
  let (_, report) ← run label start [(query, [])]
  expectExact label report
    [.request state.nextId read, .receiptControlResult receipt.key (.present receipt stage
      (state.input.entries.head?.bind (·.outputSequence)))]

private def approvalScreen (bracketed : Bool) (draft : String := "") : List UInt8 :=
  let border := String.ofList (List.replicate 120 '─')
  ("\x1b[?1049h" ++ (if bracketed then "\x1b[?2004h" else "") ++
    "\x1b[2J\x1b[20;1H  Would you like to run the following command?\r\n" ++
    "  Environment: local\r\n  Reason: fixture\r\n  $ echo fixture\r\n\r\n\r\n" ++
    "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
    "  Press enter to confirm or esc to cancel" ++
    s!"\x1b[36;1H{border}\r\n\x1b[1m›\x1b[0m {draft}\r\n{border}\r\n  GPT-6\x1b[26;1H").toUTF8.data.toList

private def checkPostSubmitInteraction : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let (submitted, effects) ← run "verified profile through Enter" (Checked.start fixture.start [])
    (rawTurns (fixture.turns.take 4))
  expectExact "verified submit sends one Enter" (VerifiedSubmit.enterCount effects) 1
  let state := submitted.planning.runner
  let entry ← fixtureItem state.input.entries 0
  let some verification := entry.verification
    | throw <| IO.userError "submitted fixture lacks the verification window"
  let template ← fixtureItem fixture.turns 4
  let now := state.clock
  let accepted := Request.receipt (.record entry.identity .accepted entry.metadata)
  let confirm := fun (turn : Turn) =>
    { turn with replies := [⟨state.nextId, accepted, .storage .committed⟩] }
  let clearedApproval := approvalScreen false
  let (measured, measuredEffects) ← run "new measured interaction can corroborate submission" submitted
    (rawTurns [served template (now + 20) [clearedApproval],
      confirm (served template (now + 120) [clearedApproval])])
  expectExact "verified new approval confirms only after its candidate settles"
    measuredEffects [.forwardedOutput clearedApproval, .forwardedOutput clearedApproval,
      .request state.nextId accepted, .inputResult entry.key .accepted none entry.metadata]
  expectExact "new measured approval durably settles the submitted receipt"
    (measured.planning.runner.input.receipts.map (·.row)) [.accepted]

  let approvalWithDraft := approvalScreen false "echo test259"
  let bare := template.ptyReads
  let (held, heldEffects) ← run "retained approval blocks bare corroboration after Enter" submitted
    (rawTurns [served template (now + 20) [approvalWithDraft], served template (now + 120) [approvalWithDraft],
      served template (now + 121) bare, served template (now + 171)])
  expectExact "blocked verification only forwards child output" heldEffects
    (([approvalWithDraft, approvalWithDraft] ++ bare).map Effect.forwardedOutput)
  expectExact "blocked verification keeps the receipt in progress" (held.planning.runner.input.receipts.map (·.row))
    [.inProgress]
  expectExact "bare samples cannot clear the retained episode early"
    held.planning.runner.interactionEpisodes.clearSince (some (now + 121))
  let (confirmed, effects) ← run "corroborate only after the retained approval closes" held
    (rawTurns [served template (now + 371), served template (now + 420),
      confirm (served template (now + 421))])
  expectExact "post-close bare samples need a fresh 50 ms window" effects
    [.request state.nextId accepted, .inputResult entry.key .accepted none entry.metadata]
  expectExact "post-close verification durably settles the submitted receipt"
    (confirmed.planning.runner.input.receipts.map (·.row)) [.accepted]
  let (expired, effects) ← run "retained approval does not extend the original cutoff" held
    [(served template verification.cutoff [approvalWithDraft], [])]
  expectExact "expiry sends no second Enter" (requestedWrites effects) []
  let _ ← recordStop "expiry records a submitted but unconfirmed result" expired entry
    (served template (verification.cutoff + 1)) .submitUnconfirmed

private def memberBinding (scenario : Scenario) (stamp : String) : WriteBoundary.Binding :=
  .member ⟨scenario.recipient, "session", "server", "tmux", "codex", stamp,
    0, .left, some ⟨"@1", "worker", "%2"⟩⟩

private def retainedApproval (fixture : Example) (template : Turn) (binding : WriteBoundary.Binding)
    (bracketed : Bool := false) :
    IO Checked.State := do
  let initial := Checked.start fixture.start [⟨fixture.scenario.owner, binding⟩]
  let ticks := [served template 0 [approvalScreen bracketed],
    { now := 100, owner := template.owner, wallStamp := template.wallStamp },
    served template 101 template.ptyReads]
  let (cleared, _) ← run "approval followed by clear editor" initial (rawTurns ticks)
  let episode := cleared.planning.runner.interactionEpisodes
  expectExact "a cleared editor still retains the approval"
    (episode.active.map fun active => (active.sequence, active.liveRule, active.visible))
    (some (1, "codex-exec-approval", false))
  expectExact "approval clear time" episode.clearSince (some 101)
  return cleared

private def checkOrdinaryInteractionGate : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← fixtureItem fixture.turns 0
  let reply ← fixtureItem proposal.replies 0
  let .receipt (.insert identity .immediate profile) := reply.request
    | throw <| IO.userError "expected verified prompt insertion"
  let retained ← retainedApproval fixture proposal (memberBinding fixture.scenario proposal.wallStamp)
  let deferred : ReceiptMetadata := { deferred := some (proposal.wallStamp, "interaction_open") }
  let request := Request.receipt (.insert { identity with createdAt := 350 } .deferred deferred)
  let early := { served proposal 350 with
    submissions := proposal.submissions
    replies := [⟨reply.id, request, .storage .committed⟩] }
  let (held, effects) ← run "ordinary intake at 249 ms of clear time" retained
    [(early, [])]
  expectExact "retained approval queues the ordinary prompt" held.planning.runner.input.receipts
    [⟨⟨fixture.scenario.owner.database, identity.run, identity.key⟩,
      { identity with createdAt := 350 }, .ready, deferred⟩]
  expectExact "retained approval emits no ordinary write" (requestedWrites effects) []
  let immediate := Request.receipt (.insert { identity with createdAt := 351 } .immediate profile)
  let openTurn := { served proposal 351 with
    submissions := proposal.submissions
    replies := [⟨reply.id, immediate, .storage .committed⟩] }
  let (admitted, _) ← run "ordinary intake after verified close" retained
    [(openTurn, [])]
  expectExact "verified close releases the retained approval" admitted.planning.runner.interactionEpisodes.active.isNone true
  let literal ← fixtureItem fixture.turns 1
  let (written, effects) ← run "ordinary write after verified close" admitted
    [({ served proposal 352 with replies := literal.replies }, [])]
  expectExact "ordinary admission writes the pinned prompt after close" ((requestedWrites effects).map (·.2.bytes))
    ["echo test259".toUTF8.data.toList]
  expectExact "ordinary write remains bound to the admitted receipt" (written.planning.runner.input.receipts.map (·.row))
    [.inProgress]

private def checkNotificationInteractionGate : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← fixtureItem fixture.turns 0
  let binding := memberBinding fixture.scenario proposal.wallStamp
  let retained ← retainedApproval fixture proposal binding true
  let owner := fixture.scenario.owner
  let row : Storage.MessageRow := {
    id := 1
    sender := 3
    recipient := 2
    createdAt := proposal.wallStamp
    status := "queued"
    statusTimestamp := proposal.wallStamp
    text := "hi" }
  let association := HeadAssociation.ordinary owner.database row.id
  let early := { served proposal 350 with inserts := [row], headAssociation := some association }
  let (held, effects) ← run "notification at 249 ms of clear time" retained [(early, [])]
  expectExact "retained approval permits insertion but leaves the queue unreserved" held.planning.runner.queued [row]
  expectExact "retained approval emits no reservation or PTY request" effects []
  let reserve : Request := .reserve owner ⟨row.recipient, row.id, 1, 0, proposal.wallStamp⟩
  let write : WriteRequest := ⟨.message ⟨⟨owner.database, row.recipient⟩, row.id, 1⟩, .literal, 1, 0,
    "\x1b[200~[cafleet #1 from #3] resume your work if something was running | body: hi\x1b[201~".toUTF8.data.toList⟩
  let id : RequestId := ⟨1, 1⟩
  let opened := { served proposal 351 with
    inserts := [row]
    headAssociation := some association
    replies := [⟨⟨1, 0⟩, reserve, .storage .committed⟩, ⟨id, .ptyWrite write, .outstanding⟩] }
  let receipt ← recordedWriteReceipt retained.planning.runner opened binding
  expectExact "notification boundary has the expected literal" (receipt.id, receipt.write) (id, write)
  let (_, effects) ← run "notification after 250 ms of verified clear time" retained [(opened, [receipt])]
  expectExact "verified close permits the exact reservation and literal" effects
    [.request ⟨1, 0⟩ reserve, .request id (.ptyWrite write)]

private def checkReadySuspension (interaction : Bool) : IO Unit := do
  let fixture := DeferredWitness.atDeadline
  let initial := Checked.start DeferredWitness.initial []
  let (timed, _) ← run "queue the head and start its retry budget without a drain" initial
    (rawTurns (fixture.turns.take 3))
  let before := timed.planning.runner
  let head ← fixtureItem before.input.entries 0
  expectExact "the original ready head has a five-second budget"
    (head.deferredAttemptStarted, head.deadline) (true, 5002)
  expectExact "the original head still owns the queued payload"
    (head.current.row, head.payload.literal, match head.current.live with | .queued => true | _ => false)
    (.ready, "alpha", true)
  let verified := VerifiedSubmit.scenarioCase .prompt .accepted
  let clear ← fixtureItem verified.turns 0
  let draft ← fixtureItem verified.turns 3
  let obstruction := if interaction then [approvalScreen false] else draft.ptyReads
  let blocked := { served clear 3 obstruction with resize := some (40, 120), owner := .verified before.scenario.owner }
  let heldTurn := fun now => served blocked now
  let label := if interaction then "measured interaction" else "busy composer"
  let (held, emitted) ← run s!"{label} holds the timed ready head through its old deadline" timed
    (rawTurns [blocked, heldTurn 103, heldTurn 5003])
  let after := held.planning.runner
  let retained ← fixtureItem after.input.entries 0
  let inputEffects := fun (effects : List Effect) => effects.filter fun
    | .housekeeping _ | .forwardedOutput _ => false
    | _ => true
  expectExact s!"{label}: no input request, publication or PTY write" (inputEffects emitted) []
  expectExact s!"{label}: hold preserves both receipts and FIFO order"
    (after.input.receipts, after.input.fifo) (before.input.receipts, before.input.fifo)
  expectExact s!"{label}: elapsed waiting preserves the exact queued payload and releases the attempt"
    (retained.current.row, retained.payload, retained.deferredAttemptStarted,
      match retained.current.live with | .queued => true | _ => false)
    (.ready, head.payload, false, true)
  if interaction then
    expectExact "the approval is still visible after the old deadline"
      (Detector.measuredInteraction after.interactionEpisodes) (some (1, "codex-exec-approval"))
  let cleaned := served blocked 5100 clear.ptyReads
  let readyAt := if interaction then 5350 else 5100
  let resumeTurns := if interaction then [cleaned, heldTurn readyAt] else [cleaned]
  let (ready, effects) ← run s!"{label}: eligibility starts a fresh attempt" held (rawTurns resumeTurns)
  expectExact "resumed head still sends nothing before durable begin" (inputEffects effects) []
  let entered ← fixtureItem ready.planning.runner.input.entries 0
  expectExact "resumed head gets the full five-second budget"
    (entered.identity, entered.deadline, entered.current.row,
      match entered.current.live with | .pending .beginAttempt deadline => some deadline | _ => none)
    (head.identity, readyAt + 5000, .ready, some (readyAt + 5000))
  let beginId := ready.planning.runner.nextId
  let metadata := { head.metadata with method := some .profile }
  let begin := Request.receipt (.deferred head.identity .beginAttempt metadata)
  let beginTurn := { heldTurn (readyAt + 1) with replies := [⟨beginId, begin, .storage .committed⟩] }
  let (begun, effects) ← run "resume the exact queued head in storage" ready [(beginTurn, [])]
  expectExact "fresh attempt commits only the head's begin" (inputEffects effects) [.request beginId begin]
  expectExact "begin preserves the follower and keeps the head first" begun.planning.runner.input.fifo before.input.fifo
  expectExact "begin selects the original receipt" (begun.planning.runner.input.receipts.head?.map (·.identity))
    (some head.identity)

private def profileReservation (body : String) (bracketed : Bool) : IO (Checked.State × Turn × Turn) := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← fixtureItem fixture.turns 0
  let submission ← fixtureItem proposal.submissions 0
  let response ← fixtureItem proposal.replies 0
  let .receipt (.insert identity .immediate metadata) := response.request
    | throw <| IO.userError "expected an immediate profile fixture"
  let digest ← match payloadDigest identity.run .prompt body with
    | .ok result => pure result
    | .error cause => throw <| IO.userError cause
  let reads := proposal.ptyReads ++ if bracketed then ["\x1b[?2004h".toUTF8.data.toList] else []
  let propose := { served proposal 0 reads with
    submissions := [{ submission with literal := body }]
    replies := [{ response with request := .receipt (.insert { identity with digest } .immediate metadata) }] }
  let literal ← fixtureItem fixture.turns 1
  let (reserved, effects) ← run "commit the immediate profile reservation" (Checked.start fixture.start [])
    [(propose, [])]
  expectExact "immediate reservation precedes the first PTY request" (requestedWrites effects) []
  expectExact "immediate reservation binds the selected profile and exact literal"
    reserved.planning.runner.input.receipts
    [⟨⟨fixture.scenario.owner.database, identity.run, identity.key⟩, { identity with digest }, .inProgress, metadata⟩]
  return (reserved, proposal, literal)

private def profilePrefix (body : String) (bracketed : Bool) (count : Nat) :
    IO (Checked.State × Turn × InputService.Entry × WriteRequest) := do
  let (reserved, _, literal) ← profileReservation body bracketed
  let reply ← fixtureItem literal.replies 0
  let .ptyWrite original := reply.request
    | throw <| IO.userError "expected a profile literal fixture"
  let bytes := (if bracketed then "\x1b[200~" ++ body ++ "\x1b[201~" else body).toUTF8.data.toList
  let write := { original with bytes }
  let writeTurn := { served literal literal.now with
    replies := [⟨reply.id, .ptyWrite write, .write (.accepted count)⟩] }
  let (written, effects) ← run "write a positive profile prefix" reserved [(writeTurn, [])]
  expectExact "profile attempted the exact pinned literal" (requestedWrites effects) [(reply.id, write)]
  let observed ← fixtureItem written.planning.runner.writes 0
  expectExact "profile retains the actual positive syscall count" observed.result (.accepted count)
  let entry ← fixtureItem written.planning.runner.input.entries 0
  expectExact "profile literal deadline" entry.deadline 5000
  return (written, literal, entry, write)

private def checkProfileInteraction : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let (written, literal, entry, _) ← profilePrefix "echo test259" false "echo test259".utf8ByteSize
  let early ← fixtureItem fixture.turns 2
  let submit ← fixtureItem fixture.turns 3
  let (_, unblocked) ← run "clear profile can still submit" written (rawTurns [early, submit])
  expectExact "clear profile sends exactly Enter" ((requestedWrites unblocked).map (·.2.bytes)) [[13]]
  let now := literal.now + 1
  let (interrupted, denied) ← run "interaction interrupts the written profile" written
    [(served literal now [approvalScreen false], [])]
  expectExact "interaction sends no profile suffix or Enter" (requestedWrites denied) []
  let _ ← recordStop "profile durable interaction stop" interrupted entry (served literal (now + 1))
    .interactionCandidate

private def checkProfileInterruption (label body : String) (bracketed : Bool) (count : Nat)
    (observedAt : Option Nat) (output : List (List UInt8)) (cleanup : Bool) (cause : Events.StopCause) : IO Unit := do
  let (written, literal, entry, write) ← profilePrefix body bracketed count
  let atMs := observedAt.getD (literal.now + 1)
  let (stopped, effects) ← run label written [(served literal atMs output, [])]
  expectExact s!"{label}: interruption forwards only child output" effects (output.map Effect.forwardedOutput)
  let (stopped, now) ← if cleanup then do
    let closer : WriteRequest := ⟨write.target, .closePaste, write.attempt, 0, [27, 91, 50, 48, 49, 126]⟩
    let id := stopped.planning.runner.nextId
    let turn := { served literal (atMs + 1) with replies := [⟨id, .ptyWrite closer, .write (.accepted 6)⟩] }
    let (closed, effects) ← run label stopped [(turn, [])]
    expectExact s!"{label}: cleanup writes only the exact closer" (requestedWrites effects) [(id, closer)]
    pure (closed, atMs + 2)
  else pure (stopped, atMs + 1)
  let recorded ← recordStop s!"{label}: durable stop cause" stopped entry (served literal now) cause
  checkReceiptStage s!"{label}: stop retains the partial-write stage" recorded literal (now + 1) .partialWrite

private def checkProfileWaitsForDrain : IO Unit := do
  let (written, literal, entry, write) ← profilePrefix "echo test259" false 1
  let delayed : Turn := { now := 4748, owner := literal.owner, wallStamp := literal.wallStamp, paneLocked := true }
  let (waiting, effects) ← run "a pending drain leaves the profile prefix pinned" written [(delayed, [])]
  expectExact "pending drain emits neither suffix nor bookkeeping" effects []
  let retained ← fixtureItem waiting.planning.runner.input.entries 0
  expectExact "pending drain retains the exact pinned prefix and original deadline"
    (retained.literal.map (fun active => (active.literal.bytes, active.offset)), retained.deadline)
    (some (write.bytes, 1), entry.deadline)
  let suffix := { write with offset := 1, bytes := "cho test259".toUTF8.data.toList }
  let id := waiting.planning.runner.nextId
  let retry := { served literal 4749 with replies := [⟨id, .ptyWrite suffix, .write .noIO⟩] }
  let (retried, effects) ← run "fresh drain before the original cutoff resumes the suffix" waiting [(retry, [])]
  expectExact "resumed profile issues the exact remaining suffix" (requestedWrites effects) [(id, suffix)]
  let (stopped, effects) ← run "the original profile cutoff still applies after waiting" retried
    [(served literal 4750, [])]
  expectExact "waiting does not allow a suffix at cutoff" effects []
  let _ ← recordStop "the original cutoff records the complete-prefix cause" stopped entry
    (served literal 4751) .deadlineExpired

private def checkLostBracketedPasteBeforeFirstWrite : IO Unit := do
  let body := String.ofList (List.replicate 1025 'a')
  let (reserved, template, _) ← profileReservation body true
  let state := reserved.planning.runner
  let entry ← fixtureItem state.input.entries 0
  expectExact "oversized input has an immediate in-progress receipt under bracketed paste"
    ((Terminal.snapshot state.terminal).bracketedPaste, entry.current.row, state.input.fifo)
    (true, .inProgress, [])
  let write : WriteRequest := ⟨.ordinary entry.key entry.identity.inputId, .literal, 0, 0,
    ("\x1b[200~" ++ body ++ "\x1b[201~").toUTF8.data.toList⟩
  let stillEnabled := { served template 1 with
    replies := [⟨state.nextId, .ptyWrite write, .write .noIO⟩] }
  let (_, effects) ← run "the same oversized input can be written with bracketed paste" reserved [(stillEnabled, [])]
  expectExact "enabled bracketed paste permits exactly the framed payload" (requestedWrites effects) [(state.nextId, write)]
  let modeReset := "\x1b[?2004l".toUTF8.data.toList
  let (stopped, effects) ← run "plaintext limit after losing bracketed-paste mode" reserved
    [(served template 1 [modeReset], [])]
  expectExact "mode loss emits only the child terminal sequence" effects [.forwardedOutput modeReset]
  let current := stopped.planning.runner
  expectExact "mode loss leaves native bytes untouched" current.writes []
  let ready := Request.receipt (.record entry.identity .ready {})
  let record := { served template 2 with replies := [⟨current.nextId, ready, .storage .committed⟩] }
  let (recorded, effects) ← run "record the original reservation as ready and unwritten" stopped [(record, [])]
  expectExact "plaintext rejection records ready without selected method or deferral"
    effects [.request current.nextId ready, .inputResult entry.key .ready (some "plain_limit_exceeded") {}]
  let final := recorded.planning.runner
  expectExact "plaintext rejection preserves a ready receipt without entering the FIFO"
    (final.input.receipts, final.input.fifo, final.writes)
    ([⟨entry.key, entry.identity, .ready, {}⟩], [], [])
  checkReceiptStage "plaintext rejection preserves the original zero-byte stage" recorded template 3 .zeroBytes

#eval checkOrdinaryInteractionGate
#eval checkNotificationInteractionGate
#eval checkProfileInteraction
#eval checkPostSubmitInteraction
#eval checkReadySuspension true
#eval checkReadySuspension false
#eval checkProfileInterruption "complete ASCII prefix at cutoff" "echo test259" false 1 (some 4750) [] false .deadlineExpired
#eval checkProfileInterruption "split UTF-8 scalar at cutoff" "écho test259" false 1 (some 4750) [] false .shortWrite
#eval checkProfileInterruption "split paste opener at cutoff" "echo test259" true 1 (some 4750) [] false .shortWrite
#eval checkProfileInterruption "complete paste opener at cutoff" "echo test259" true 8 (some 4750) [] true .deadlineExpired
#eval checkProfileInterruption "approval during bracketed suffix" "echo test259" true 8 none [approvalScreen true] true .interactionCandidate
#eval checkProfileInterruption "unreadable plain suffix" "echo test259" false 1 none [[27, 91, 50, 74]] false .composerUnreadable
#eval checkProfileInterruption "unreadable bracketed suffix" "echo test259" true 8 none [[27, 91, 50, 74]] true .composerUnreadable
#eval checkProfileWaitsForDrain
#eval checkLostBracketedPasteBeforeFirstWrite
