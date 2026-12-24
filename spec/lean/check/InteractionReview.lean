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
  let state := final.planning.runner
  let receipt ← item state.input.receipts 0
  let read := Request.receipt (.read receipt.identity 1000)
  let query := { served literalTurn 4753 with
    receiptControl := some (.query receipt.key receipt.identity 5753)
    replies := [⟨state.nextId, read, .receipt (some (receipt.identity, .uncertain)) receipt.metadata⟩] }
  let (_, report) ← run "read the stopped fallback receipt" final [(query, [])]
  expect "fallback retains the Escape-only event stage" report
    [.request state.nextId read, .receiptControlResult receipt.key (.present receipt .partialWrite
      (state.input.entries.head?.bind (·.outputSequence)))]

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
      served template (now + 121) bare, served template (now + 171) bare])
  expect "blocked verification only forwards child output" heldEffects
    (([approvalWithDraft, approvalWithDraft] ++ bare ++ bare).map Effect.forwardedOutput)
  expect "blocked verification keeps the receipt in progress" (held.planning.runner.input.receipts.map (·.row))
    [.inProgress]
  expect "bare samples cannot clear the retained episode early"
    held.planning.runner.interactionEpisodes.clearSince (some (now + 121))
  let (confirmed, effects) ← run "corroborate only after the retained approval closes" held
    (rawTurns [served template (now + 371) bare, served template (now + 420) bare,
      confirm (served template (now + 421) bare)])
  expect "post-close bare samples need a fresh 50 ms window" effects
    ((bare ++ bare ++ bare).map Effect.forwardedOutput ++
      [.request state.nextId accepted, .inputResult entry.key .accepted none entry.metadata])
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

#eval checkOrdinaryInteractionGate
#eval checkNotificationInteractionGate
#eval checkProfileInteraction
#eval checkInterruptedProfilePaste
#eval checkPostSubmitInteraction
#eval checkFallbackLiteralCutoff
