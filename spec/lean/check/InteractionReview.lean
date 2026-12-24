import Spec.Runner.Checked
import Spec.Runner.Deferred
import Spec.Runner.Submission

open Runner

private def expect [DecidableEq α] [Repr α] (label : String) (actual expected : α) : IO Unit := do
  unless actual = expected do
    throw <| IO.userError s!"{label}: expected {repr expected}, got {repr actual}"

private def run (label : String) (start : Checked.State) (turns : List Checked.Turn) :
    IO (Checked.State × List Effect) :=
  match Checked.run start turns with
  | .ok (final, effects, _) => pure (final, effects)
  | .error cause => throw <| IO.userError s!"{label}: {cause}"

private def item (items : List α) (index : Nat) : IO α :=
  match items[index]? with
  | some value => pure value
  | none => throw <| IO.userError s!"missing fixture item {index}"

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
  expect label effects [.request current.nextId request,
    .inputResult entry.key .uncertain (some (Events.StopCause.text cause)) metadata]
  expect s!"{label}: durable receipt" recorded.planning.runner.input.receipts
    [⟨entry.key, entry.identity, .uncertain, metadata⟩]
  return recorded

private def checkReceiptStage (label : String) (start : Checked.State) (template : Turn) (now : Nat)
    (stage : Events.Stage) : IO Unit := do
  let state := start.planning.runner
  let receipt ← item state.input.receipts 0
  let read := Request.receipt (.read receipt.identity 1000)
  let query := { served template now with
    receiptControl := some (.query receipt.key receipt.identity (now + 1000))
    replies := [⟨state.nextId, read, .receipt (some (receipt.identity, receipt.row)) receipt.metadata⟩] }
  let (_, report) ← run label start [(query, [])]
  expect label report
    [.request state.nextId read, .receiptControlResult receipt.key (.present receipt stage
      (state.input.entries.head?.bind (·.outputSequence)))]

private def checkFallbackLiteralCutoff : IO Unit := do
  let fixture := DeferredWitness.fallbackExec
  let initial := Checked.start DeferredWitness.initial []
  let (staged, effects) ← run "fallback through Escape" initial (rawTurns (fixture.turns.take 4))
  expect "fallback setup sends only Escape" ((requestedWrites effects).map (·.2.bytes)) [[27]]
  let entry ← item staged.planning.runner.input.entries 0
  expect "fallback deadline" entry.deadline 5001
  let literalTurn ← item fixture.turns 4
  let literalReply ← item literalTurn.replies 0
  let (_, allowed) ← run "fallback literal just before cutoff" staged
    [({ served literalTurn 4750 with replies := [literalReply] }, [])]
  let .ptyWrite write := literalReply.request
    | throw <| IO.userError "fallback fixture requires a literal write"
  expect "fallback writes the exact literal before cutoff" (requestedWrites allowed) [(literalReply.id, write)]
  expect "fallback literal bytes" write.bytes "! true".toUTF8.data.toList
  let (stopped, denied) ← run "fallback cutoff at 4751 ms" staged [(served literalTurn 4751, [])]
  expect "fallback sends no literal at the cutoff" (requestedWrites denied) []
  let final ← recordStop "fallback durable deadline stop" stopped entry (served literalTurn 4752) .deadlineExpired
  checkReceiptStage "fallback retains the Escape-only event stage" final literalTurn 4753 .partialWrite

private def approvalScreen (bracketed : Bool) (draft : String := "") : List UInt8 :=
  let border := String.ofList (List.replicate 120 '─')
  ("\x1b[?1049h" ++ (if bracketed then "\x1b[?2004h" else "") ++
    "\x1b[2J\x1b[20;1H  Would you like to run the following command?\r\n" ++
    "  Environment: local\r\n  Reason: fixture\r\n  $ echo fixture\r\n\r\n\r\n" ++
    "› 1. Yes, proceed (y)\r\n  3. No, and tell Codex what to do differently (esc)\r\n" ++
    "  Press enter to confirm or esc to cancel" ++
    s!"\x1b[36;1H{border}\r\n\x1b[1m›\x1b[0m {draft}\r\n{border}\r\n  GPT-6\x1b[26;1H").toUTF8.data.toList

