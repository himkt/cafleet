import Spec.Guide

namespace Permission

structure Owner where
  database : String
  run : Nat
  nonce : String
  epoch : Nat
  backend : String
  deriving DecidableEq, Repr

structure Association where
  owner : Owner
  member : Nat
  fleet : Nat
  director : Nat
  interaction : Nat
  episode : Nat
  event : Nat
  message : Nat
  openingRule : String
  deriving DecidableEq, Repr

inductive Key where
  | allow
  | deny
  | choice (id : String)
  deriving DecidableEq, Repr

inductive Kind where
  | request
  | question
  deriving DecidableEq, Repr

inductive Gate where
  | focus (choice : String)
  | continuation (rule : String)
  deriving DecidableEq, Repr

structure Stage where
  bytes : List UInt8
  gate : Option Gate
  deriving DecidableEq, Repr

structure Plan where
  id : String
  backend : String
  rule : String
  key : Key
  choice : String
  persistent : Bool
  stages : List Stage
  deriving DecidableEq, Repr

structure Request where
  kind : Kind
  rule : String
  semantic : String
  choices : List String
  correlation : String
  focus : Option String
  plans : List Plan
  deriving DecidableEq, Repr

structure Continuation where
  rule : String
  continuesRule : String
  continuesChoice : String
  fingerprint : String
  deriving DecidableEq, Repr

inductive Screen where
  | request (request : Request)
  | continuation (continuation : Continuation)
  | cursorTransit
  | absent
  deriving DecidableEq, Repr

structure Observation where
  association : Option Association
  screen : Screen
  blocker : Option String
  generation : Nat
  human : Nat
  pointer : Nat
  gap : Nat
  instanceId : Nat
  turn : Nat
  outputSeq : Nat
  deriving DecidableEq, Repr

structure Drain where
  instanceId : Nat
  turn : Nat
  human : Nat
  pointer : Nat
  outputSeq : Nat
  complete : Bool
  quiescent : Bool
  healthy : Bool
  deriving DecidableEq, Repr

structure Response where
  owner : Owner
  director : Nat
  interaction : Nat
  event : Nat
  token : String
  key : Key
  deriving DecidableEq, Repr

structure Issued where
  token : String
  request : Request
  bound : Observation
  deriving DecidableEq

structure WriteRequest where
  association : Association
  occurrence : Nat
  index : Nat
  bytes : List UInt8
  outputSeq : Nat
  deriving DecidableEq, Repr

inductive Result where
  | retryZero
  | noIO (cause : String)
  | failedZero (cause : String)
  | positive (count : Nat)
  | unknownWrite
  deriving DecidableEq, Repr

inductive Status where
  | accepted
  | held
  | rejected
  | uncertain
  deriving DecidableEq, Repr

inductive Progress where
  | zeroBytes
  | «partial»
  | submitted
  | unknown
  deriving DecidableEq, Repr

structure Inspection where
  keys : List Key
  rule : Option String
  token : Option String
  reason : Option String
  deriving DecidableEq, Repr

inductive Effect where
  | inspection (answer : Inspection)
  | write (request : WriteRequest)
  | recorded (request : WriteRequest) (result : Result)
  | reply (status : Status) (stage : Progress) (outputSeq : Option Nat) (reason : Option String)
  | diagnostic (cause : String)
  | error (cause : String)
  deriving DecidableEq, Repr

structure Attempt where
  issued : Issued
  plan : Plan
  deadline : Nat
  index : Nat := 0
  written : Nat := 0
  binding : Observation
  lastWrite : Option WriteRequest := none
  pending : Option WriteRequest := none
  deriving DecidableEq

structure State where
  association : Association
  issued : Option Issued := none
  usedTokens : List String := []
  attempt : Option Attempt := none
  consumed : Bool := false
  nextOccurrence : Nat := 0
  lastDrain : Option (Nat × Nat) := none
  deriving DecidableEq

def initial (association : Association) : State := { association }

inductive Action where
  | observe (live : Observation)
  | inspect (live : Observation) (drain : Drain) (now deadline : Nat) (randomToken : Option String)
  | respond (request : Response) (live : Observation) (now deadline : Nat)
  | service (live : Observation) (drain : Drain) (now : Nat)
  | complete (request : WriteRequest) (result : Result)
  deriving DecidableEq, Repr

def tokenValid (token : String) : Bool :=
  let bytes := token.toUTF8
  bytes.size == 64 && bytes.data.all fun byte =>
    (48 ≤ byte && byte ≤ 57) || (97 ≤ byte && byte ≤ 102)

private def choiceValid (id : String) : Bool :=
  id.utf8ByteSize ≤ 64 && (id.splitOn "-").all fun word =>
    !word.isEmpty && word.toUTF8.data.all fun byte =>
      (48 ≤ byte && byte ≤ 57) || (97 ≤ byte && byte ≤ 122)

private def matchingKind (kind : Kind) : Key → Bool
  | .allow | .deny => kind == .request
  | .choice _ => kind == .question

def openingMatches (opening live : String) : Bool :=
  opening == live ||
    (opening == "opencode-shell-permission" && live == "opencode-shell-permission-compact") ||
    (opening == "opencode-shell-permission-compact" && live == "opencode-shell-permission")

private def planUsable (association : Association) (request : Request) (plan : Plan) : Bool :=
  matchingKind request.kind plan.key &&
  (match plan.key with
   | .allow | .deny => !plan.persistent
   | .choice choice => choice == plan.choice && choiceValid choice) &&
  plan.backend == association.owner.backend && plan.rule == request.rule &&
  openingMatches association.openingRule request.rule &&
  request.choices.contains plan.choice && !plan.stages.isEmpty &&
  plan.stages.all (fun stage => !stage.bytes.isEmpty)

private def availablePlans (association : Association) (request : Request) : List Plan :=
  request.plans.filter (planUsable association request)

private def stableActivity (previous current : Observation) : Bool :=
  previous.association == current.association && previous.human == current.human &&
  previous.pointer == current.pointer && previous.gap == current.gap

private def transientBlocker : String → Bool
  | "observation transitions pending" | "terminal input interrupted" |
    "terminal output still arriving" | "terminal reply pending" => true
  | _ => false

private def retainIssued (issued : Issued) (live : Observation) : Bool :=
  stableActivity issued.bound live && issued.bound.generation == live.generation &&
  match live.screen with
  | .cursorTransit =>
      live.blocker.isNone || live.blocker.any (fun reason => transientBlocker reason ||
        reason == "permission request is not visible" ||
        reason == "permission request is not the current interaction")
  | .request request =>
      (live.blocker.isNone || live.blocker.any transientBlocker) && request == issued.request
  | _ => false

def observe (state : State) (live : Observation) : State :=
  { state with issued := state.issued.filter (fun issued => retainIssued issued live) }

def drainMatches (live : Observation) (drain : Drain) : Bool :=
  drain.instanceId == live.instanceId && drain.turn == live.turn &&
  drain.human == live.human && drain.pointer == live.pointer &&
  drain.outputSeq == live.outputSeq && drain.complete && drain.quiescent && drain.healthy

private def unavailable (state : State) (reason : String) : State × List Effect :=
  (state, [.inspection ⟨[], none, none, some reason⟩])

def inspect (state : State) (live : Observation) (drain : Drain) (now deadline : Nat)
    (randomToken : Option String) : State × List Effect := Id.run do
  let state := observe state live
  if deadline ≤ now then return (state, [.error "deadline expired"])
  if live.association != some state.association then
    return (state, [.error "permission inspection durable episode changed"])
  if let some reason := live.blocker then return unavailable state reason
  if !drainMatches live drain then return unavailable state "current inspection observation unavailable"
  let .request request := live.screen
    | return unavailable state "current executable permission request unavailable"
  let first :: rest := availablePlans state.association request
    | return unavailable state (if request.kind == .question then "question has no tested answer"
        else "current executable permission request unavailable")
  let keys := match request.kind with
    | .request => ([.allow, .deny] : List Key).filter (fun key =>
        (first :: rest).any (fun plan => plan.key == key))
    | .question => (first :: rest).map Plan.key
  let rule := if rest.all (fun plan => plan.id == first.id) then some first.id else none
  let token := state.issued.map Issued.token |>.or
    (randomToken.filter fun token => !state.usedTokens.contains token)
  let some token := token.filter tokenValid
    | return (state, [.error "permission request token generation failed"])
  let issued := { token, request, bound := live }
  let usedTokens := if state.issued.isSome then state.usedTokens else token :: state.usedTokens
  return ({ state with issued := some issued, usedTokens }, [.inspection ⟨keys, rule, some token, none⟩])