private def checkProfileInteraction : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let initial := Checked.start fixture.start []
  let (written, effects) ← run "profile literal before interaction" initial (rawTurns (fixture.turns.take 2))
  expect "profile wrote the exact literal" ((requestedWrites effects).map (·.2.bytes))
    ["echo test259".toUTF8.data.toList]
  let entry ← item written.planning.runner.input.entries 0
  let early ← item fixture.turns 2
  let submit ← item fixture.turns 3
  let (_, unblocked) ← run "clear profile can still submit" written (rawTurns [early, submit])
  expect "clear profile sends exactly Enter" ((requestedWrites unblocked).map (·.2.bytes)) [[13]]
  let literal ← item fixture.turns 1
  let now := literal.now + 1
  let (interrupted, denied) ← run "interaction interrupts the written profile" written
    [(served literal now [approvalScreen false], [])]
  expect "interaction sends no profile suffix or Enter" (requestedWrites denied) []
  let _ ← recordStop "profile durable interaction stop" interrupted entry (served literal (now + 1))
    .interactionCandidate

private def checkInterruptedProfilePaste : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let initial := Checked.start fixture.start []
  let proposal ← item fixture.turns 0
  let proposal := { served proposal 0 (proposal.ptyReads ++ ["\x1b[?2004h".toUTF8.data.toList]) with
    submissions := proposal.submissions
    replies := proposal.replies }
  let literal ← item fixture.turns 1
  let original ← item literal.replies 0
  let .ptyWrite unframed := original.request
    | throw <| IO.userError "profile fixture requires a first literal write"
  let write := { unframed with bytes := "\x1b[200~echo test259\x1b[201~".toUTF8.data.toList }
  let prefixWrite := { served literal literal.now with
    replies := [⟨original.id, .ptyWrite write, .write (.accepted 8)⟩] }
  let (written, effects) ← run "profile paste through opener and two payload bytes" initial
    (rawTurns [proposal, prefixWrite])
  expect "profile requests the pinned bracketed frame" (requestedWrites effects) [(original.id, write)]
  let state := written.planning.runner
  let observed ← item state.writes 0
  expect "profile received an exact positive prefix" observed.result (.accepted 8)
  let entry ← item state.input.entries 0
  let now := literal.now + 1
  let (interrupted, effects) ← run "approval preempts the remaining profile literal" written
    [(served literal now [approvalScreen true], [])]
  expect "approval emits no suffix or submit" (requestedWrites effects) []
  let closer : WriteRequest := ⟨write.target, .closePaste, write.attempt, 0, [27, 91, 50, 48, 49, 126]⟩
  let closeId := interrupted.planning.runner.nextId
  let cleanup := { served literal (now + 1) with
    replies := [⟨closeId, .ptyWrite closer, .write (.accepted 6)⟩] }
  let (closed, effects) ← run "approval allows the required paste closer" interrupted [(cleanup, [])]
  expect "cleanup writes exactly the bracketed-paste closer" (requestedWrites effects) [(closeId, closer)]
  let _ ← recordStop "paste cleanup preserves the original interaction reason" closed entry
    (served literal (now + 2)) .interactionCandidate