private def blocked (reason : String) : Effect :=
  .error s!"permission request is blocked: {reason}"

def fixedResponse (state : State) (request : Response) : Bool :=
  request.owner.database == state.association.owner.database &&
  request.owner.run == state.association.owner.run &&
  request.owner.nonce == state.association.owner.nonce &&
  request.owner.backend == state.association.owner.backend &&
  request.director == state.association.director &&
  request.interaction > 0 && request.event > 0 && request.director > 0 &&
  request.owner.epoch > 0 && request.owner.run > 0 && tokenValid request.token &&
  match request.key with
  | .allow | .deny => true
  | .choice choice => choiceValid choice

private def rejected (live : Observation) (reason : String) : Effect :=
  .reply .rejected .zeroBytes (some live.outputSeq) (some reason)

def respond (state : State) (response : Response) (live : Observation)
    (now deadline : Nat) : State × List Effect := Id.run do
  let state := observe state live
  if deadline ≤ now then return (state, [.error "deadline expired"])
  if !fixedResponse state response then
    return (state, [.error "permission response fixed identity mismatch"])
  if state.consumed && response.interaction == state.association.interaction then
    return (state, [rejected live "an answer was already sent for this episode"])
  if response.owner != state.association.owner then
    return (state, [.error "permission owner epoch changed"])
  if let some reason := live.blocker then return (state, [blocked reason])
  let some issued := state.issued | return (state, [.error "current permission token unavailable"])
  if response.token != issued.token || response.interaction != state.association.interaction ||
      response.event != state.association.event then
    return (state, [.error "permission response token identity changed"])
  if live.screen != .request issued.request then
    return (state, [.error "current permission request unavailable"])
  if !matchingKind issued.request.kind response.key then
    let reason := match response.key with
      | .choice _ => "choice answers apply only to question interactions"
      | _ => "decision answers apply only to permission requests"
    return (state, [rejected live reason])
  let some plan := (availablePlans state.association issued.request).find? (·.key == response.key)
    | return (state, [match response.key with
      | .choice id => rejected live s!"choice {id} has no tested answer for this question"
      | _ => .error "selected permission decision is unsupported"])
  if live.association != some state.association then
    return (state, [.error "permission response current association changed"])
  if state.attempt.isSome then
    return (state, [.reply .held .zeroBytes (some live.outputSeq)
      (some "another programmatic input is pending")])
  if state.consumed then
    return (state, [.error "permission response token identity changed"])
  return ({ state with attempt := some { issued, plan, deadline, binding := live } }, [])

private inductive GateDecision where
  | ready
  | waiting
  | failed (cause : String)

private def sameRequestBeforeFocus (old new : Request) : Bool :=
  { old with focus := new.focus } == new

private def gateDecision (attempt : Attempt) (stage : Stage) (live : Observation)
    (now : Nat) : GateDecision := Id.run do
  let bound := attempt.binding
  let waitForGate := if attempt.index = 0 then GateDecision.failed "the first stage's gate does not hold"
    else if now + 100 < attempt.deadline then GateDecision.waiting
    else .failed "the next stage's gate did not hold before the response deadline"
  let unchanged := bound.generation == live.generation && bound.screen == live.screen
  if unchanged then
    return match stage.gate, live.screen with
      | none, _ => .ready
      | some (.focus choice), .request request =>
          if request.focus == some choice then .ready else waitForGate
      | some (.continuation rule), .continuation continuation =>
          if rule == continuation.rule then .ready else waitForGate
      | _, _ => waitForGate
  let some previous := attempt.lastWrite
    | return .failed "permission request token or current plan binding changed"
  if live.screen == .cursorTransit && live.generation == bound.generation && stage.gate.isSome then
    return waitForGate
  if live.generation != bound.generation + 1 then
    return .failed "the permission request changed more than once between answer stages"
  if live.outputSeq ≤ previous.outputSeq then
    return .failed "permission change lacks fresh output"
  match stage.gate, live.screen, bound.screen with
  | some (.focus choice), .request new, .request old =>
      return if sameRequestBeforeFocus old new && new.focus == some choice then .ready
        else .failed "the request changed other than to the next stage's focus"
  | some (.continuation rule), .continuation continuation, .request request =>
      return if continuation.rule == rule && continuation.continuesRule == request.rule &&
          continuation.continuesChoice == attempt.plan.choice then .ready
        else .failed "a different continuation screen appeared"
  | some (.focus _), .continuation _, _ =>
      return .failed "an unexpected continuation screen appeared between answer stages"
  | some (.continuation _), _, _ =>
      return .failed "the request changed instead of opening its continuation"
  | _, _, _ => return .failed "permission request token or current plan binding changed"

private def stop (state : State) (attempt : Attempt) (outputSeq : Option Nat)
    (cause : String) (reason := "write_failed") (unknown := false) : State × List Effect :=
  let state := { state with attempt := none }
  if attempt.written > 0 || unknown then
    let progress := if attempt.written > 0 then Progress.«partial» else .unknown
    (state, [.diagnostic cause, .reply .uncertain progress outputSeq (some reason)])
  else (state, [.error cause])

def service (state : State) (live : Observation) (drain : Drain) (now : Nat) :
    State × List Effect := Id.run do
  let state := observe state live
  let some attempt := state.attempt | return (state, [])
  if attempt.pending.isSome then return (state, [])
  let finish := fun cause => stop state attempt (some live.outputSeq) cause
  if live.human != attempt.binding.human || live.pointer != attempt.binding.pointer ||
      live.blocker == some "manual input accounting failed" then
    return stop state attempt (some live.outputSeq) "input changed between answer stages" "manual_input"
  if attempt.deadline ≤ now then return finish "deadline expired"
  if live.association != some state.association || live.gap != attempt.binding.gap then
    return finish "the permission episode changed between answer stages"
  if let some reason := live.blocker then
    if transientBlocker reason then return (state, [])
    if live.screen != .cursorTransit then return finish s!"permission request is blocked: {reason}"
  let some stage := attempt.plan.stages[attempt.index]?
    | return finish "permission stage target changed"
  match gateDecision attempt stage live now with
  | .failed cause => return finish cause
  | .waiting => return (state, [])
  | .ready =>
      if !drainMatches live drain || state.lastDrain == some (drain.instanceId, drain.turn) then
        return (state, [])
      if attempt.lastWrite.isNone && state.issued.map Issued.token != some attempt.issued.token then
        return finish "permission request token or current plan binding changed"
      let request := {
        association := state.association
        occurrence := state.nextOccurrence
        index := attempt.index
        bytes := stage.bytes
        outputSeq := live.outputSeq }
      let state := {
        state with
        nextOccurrence := state.nextOccurrence + 1
        lastDrain := some (drain.instanceId, drain.turn)
        attempt := some { attempt with binding := live, pending := some request } }
      return (state, [.write request])

private def complete (state : State) (request : WriteRequest) (result : Result) :
    State × List Effect := Id.run do
  let some attempt := state.attempt | return (state, [.error "permission reservation absent"])
  if attempt.pending != some request then
    return (state, [.error "permission syscall request mismatch"])
  let released := { attempt with pending := none }
  let state := { state with attempt := some released }
  let (next, effects) := match result with
    | .retryZero => (state, [])
    | .noIO cause | .failedZero cause =>
        stop state released (some request.outputSeq) cause
    | .unknownWrite =>
        stop state released (some request.outputSeq) "permission write outcome unavailable"
          "write_failed" true
    | .positive count =>
        if count = 0 || request.bytes.length < count then
          stop state released (some request.outputSeq) "invalid permission write byte count"
            "write_failed" true
        else
          let advanced := { released with written := attempt.written + count }
          if count < request.bytes.length then
            stop state advanced (some request.outputSeq) "short permission stage write" "short_write"
          else if attempt.index + 1 == attempt.plan.stages.length then
            ({ state with attempt := none }, [.reply .accepted .submitted (some request.outputSeq) none])
          else
            ({ state with attempt := some { advanced with
                index := attempt.index + 1, lastWrite := some request } }, [])
  return (next, .recorded request result :: effects)