private def checkPostSubmitInteraction : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let (submitted, effects) ← run "verified profile through Enter" (Checked.start fixture.start [])
    (rawTurns (fixture.turns.take 4))
  expect "verified submit sends one Enter" (VerifiedSubmit.enterCount effects) 1
  let state := submitted.planning.runner
  let entry ← item state.input.entries 0
  let some verification := entry.verification
    | throw <| IO.userError "submitted fixture lacks the verification window"
  let template ← item fixture.turns 4
  let now := state.clock
  let accepted := Request.receipt (.record entry.identity .accepted entry.metadata)
  let confirm := fun (turn : Turn) =>
    { turn with replies := [⟨state.nextId, accepted, .storage .committed⟩] }
  let clearedApproval := approvalScreen false
  let (measured, measuredEffects) ← run "new measured interaction can corroborate submission" submitted
    (rawTurns [served template (now + 20) [clearedApproval],
      confirm (served template (now + 120) [clearedApproval])])
  expect "verified new approval confirms only after its candidate settles"
    measuredEffects [.forwardedOutput clearedApproval, .forwardedOutput clearedApproval,
      .request state.nextId accepted, .inputResult entry.key .accepted none entry.metadata]
  expect "new measured approval durably settles the submitted receipt"
    (measured.planning.runner.input.receipts.map (·.row)) [.accepted]

  let approvalWithDraft := approvalScreen false "echo test259"
  let bare := template.ptyReads
  let (held, heldEffects) ← run "retained approval blocks bare corroboration after Enter" submitted
    (rawTurns [served template (now + 20) [approvalWithDraft], served template (now + 120) [approvalWithDraft],
      served template (now + 121) bare, served template (now + 171)])
  expect "blocked verification only forwards child output" heldEffects
    (([approvalWithDraft, approvalWithDraft] ++ bare).map Effect.forwardedOutput)
  expect "blocked verification keeps the receipt in progress" (held.planning.runner.input.receipts.map (·.row))
    [.inProgress]
  expect "bare samples cannot clear the retained episode early"
    held.planning.runner.interactionEpisodes.clearSince (some (now + 121))
  let (confirmed, effects) ← run "corroborate only after the retained approval closes" held
    (rawTurns [served template (now + 371), served template (now + 420),
      confirm (served template (now + 421))])
  expect "post-close bare samples need a fresh 50 ms window" effects
    [.request state.nextId accepted, .inputResult entry.key .accepted none entry.metadata]
  expect "post-close verification durably settles the submitted receipt"
    (confirmed.planning.runner.input.receipts.map (·.row)) [.accepted]
  let (expired, effects) ← run "retained approval does not extend the original cutoff" held
    [(served template verification.cutoff [approvalWithDraft], [])]
  expect "expiry sends no second Enter" (requestedWrites effects) []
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
  expect "a cleared editor still retains the approval"
    (episode.active.map fun active => (active.sequence, active.liveRule, active.visible))
    (some (1, "codex-exec-approval", false))
  expect "approval clear time" episode.clearSince (some 101)
  return cleared

private def checkOrdinaryInteractionGate : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← item fixture.turns 0
  let reply ← item proposal.replies 0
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
  expect "retained approval queues the ordinary prompt" held.planning.runner.input.receipts
    [⟨⟨fixture.scenario.owner.database, identity.run, identity.key⟩,
      { identity with createdAt := 350 }, .ready, deferred⟩]
  expect "retained approval emits no ordinary write" (requestedWrites effects) []
  let immediate := Request.receipt (.insert { identity with createdAt := 351 } .immediate profile)
  let openTurn := { served proposal 351 with
    submissions := proposal.submissions
    replies := [⟨reply.id, immediate, .storage .committed⟩] }
  let (admitted, _) ← run "ordinary intake after verified close" retained
    [(openTurn, [])]
  expect "verified close releases the retained approval" admitted.planning.runner.interactionEpisodes.active.isNone true
  let literal ← item fixture.turns 1
  let (written, effects) ← run "ordinary write after verified close" admitted
    [({ served proposal 352 with replies := literal.replies }, [])]
  expect "ordinary admission writes the pinned prompt after close" ((requestedWrites effects).map (·.2.bytes))
    ["echo test259".toUTF8.data.toList]
  expect "ordinary write remains bound to the admitted receipt" (written.planning.runner.input.receipts.map (·.row))
    [.inProgress]

private def notificationReceipt (state : State) (turn : Turn) (binding : WriteBoundary.Binding)
    (id : RequestId) (write : WriteRequest) : IO WriteBoundary.Receipt := do
  let [issue] := WriteBoundary.issued state turn
    | throw <| IO.userError "expected one admissible notification write after verified close"
  expect "notification boundary has the expected literal" (issue.id, issue.write) (id, write)
  let some drain := issue.state.drainProof
    | throw <| IO.userError "notification issuance lacks a drain proof"
  let activity : WriteBoundary.Activity := ⟨issue.state.outer.editorGeneration, drain.humanGeneration,
    drain.pointerGeneration, issue.state.outer.submitGeneration, drain.resizeSeq⟩
  let anchor : WriteBoundary.Anchor := ⟨binding, activity, true, 0, turn.now + 200⟩
  let owner := state.scenario.owner
  let transaction : WriteBoundary.Transaction := ⟨.immediate, 0, turn.now, owner.database, .verified owner,
    binding, issue.state.queued, false, false⟩
  let readiness : WriteBoundary.Readiness := ⟨drain.instanceId, drain.turn, turn.now, turn.now, turn.now,
    .wouldBlock, .wouldBlock⟩
  return ⟨id, write, anchor, ⟨some transaction, activity, 0, readiness, false, false⟩⟩