def Effect.potentialWrite : Effect → Bool
  | .recorded _ (.positive _) | .recorded _ .unknownWrite => true
  | _ => false

def Effect.acceptedBytes : Effect → List UInt8
  | .recorded request (.positive count) =>
      if count ≤ request.bytes.length then request.bytes.take count else []
  | _ => []

private def reduce (state : State) : Action → State × List Effect
  | .observe live => (observe state live, [])
  | .inspect live drain now deadline token => inspect state live drain now deadline token
  | .respond response live now deadline => respond state response live now deadline
  | .service live drain now => service state live drain now
  | .complete request result => complete state request result

def step (state : State) (action : Action) : State × List Effect :=
  let (next, effects) := reduce state action
  ({ next with consumed := state.consumed || effects.any Effect.potentialWrite }, effects)

private theorem stepConsumed (source : State) (action : Action) :
    (step source action).1.consumed = (source.consumed || (step source action).2.any Effect.potentialWrite) := by
  unfold step
  cases reduce source action
  rfl

def episodeAttempts (consumed : Bool) (effects : List Effect) : Nat :=
  if !consumed && effects.any Effect.potentialWrite then 1 else 0

inductive Trace : State → List Action → List (List Effect) → State → Prop
  | nil (state : State) : Trace state [] [] state
  | cons (action : Action) (rest : Trace (step source action).1 actions effects target) :
      Trace source (action :: actions) ((step source action).2 :: effects) target

def attemptCount (consumed : Bool) : List (List Effect) → Nat
  | [] => 0
  | effects :: rest =>
      episodeAttempts consumed effects +
        attemptCount (consumed || effects.any Effect.potentialWrite) rest

private theorem consumed_trace (trace : Trace source actions effects target) (used : source.consumed) :
    target.consumed ∧ attemptCount source.consumed effects = 0 := by
  induction trace with
  | nil => exact ⟨used, rfl⟩
  | @cons source _ _ _ action _ ih =>
      have nextUsed : (step source action).1.consumed = true := by simp [stepConsumed, used]
      have remaining := ih nextUsed
      exact ⟨remaining.1, by simpa [attemptCount, episodeAttempts, used, nextUsed] using remaining.2⟩

theorem atMostOneAttempt (trace : Trace source actions effects target) :
    attemptCount source.consumed effects ≤ 1 := by
  induction trace with
  | nil => simp [attemptCount]
  | @cons source _ _ _ action rest ih =>
      cases used : source.consumed
      · cases written : (step source action).2.any Effect.potentialWrite
        · have nextUnused : (step source action).1.consumed = false := by
            simp [stepConsumed, used, written]
          simpa [attemptCount, episodeAttempts, used, written, nextUnused] using ih
        · have nextUsed : (step source action).1.consumed = true := by
            simp [stepConsumed, used, written]
          have remaining := (consumed_trace rest nextUsed).2
          rw [nextUsed] at remaining
          simp [attemptCount, episodeAttempts, written, remaining]
      · have count := (consumed_trace (.cons action rest) used).2
        rw [used] at count
        rw [count]
        decide

theorem afterProgress (trace : Trace source actions effects target) (used : source.consumed) :
    target.consumed ∧ attemptCount source.consumed effects = 0 :=
  consumed_trace trace used

theorem secondAnswerRefused (state : State) (response : Response) (live : Observation)
    (now deadline : Nat) (due : now < deadline) (identity : fixedResponse state response)
    (sameEpisode : response.interaction = state.association.interaction) (used : state.consumed) :
    let result := step state (.respond response live now deadline)
    result.1.attempt = state.attempt ∧
      result.2 = [.reply .rejected .zeroBytes (some live.outputSeq)
        (some "an answer was already sent for this episode")] := by
  have valid : fixedResponse (observe state live) response = true := identity
  have consumed : (observe state live).consumed = true := used
  have interaction : response.interaction = (observe state live).association.interaction := sameEpisode
  simp [step, reduce, respond, Nat.not_le.mpr due, valid, consumed, interaction, rejected]
  rfl

theorem staleTokenRefused (state : State) (response : Response) (live : Observation)
    (now deadline : Nat) (due : now < deadline) (identity : fixedResponse state response)
    (unused : state.consumed = false) (owner : response.owner = state.association.owner)
    (clear : live.blocker = none) (issued : (observe state live).issued = some binding)
    (stale : response.token ≠ binding.token) :
    let result := step state (.respond response live now deadline)
    result.1.attempt = state.attempt ∧
      result.2 = [.error "permission response token identity changed"] := by
  have valid : fixedResponse (observe state live) response = true := identity
  have consumed : (observe state live).consumed = false := unused
  have ownerMatch : response.owner = (observe state live).association.owner := owner
  simp [step, reduce, respond, Nat.not_le.mpr due, valid, consumed, ownerMatch, clear, issued, stale]
  rfl

theorem unrelatedResultIgnored (state : State) (request : WriteRequest) (result : Result)
    (reserved : state.attempt = some attempt) (unrelated : attempt.pending ≠ some request) :
    step state (.complete request result) =
      (state, [.error "permission syscall request mismatch"]) := by
  simp [step, reduce, complete, reserved, unrelated, Effect.potentialWrite]
  cases state
  simp_all

def replay (source : State) : List Action → State × List (List Effect)
  | [] => (source, [])
  | action :: actions =>
      let (next, effects) := step source action
      let (target, rest) := replay next actions
      (target, effects :: rest)

theorem replay_trace (source : State) (actions : List Action) :
    Trace source actions (replay source actions).2 (replay source actions).1 := by
  induction actions generalizing source with
  | nil => exact .nil source
  | cons action actions ih =>
      have rest := ih (step source action).1
      simpa only [replay] using Trace.cons action rest

theorem trace_replay (trace : Trace source actions effects target) :
    replay source actions = (target, effects) := by
  induction trace with
  | nil => rfl
  | cons action _ ih => simp [replay, ih]

namespace Check

private def witnessOwner : Owner := ⟨"database", 1, "runner", 1, "conformance"⟩
def association : Association :=
  ⟨witnessOwner, 2, 1, 3, 4, 1, 5, 6, "permission"⟩
private def witnessToken : String :=
  "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

private def allowPlan (last : List UInt8 := [13]) : Plan :=
  ⟨"allow", "conformance", "permission", .allow, "allow", false, [⟨[121], none⟩, ⟨last, none⟩]⟩

private def denyPlan : Plan :=
  ⟨"deny", "conformance", "permission", .deny, "deny", false,
    [⟨[104], some (.focus "allow")⟩, ⟨[13], some (.focus "deny")⟩]⟩

private def form (plan : Plan) (turn : Nat) (focus := "allow") (generation := 1) (human := 0) :
    Observation :=
  { association := some association
    screen := .request ⟨.request, "permission", "operation", ["allow", "deny", "always"],
      "menu", some focus, [plan]⟩
    blocker := none, generation, human, pointer := 0, gap := 0, instanceId := 1,
    turn, outputSeq := turn }

private def drained (live : Observation) : Drain :=
  ⟨live.instanceId, live.turn, live.human, live.pointer, live.outputSeq, true, true, true⟩

private def opening (plan : Plan) : List Action :=
  let live := form plan 1
  let first := form plan 2
  [.inspect live (drained live) 1 5000 (some witnessToken),
   .respond ⟨witnessOwner, 3, 4, 5, witnessToken, plan.key⟩ live 1 5000,
   .service first (drained first) 2,
   .complete ⟨association, 0, 0, (if plan.key == .deny then [104] else [121]), 2⟩ (.positive 1)]

def requestBytes (effects : List (List Effect)) : List (List UInt8) :=
  effects.flatten.filterMap fun
    | .write request => some request.bytes
    | _ => none