private def checkNotificationInteractionGate : IO Unit := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← item fixture.turns 0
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
  let early := { served proposal 350 with inserts := [row] }
  let (held, effects) ← run "notification at 249 ms of clear time" retained [(early, [])]
  expect "retained approval permits insertion but leaves the queue unreserved" held.planning.runner.queued [row]
  expect "retained approval emits no reservation or PTY request" effects []
  let reserve : Request := .reserve owner ⟨row.recipient, row.id, 1, 0, proposal.wallStamp⟩
  let write : WriteRequest := ⟨.message ⟨⟨owner.database, row.recipient⟩, row.id, 1⟩, .literal, 1, 0,
    "\x1b[200~[cafleet #1 from #3] resume your work if something was running | body: hi\x1b[201~".toUTF8.data.toList⟩
  let id : RequestId := ⟨1, 1⟩
  let opened := { served proposal 351 with
    inserts := [row]
    replies := [⟨⟨1, 0⟩, reserve, .storage .committed⟩, ⟨id, .ptyWrite write, .outstanding⟩] }
  let receipt ← notificationReceipt retained.planning.runner opened binding id write
  let (_, effects) ← run "notification after 250 ms of verified clear time" retained [(opened, [receipt])]
  expect "verified close permits the exact reservation and literal" effects
    [.request ⟨1, 0⟩ reserve, .request id (.ptyWrite write)]

private def checkReadySuspension (interaction : Bool) : IO Unit := do
  let fixture := DeferredWitness.atDeadline
  let initial := Checked.start DeferredWitness.initial []
  let (timed, _) ← run "queue the head and start its retry budget without a drain" initial
    (rawTurns (fixture.turns.take 3))
  let before := timed.planning.runner
  let head ← item before.input.entries 0
  expect "the original ready head has a five-second budget"
    (head.deferredAttemptStarted, head.deadline) (true, 5002)
  expect "the original head still owns the queued payload"
    (head.current.row, head.payload.literal, match head.current.live with | .queued => true | _ => false)
    (.ready, "alpha", true)
  let verified := VerifiedSubmit.scenarioCase .prompt .accepted
  let clear ← item verified.turns 0
  let draft ← item verified.turns 3
  let obstruction := if interaction then [approvalScreen false] else draft.ptyReads
  let blocked := { served clear 3 obstruction with resize := some (40, 120), owner := .verified before.scenario.owner }
  let heldTurn := fun now => served blocked now
  let label := if interaction then "measured interaction" else "busy composer"
  let (held, emitted) ← run s!"{label} holds the timed ready head through its old deadline" timed
    (rawTurns [blocked, heldTurn 103, heldTurn 5003])
  let after := held.planning.runner
  let retained ← item after.input.entries 0
  let inputEffects := fun (effects : List Effect) => effects.filter fun
    | .housekeeping _ | .forwardedOutput _ => false
    | _ => true
  expect s!"{label}: no input request, publication or PTY write" (inputEffects emitted) []
  expect s!"{label}: hold preserves both receipts and FIFO order"
    (after.input.receipts, after.input.fifo) (before.input.receipts, before.input.fifo)
  expect s!"{label}: elapsed waiting preserves the exact queued payload and releases the attempt"
    (retained.current.row, retained.payload, retained.deferredAttemptStarted,
      match retained.current.live with | .queued => true | _ => false)
    (.ready, head.payload, false, true)
  if interaction then
    expect "the approval is still visible after the old deadline"
      (Detector.measuredInteraction after.interactionEpisodes) (some (1, "codex-exec-approval"))
  let cleaned := served blocked 5100 clear.ptyReads
  let readyAt := if interaction then 5350 else 5100
  let resumeTurns := if interaction then [cleaned, heldTurn readyAt] else [cleaned]
  let (ready, effects) ← run s!"{label}: eligibility starts a fresh attempt" held (rawTurns resumeTurns)
  expect "resumed head still sends nothing before durable begin" (inputEffects effects) []
  let entered ← item ready.planning.runner.input.entries 0
  expect "resumed head gets the full five-second budget"
    (entered.identity, entered.deadline, entered.current.row,
      match entered.current.live with | .pending .beginAttempt deadline => some deadline | _ => none)
    (head.identity, readyAt + 5000, .ready, some (readyAt + 5000))
  let beginId := ready.planning.runner.nextId
  let metadata := { head.metadata with method := some .profile }
  let begin := Request.receipt (.deferred head.identity .beginAttempt metadata)
  let beginTurn := { heldTurn (readyAt + 1) with replies := [⟨beginId, begin, .storage .committed⟩] }
  let (begun, effects) ← run "resume the exact queued head in storage" ready [(beginTurn, [])]
  expect "fresh attempt commits only the head's begin" (inputEffects effects) [.request beginId begin]
  expect "begin preserves the follower and keeps the head first" begun.planning.runner.input.fifo before.input.fifo
  expect "begin selects the original receipt" (begun.planning.runner.input.receipts.head?.map (·.identity))
    (some head.identity)