def replies (effects : List (List Effect)) : List (Status × Progress × Option String) :=
  effects.flatten.filterMap fun
    | .reply status progress _ reason => some (status, progress, reason)
    | _ => none

private def gateBranch (focus : String) : List Action :=
  let live := form denyPlan 3 focus 2
  opening denyPlan ++ [.service live (drained live) 3]

private def retryBranch (human : Nat) : List Action :=
  let next := form allowPlan 3
  let fresh := form allowPlan 4 "allow" 1 human
  opening allowPlan ++
    [.service next (drained next) 3,
     .complete ⟨association, 1, 1, [13], 3⟩ .retryZero,
     .service fresh (drained fresh) 4]

def matchingFocus : List Action :=
  gateBranch "deny" ++ [.complete ⟨association, 1, 1, [13], 3⟩ (.positive 1)]

def mismatchedFocus : List Action := gateBranch "always"

def freshRetry : List Action :=
  retryBranch 0 ++ [.complete ⟨association, 2, 1, [13], 4⟩ (.positive 1)]

def invalidatedRetry : List Action := retryBranch 1

def unknownThenRepeat : List Action :=
  let live := form allowPlan 1
  let response := Response.mk witnessOwner 3 4 5 witnessToken .allow
  (opening allowPlan).take 3 ++
    [.complete ⟨association, 0, 0, [121], 2⟩ .unknownWrite,
     .respond response live 3 5000, .service live (drained live) 4]

end Check

theorem pairedFocusGate :
    let good := (replay (initial Check.association) Check.matchingFocus).2
    let wrong := (replay (initial Check.association) Check.mismatchedFocus).2
    Check.requestBytes good = [[104], [13]] ∧ Check.replies good = [(.accepted, .submitted, none)] ∧
    Check.requestBytes wrong = [[104]] ∧ Check.replies wrong = [(.uncertain, .«partial», some "write_failed")] := by
  decide +kernel

theorem pairedZeroRetry :
    let fresh := (replay (initial Check.association) Check.freshRetry).2
    let changed := (replay (initial Check.association) Check.invalidatedRetry).2
    Check.requestBytes fresh = [[121], [13], [13]] ∧ Check.replies fresh = [(.accepted, .submitted, none)] ∧
    Check.requestBytes changed = [[121], [13]] ∧
    Check.replies changed = [(.uncertain, .«partial», some "manual_input")] ∧
    fresh.flatten.flatMap Effect.acceptedBytes = [121, 13] ∧
    changed.flatten.flatMap Effect.acceptedBytes = [121] ∧
    attemptCount false fresh = 1 ∧ attemptCount false changed = 1 := by
  decide +kernel

theorem unknownWriteCounts :
    let effects := (replay (initial Check.association) Check.unknownThenRepeat).2
    Check.requestBytes effects = [[121]] ∧ attemptCount false effects = 1 ∧
    Check.replies effects =
      [(.uncertain, .unknown, some "write_failed"),
       (.rejected, .zeroBytes, some "an answer was already sent for this episode")] := by
  decide +kernel

attribute [spec_entry] openingMatches observe drainMatches inspect fixedResponse respond service step Trace
  attemptCount atMostOneAttempt afterProgress secondAnswerRefused staleTokenRefused
  unrelatedResultIgnored replay_trace trace_replay
  pairedFocusGate pairedZeroRetry unknownWriteCounts

#print axioms atMostOneAttempt
#print axioms afterProgress
#print axioms secondAnswerRefused
#print axioms staleTokenRefused
#print axioms unrelatedResultIgnored
#print axioms replay_trace
#print axioms trace_replay
#print axioms pairedFocusGate
#print axioms pairedZeroRetry
#print axioms unknownWriteCounts

end Permission

attribute [guide_entry] Permission.fixedResponse Permission.inspect Permission.respond
  Permission.openingMatches Permission.service Permission.pairedFocusGate Permission.observe
  Permission.step Permission.Trace Permission.attemptCount Permission.atMostOneAttempt
  Permission.afterProgress Permission.secondAnswerRefused Permission.unknownWriteCounts