private def profileReservation (body : String) (bracketed : Bool) : IO (Checked.State × Turn × Turn) := do
  let fixture := VerifiedSubmit.scenarioCase .prompt .accepted
  let proposal ← item fixture.turns 0
  let submission ← item proposal.submissions 0
  let response ← item proposal.replies 0
  let .receipt (.insert identity .immediate metadata) := response.request
    | throw <| IO.userError "expected an immediate profile fixture"
  let digest ← match payloadDigest identity.run .prompt body with
    | .ok result => pure result
    | .error cause => throw <| IO.userError cause
  let reads := proposal.ptyReads ++ if bracketed then ["\x1b[?2004h".toUTF8.data.toList] else []
  let propose := { served proposal 0 reads with
    submissions := [{ submission with literal := body }]
    replies := [{ response with request := .receipt (.insert { identity with digest } .immediate metadata) }] }
  let literal ← item fixture.turns 1
  let (reserved, effects) ← run "commit the immediate profile reservation" (Checked.start fixture.start [])
    [(propose, [])]
  expect "immediate reservation precedes the first PTY request" (requestedWrites effects) []
  expect "immediate reservation binds the selected profile and exact literal"
    reserved.planning.runner.input.receipts
    [⟨⟨fixture.scenario.owner.database, identity.run, identity.key⟩, { identity with digest }, .inProgress, metadata⟩]
  return (reserved, proposal, literal)

private def profilePrefix (body : String) (bracketed : Bool) (count : Nat) :
    IO (Checked.State × Turn × InputService.Entry × WriteRequest) := do
  let (reserved, _, literal) ← profileReservation body bracketed
  let reply ← item literal.replies 0
  let .ptyWrite original := reply.request
    | throw <| IO.userError "expected a profile literal fixture"
  let bytes := (if bracketed then "\x1b[200~" ++ body ++ "\x1b[201~" else body).toUTF8.data.toList
  let write := { original with bytes }
  let writeTurn := { served literal literal.now with
    replies := [⟨reply.id, .ptyWrite write, .write (.accepted count)⟩] }
  let (written, effects) ← run "write a positive profile prefix" reserved [(writeTurn, [])]
  expect "profile attempted the exact pinned literal" (requestedWrites effects) [(reply.id, write)]
  let observed ← item written.planning.runner.writes 0
  expect "profile retains the actual positive syscall count" observed.result (.accepted count)
  let entry ← item written.planning.runner.input.entries 0
  expect "profile literal deadline" entry.deadline 5000
  return (written, literal, entry, write)

private def checkProfileCutoff (label body : String) (bracketed : Bool) (count : Nat)
    (cleanup : Bool) (cause : Events.StopCause) : IO Unit := do
  let (written, literal, entry, write) ← profilePrefix body bracketed count
  let (stopped, effects) ← run s!"{label}: literal cutoff at 4750 ms" written [(served literal 4750, [])]
  expect s!"{label}: no literal or submit at cutoff" effects []
  let (stopped, now) ← if cleanup then do
    let closer : WriteRequest := ⟨write.target, .closePaste, write.attempt, 0, [27, 91, 50, 48, 49, 126]⟩
    let id := stopped.planning.runner.nextId
    let turn := { served literal 4751 with replies := [⟨id, .ptyWrite closer, .write (.accepted 6)⟩] }
    let (closed, effects) ← run s!"{label}: close the already opened paste" stopped [(turn, [])]
    expect s!"{label}: cleanup writes only the exact closer" (requestedWrites effects) [(id, closer)]
    pure (closed, 4752)
  else pure (stopped, 4751)
  let recorded ← recordStop s!"{label}: durable cutoff cause" stopped entry (served literal now) cause
  checkReceiptStage s!"{label}: cutoff retains the partial-write stage" recorded literal (now + 1) .partialWrite

private def checkProfileWaitsForDrain : IO Unit := do
  let (written, literal, entry, write) ← profilePrefix "echo test259" false 1
  let delayed : Turn := { now := 4748, owner := literal.owner, wallStamp := literal.wallStamp, paneLocked := true }
  let (waiting, effects) ← run "a pending drain leaves the profile prefix pinned" written [(delayed, [])]
  expect "pending drain emits neither suffix nor bookkeeping" effects []
  let retained ← item waiting.planning.runner.input.entries 0
  expect "pending drain retains the exact pinned prefix and original deadline"
    (retained.literal.map (fun active => (active.literal.bytes, active.offset)), retained.deadline)
    (some (write.bytes, 1), entry.deadline)
  let suffix := { write with offset := 1, bytes := "cho test259".toUTF8.data.toList }
  let id := waiting.planning.runner.nextId
  let retry := { served literal 4749 with replies := [⟨id, .ptyWrite suffix, .write .noIO⟩] }
  let (retried, effects) ← run "fresh drain before the original cutoff resumes the suffix" waiting [(retry, [])]
  expect "resumed profile issues the exact remaining suffix" (requestedWrites effects) [(id, suffix)]
  let (stopped, effects) ← run "the original profile cutoff still applies after waiting" retried
    [(served literal 4750, [])]
  expect "waiting does not allow a suffix at cutoff" effects []
  let _ ← recordStop "the original cutoff records the complete-prefix cause" stopped entry
    (served literal 4751) .deadlineExpired

private def checkLostBracketedPasteBeforeFirstWrite : IO Unit := do
  let body := String.ofList (List.replicate 1025 'a')
  let (reserved, template, _) ← profileReservation body true
  let state := reserved.planning.runner
  let entry ← item state.input.entries 0
  expect "oversized input has an immediate in-progress receipt under bracketed paste"
    ((Terminal.snapshot state.terminal).bracketedPaste, entry.current.row, state.input.fifo)
    (true, .inProgress, [])
  let write : WriteRequest := ⟨.ordinary entry.key entry.identity.inputId, .literal, 0, 0,
    ("\x1b[200~" ++ body ++ "\x1b[201~").toUTF8.data.toList⟩
  let stillEnabled := { served template 1 with
    replies := [⟨state.nextId, .ptyWrite write, .write .noIO⟩] }
  let (_, effects) ← run "the same oversized input can be written with bracketed paste" reserved [(stillEnabled, [])]
  expect "enabled bracketed paste permits exactly the framed payload" (requestedWrites effects) [(state.nextId, write)]
  let modeReset := "\x1b[?2004l".toUTF8.data.toList
  let (stopped, effects) ← run "plaintext limit after losing bracketed-paste mode" reserved
    [(served template 1 [modeReset], [])]
  expect "mode loss emits only the child terminal sequence" effects [.forwardedOutput modeReset]
  let current := stopped.planning.runner
  expect "mode loss leaves native bytes untouched" current.writes []
  let ready := Request.receipt (.record entry.identity .ready {})
  let record := { served template 2 with replies := [⟨current.nextId, ready, .storage .committed⟩] }
  let (recorded, effects) ← run "record the original reservation as ready and unwritten" stopped [(record, [])]
  expect "plaintext rejection records ready without selected method or deferral"
    effects [.request current.nextId ready, .inputResult entry.key .ready (some "plain_limit_exceeded") {}]
  let final := recorded.planning.runner
  expect "plaintext rejection preserves a ready receipt without entering the FIFO"
    (final.input.receipts, final.input.fifo, final.writes)
    ([⟨entry.key, entry.identity, .ready, {}⟩], [], [])
  checkReceiptStage "plaintext rejection preserves the original zero-byte stage" recorded template 3 .zeroBytes

#eval checkOrdinaryInteractionGate
#eval checkNotificationInteractionGate
#eval checkProfileInteraction
#eval checkInterruptedProfilePaste
#eval checkPostSubmitInteraction
#eval checkFallbackLiteralCutoff
#eval checkReadySuspension true
#eval checkReadySuspension false
#eval checkProfileCutoff "complete ASCII prefix" "echo test259" false 1 false .deadlineExpired
#eval checkProfileCutoff "split UTF-8 scalar" "écho test259" false 1 false .shortWrite
#eval checkProfileCutoff "split paste opener" "echo test259" true 1 false .shortWrite
#eval checkProfileCutoff "complete prefix in open paste" "echo test259" true 8 true .deadlineExpired
#eval checkProfileWaitsForDrain
#eval checkLostBracketedPasteBeforeFirstWrite
