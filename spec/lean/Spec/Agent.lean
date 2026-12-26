import Spec.Backend
import Spec.Guide
import Spec.Wire

namespace Agent

structure Database where
  identity : String
  url : Option String
  deriving BEq, Repr

structure MessageKey where
  database : Database
  id : Nat
  sender : Nat
  deriving BEq, Repr

inductive Preview where
  | body (text : String)
  | part (text : String) (index count : Nat)
  deriving BEq, Repr

private def decimal (text : String) : Option Nat := do
  guard (!text.isEmpty && text.toList.all Char.isDigit && !text.startsWith "0")
  text.toNat?

private def cut (text delimiter : String) : Option (String × String) :=
  match text.splitOn delimiter with
  | first :: next :: rest => some (first, String.intercalate delimiter (next :: rest))
  | _ => none

def parseEnvelope (database : Database) (line : String) : Option (MessageKey × String) := do
  guard (line.startsWith "[cafleet #")
  let (id, rest) ← cut (String.ofList (line.toList.drop "[cafleet #".length)) " from #"
  let (sender, rest) ← cut rest "]"
  let id ← decimal id
  let sender ← decimal sender
  return (⟨database, id, sender⟩, rest)

def parsePreview (rest : String) : Option Preview := do
  let (lead, payload) ← cut rest " | "
  guard (lead == " resume your work if something was running")
  if payload.startsWith "body: " then
    return .body (String.ofList (payload.toList.drop "body: ".length))
  guard (payload.startsWith "part: ")
  let parts := (String.ofList (payload.toList.drop "part: ".length)).splitOn " ["
  let suffix ← parts.getLast?
  guard (parts.length >= 2 && suffix.endsWith "]")
  let (index, count) ← cut (String.ofList (suffix.toList.dropLast)) "/"
  let i ← decimal index
  let n ← decimal count
  let text := String.intercalate " [" parts.dropLast
  guard (n >= 2 && i <= n && !text.isEmpty)
  return .part text i n

structure Assembly where
  key : MessageKey
  total : Nat
  parts : List (Nat × String)
  lastNewMs : Nat
  deriving BEq, Repr

inductive ShellInvocation where
  | command (environment : List (String × String)) (argv : List String)
  | compound (commands : List (List String)) (source : String)
  deriving BEq, Repr

def brokerVerb (invocation : ShellInvocation) : Option String := do
  let .command _ ("cafleet" :: argv) := invocation | none
  let args := match argv with
    | "--database-url" :: _ :: rest => rest
    | _ => argv
  match args with
  | "message" :: verb :: _ =>
    if ["send", "show"].contains verb then some ("message " ++ verb) else none
  | _ => none

structure CommandAuthorization where
  brokerVerb : Option String
  brokerPrefix : Bool
  hostDecision : Option Backend.NativeDecision
  deriving BEq, Repr

def authorizeCommand (invocation : ShellInvocation) (policy : Backend.CommandPolicy) : CommandAuthorization :=
  let command := match invocation with
    | .command _ argv => Backend.CommandShape.isolated argv
    | .compound .. => Backend.CommandShape.compound
  ⟨brokerVerb invocation, Backend.memberBrokerCall command, Backend.commandDecision policy command⟩

structure Route where
  member : Nat
  command : String
  cwd : String
  environment : List (String × String)
  refusal : String
  deriving BEq, Repr

structure Director where
  member : Nat
  fleet : Nat
  database : Database
  deriving BEq, Repr

inductive Role where
  | member | director
  deriving BEq, Repr

structure InboxEvidence where
  role : Role
  member : Nat
  live : Bool
  bound : Bool
  verifiedPty : Bool
  deriving BEq, Repr

def inboxRecipient (evidence : InboxEvidence) : Option Nat :=
  if evidence.live && evidence.verifiedPty &&
      (evidence.role == .member || evidence.bound) then some evidence.member else none

inductive ActionKind where
  | permission | question | stalled | reconcile
  deriving BEq, Repr

structure Proposal where
  key : MessageKey
  director : Director
  event : Nat
  canonical : String
  deriving BEq

structure VerifiedEvent where
  proposal : Proposal
  kind : String
  run : Nat
  ownerEpoch : Nat
  interaction : Option Nat
  stage : Option ActionKind
  inspectArgv : List String
  deriving BEq

structure RequestBinding where
  database : String
  event : Nat
  run : Nat
  interaction : Nat
  ownerEpoch : Nat
  token : String
  choices : List String
  deriving BEq, Repr

inductive ApprovalMode where
  | auto (provenance : String) | manual | unknown
  deriving BEq, Repr

inductive Attribution where
  | director (modeProvenance : String) | user (reference : String)
  deriving BEq, Repr

structure OperationEvidence where
  operation : String
  arguments : List String
  cwd : String
  environment : List (String × String)
  targets : List String
  privilege : String
  network : String
  scope : String
  deriving BEq, Repr

inductive OperationSource where
  | authorizedCapture (reference : String) (outputSeq : Nat)
  | routedMember (reference : String)
  | userInspection (reference : String)
  deriving BEq, Repr

structure OperationObservation where
  binding : RequestBinding
  member : Nat
  source : OperationSource
  facts : OperationEvidence
  deriving BEq, Repr

inductive Stage where
  | receipt | verified | decision | answerSubmitted | nativeObserved | episodeDisappeared
  | continuationVerified
  deriving BEq, Repr

inductive Request where
  | messageShow (key : MessageKey) (argv : List String)
  | eventShow (key : MessageKey) (event : Nat) (argv : List String)
  deriving BEq, Repr

inductive Reply where
  | process (status : Int) (stdout stderr : String)
  | unavailable (cause : String)
  deriving BEq, Repr

structure VerificationEvidence where
  request : Request
  reply : Reply

structure Pending where
  proposal : Proposal
  verified : Option VerifiedEvent := none
  stage : Stage := .receipt
  decision : Option (RequestBinding × String × Attribution × OperationEvidence) := none
  assessedOperation : Option OperationObservation := none
  verification : Option VerificationEvidence := none

structure State where
  assemblies : List Assembly := []
  processed : List (String × Nat) := []
  pending : List Pending := []
  routes : List Route := []

inductive Progress where
  | decide (binding : RequestBinding) (choice : String) (attribution : Attribution)
      (operation : OperationEvidence)
  | answerSubmitted (binding : RequestBinding) (stage : Nat)
  | manualAnswer (binding : RequestBinding) (attribution : String)
  | nativeObserved (binding : RequestBinding) (evidence : String)
  | episodeDisappeared (binding : RequestBinding) (reason screen : String)
  | continuationVerified (binding : RequestBinding) (status : Int) (output resumedWork : String)
  deriving BEq, Repr

structure HostEvidence where
  reply : Request → Reply
  commandPolicy : Option Backend.CommandPolicy := none
  approvalMode : ApprovalMode := .unknown
  inspection : Option String := none
  userDecision : Option (RequestBinding × String × String) := none
  operationObservations : List OperationObservation := []
  observedProgress : List Progress := []

inductive Input where
  | command (invocation : ShellInvocation)
  | preview (director : Option Director) (database : Database) (line : String) (nowMs : Nat)
  | recover (director : Option Director) (key : MessageKey)
  | service (director : Option Director) (key : MessageKey) (nowMs : Nat) (needed : Bool)
  | verify (key : MessageKey)
  | advance (key : MessageKey) (progress : Progress)
  | routedRefusal (route : Route)
  deriving Repr

inductive Effect where
  | commandAuthorization (invocation : ShellInvocation) (result : CommandAuthorization)
  | request (request : Request)
  | received (key : MessageKey) (body : String) (exact : Bool)
  | persisted (key : MessageKey) (stage : Stage)
  | inspect (key : MessageKey) (argv : List String)
  | responseCommand (key : MessageKey) (argv : List String)
  deriving BEq, Repr

def Effect.commandInvocation : Effect → Option ShellInvocation
  | .request (.messageShow _ argv) | .request (.eventShow _ _ argv)
  | .inspect _ argv | .responseCommand _ argv => some (.command [] argv)
  | _ => none

inductive Outcome where
  | ignored | waiting | received | recorded | historical | inspected
  | error (cause : String)
  deriving BEq, Repr

structure Transition where
  successor : State
  effects : List Effect
  outcome : Outcome

private def identity (key : MessageKey) := (key.database.identity, key.id)

private def sameAssembly (left right : MessageKey) : Bool :=
  identity left == identity right && left.sender == right.sender

private def replaceAssembly (state : State) (assembly : Assembly) : State :=
  let others := state.assemblies.filter (fun current => !sameAssembly current.key assembly.key)
  {state with assemblies := assembly :: others}

private def findAssembly (state : State) (key : MessageKey) : Option Assembly :=
  state.assemblies.find? fun assembly => sameAssembly assembly.key key

private def unchanged (state : State) (outcome : Outcome) : Transition := ⟨state, [], outcome⟩

private def databaseArgs (database : Database) : List String :=
  match database.url with
  | some url => ["--database-url", url]
  | none => []

private def replyStdout : Reply → Except String String
  | .process 0 output _ => pure output
  | .process status _ stderr => throw s!"broker exit {status}: {stderr}"
  | .unavailable cause => throw cause

private def jsonReply (host : HostEvidence) (request : Request) : Except String Lean.Json :=
  (replyStdout (host.reply request)).bind Wire.parse

private def field (json : Lean.Json) (key : String) : Except String Lean.Json := json.getObjVal? key
private def nat (json : Lean.Json) (key : String) : Except String Nat := (field json key).bind Lean.Json.getNat?
private def str (json : Lean.Json) (key : String) : Except String String := (field json key).bind Lean.Json.getStr?

private def proposal (director : Director) (key : MessageKey) (text : String) : Option Proposal := do
  guard (key.database.identity == director.database.identity)
  let document ← (Wire.parse text).toOption
  let event ← (nat document "event_id").toOption
  guard (event > 0)
  let canonical ← (Wire.parseOrdered text |>.bind Wire.canonical).toOption
  return ⟨key, director, event, canonical⟩

private def received (state : State) (director : Option Director) (key : MessageKey)
    (text : String) (exact : Bool) (effects : List Effect) : Transition :=
  let assemblies := state.assemblies.filter (fun assembly => identity assembly.key != identity key)
  let successor := {state with
    processed := identity key :: state.processed
    assemblies}
  let effects := effects ++ [.received key text exact]
  match director.bind (fun owner => proposal owner key text) with
  | none => ⟨successor, effects, .received⟩
  | some proposed => ⟨{successor with pending := {proposal := proposed} :: state.pending},
      effects ++ [.persisted key .receipt], .recorded⟩

private def recover (state : State) (director : Option Director) (key : MessageKey)
    (host : HostEvidence) : Transition :=
  let request := Request.messageShow key
    (["cafleet", "message", "show", toString key.id, "--json"] ++ databaseArgs key.database)
  let result := do
    let json ← jsonReply host request
    let message ← field json "message"
    unless (← nat message "message_id") == key.id && (← nat message "from_member_id") == key.sender do
      throw "message show identity mismatch"
    if let some owner := director then
      unless (← nat message "to_member_id") == owner.member do
        throw "message show recipient mismatch"
    str message "text"
  match result with
  | .ok body => received state director key body true [.request request]
  | .error cause => ⟨state, [.request request], .error cause⟩

private def addPart (state : State) (director : Option Director) (key : MessageKey)
    (text : String) (index count nowMs : Nat) (host : HostEvidence) : Transition :=
  let assembly := (findAssembly state key).getD ⟨key, count, [], nowMs⟩
  if assembly.total != count || nowMs < assembly.lastNewMs ||
      assembly.parts.any (fun part => part.1 == index) then recover state director key host
  else
    let parts := ((index, text) :: assembly.parts).mergeSort (fun a b => a.1 <= b.1)
    if parts.length == count then
      received state director key (String.join (parts.map Prod.snd)) false []
    else ⟨replaceAssembly state {assembly with parts, lastNewMs := nowMs}, [], .waiting⟩

private def actionKind (text : String) : Except String ActionKind :=
  match text with
  | "review_permission_request" => pure .permission
  | "review_question" => pure .question
  | "review_stalled_delivery" => pure .stalled
  | "reconcile_uncertain_input" => pure .reconcile
  | _ => throw "unknown Director action"

private def reconcileEvent (proposed : Proposal) (source : String) :
    Except String (Option VerifiedEvent) := do
  let .obj fields ← Wire.parseOrdered source | throw "event show requires a JSON object"
  let some (_, eventValue) := fields.find? (fun field => field.1 == "event")
    | throw "event show requires an event payload"
  let canonical ← Wire.canonical eventValue
  let document ← Wire.parse source
  let event ← field document "event"
  let run ← field document "run"
  let interaction ← field document "interaction"
  let id ← nat event "event_id"
  let runId ← nat event "run_id"
  let epoch ← nat run "owner_epoch"
  let kind ← str event "kind"
  unless id == proposed.event && (← nat document "message_id") == proposed.key.id &&
      (← str document "notification_state") == "inbox" &&
      (← nat event "member_id") == proposed.key.sender &&
      (← nat event "fleet_id") == proposed.director.fleet &&
      (← nat event "director_member_id") == proposed.director.member &&
      (← nat run "run_id") == runId && canonical == proposed.canonical do
    throw "event show association mismatch"
  let action ← field event "director_action"
  if action.isNull then return some ⟨proposed, kind, runId, epoch, none, none, []⟩
  let actionType ← (str action "kind").bind actionKind
  let argv ← (← (← field action "inspect_argv").getArr?).toList.mapM Lean.Json.getStr?
  match actionType with
  | .permission | .question =>
    let interactionId ← nat event "interaction_id"
    let classification := if actionType == .permission then "permission_request" else "question"
    unless kind == "interaction_opened" && (← str event "classification") == classification &&
        (← nat interaction "interaction_id") == interactionId &&
        (← nat interaction "run_id") == runId &&
        (← str interaction "classification") == classification do throw "interaction association mismatch"
    let expected := ["cafleet", "permission", "inspect", toString interactionId, "--event-id", toString id,
      "--from-member-id", toString proposed.director.member, "--json"] ++ databaseArgs proposed.key.database
    unless argv == expected do throw "permission inspection argv mismatch"
    let closed ← field interaction "closed_at"
    let current ← field run "current_interaction_id"
    let status ← str run "status"
    if !closed.isNull || current.getNat?.toOption != some interactionId ||
        !(["running", "degraded"].contains status) then return none
    return some ⟨proposed, kind, runId, epoch, some interactionId, some actionType, argv⟩
  | .stalled | .reconcile =>
    unless kind == "input_delivery_stalled" && interaction.isNull do
      throw "stalled delivery association mismatch"
    let endpoint ← if actionType == .stalled then
      pure ["member", "capture", toString proposed.key.sender]
    else do
      let blocker ← (← field event "blocked_by_input_id").getNat?
      pure ["input", "show", toString blocker]
    unless argv == ["cafleet"] ++ endpoint ++ ["--json"] ++ databaseArgs proposed.key.database do
      throw "delivery inspection argv mismatch"
    return some ⟨proposed, kind, runId, epoch, none, some actionType, argv⟩

private def findPending (state : State) (key : MessageKey) : Option Pending :=
  state.pending.find? fun pending => sameAssembly pending.proposal.key key

private def storePending (state : State) (pending : Pending) : State :=
  let others := state.pending.filter (fun entry => !sameAssembly entry.proposal.key pending.proposal.key)
  {state with pending := pending :: others}

private def eventShowRequest (proposed : Proposal) : Request :=
  .eventShow proposed.key proposed.event
    (["cafleet", "event", "show", toString proposed.event, "--json"] ++ databaseArgs proposed.key.database)

private def receivedProposal (state : State) (proposed : Proposal) : Bool :=
  state.processed.contains (identity proposed.key) && proposed.key.id > 0 && proposed.key.sender > 0 &&
    (proposal proposed.director proposed.key proposed.canonical == some proposed)

private def Pending.validVerification (pending : Pending) : Bool :=
  match pending.verified, pending.verification with
  | some verified, some evidence =>
    evidence.request == eventShowRequest pending.proposal &&
      ((replyStdout evidence.reply).bind (reconcileEvent pending.proposal)).toOption == some (some verified)
  | _, _ => false

@[spec_entry] def State.inheritedAuthority (state : State) : Bool :=
  state.pending.all fun pending => receivedProposal state pending.proposal &&
    match pending.stage, pending.verified with
    | .receipt, none | .episodeDisappeared, none =>
      pending.verification.isNone && pending.decision.isNone && pending.assessedOperation.isNone
    | .receipt, some _ => false
    | _, _ => pending.validVerification

private def verify (state : State) (key : MessageKey) (host : HostEvidence) : Transition :=
  match findPending state key with
  | none => unchanged state (.error "no pending Director action")
  | some pending => Id.run do
    unless receivedProposal state pending.proposal do
      return unchanged state (.error "no durable Director receipt for verification")
    let key := pending.proposal.key
    let request := eventShowRequest pending.proposal
    let reply := host.reply request
    match (replyStdout reply).bind (reconcileEvent pending.proposal) with
    | .error cause => return ⟨state, [.request request], .error cause⟩
    | .ok none =>
      let next := {pending with
        verified := none
        verification := none
        stage := .episodeDisappeared
        decision := none
        assessedOperation := none}
      return ⟨storePending state next, [.request request, .persisted key .episodeDisappeared], .historical⟩
    | .ok (some verified) =>
      let next := if [Stage.receipt, .verified, .decision].contains pending.stage then
        {pending with
          verified := some verified
          verification := some ⟨request, reply⟩
          stage := .verified
          decision := none
          assessedOperation := none}
      else pending
      let effects := [.request request, .persisted key .verified] ++
        if next.stage == .verified && verified.stage.isSome then [.inspect key verified.inspectArgv] else []
      return ⟨storePending state next, if next.stage == .verified then effects else [.request request], .inspected⟩

private def tokenValid (token : String) : Bool :=
  token.length == 64 && token.toList.all (fun c => c.isDigit || ('a' <= c && c <= 'f'))

private def matchingBinding (verified : VerifiedEvent) (binding : RequestBinding) : Bool :=
  binding.database == verified.proposal.key.database.identity && binding.event == verified.proposal.event &&
  binding.run == verified.run && some binding.interaction == verified.interaction &&
  binding.ownerEpoch == verified.ownerEpoch && tokenValid binding.token

def inspectionBinding (verified : VerifiedEvent) (source : String) : Except String RequestBinding := do
  let request ← (← Wire.parse source).getObjVal? "request"
  let proposal := verified.proposal
  unless (← nat request "message_id") == proposal.key.id &&
      (← nat request "member_id") == proposal.key.sender &&
      (← nat request "fleet_id") == proposal.director.fleet &&
      (← nat request "director_member_id") == proposal.director.member &&
      (← nat request "episode_seq") > 0 &&
      (← str request "visibility") == "visible" && (← str request "answer_capability") == "tested" &&
      (← field request "capability_reason").isNull do
    throw "inspection association or capability mismatch"
  let decisions ← (← (← field request "supported_decisions").getArr?).toList.mapM Lean.Json.getStr?
  let questionChoices := (← (← field request "supported_choices").getArr?).toList
  let classification ← str request "classification"
  let choices ← match verified.stage with
    | some .permission => do
      unless classification == "permission_request" && questionChoices.isEmpty &&
          (decisions == ["allow"] || decisions == ["deny"] || decisions == ["allow", "deny"]) do
        throw "invalid supported permission decisions"
      pure decisions
    | some .question => do
      unless classification == "question" && decisions.isEmpty do throw "invalid supported question choices"
      questionChoices.mapM fun choice => do
        let id ← str choice "choice_id"
        let scope ← str choice "scope"
        let validWord (word : String) := !word.isEmpty && word.toList.all
          (fun c => c.isDigit || ('a' <= c && c <= 'z'))
        unless id.utf8ByteSize <= 64 && (id.splitOn "-").all validWord &&
            ["single_request", "persistent"].contains scope do throw "invalid choice shape"
        pure id
    | _ => throw "event has no answerable inspection"
  let binding : RequestBinding := ⟨proposal.key.database.identity, ← nat request "event_id",
    ← nat request "run_id", ← nat request "interaction_id", ← nat request "owner_epoch",
    ← str request "request_token", choices⟩
  unless matchingBinding verified binding && !choices.isEmpty && choices.eraseDups == choices do
    throw "inspection request binding mismatch"
  return binding

private def attributionValid (host : HostEvidence) (binding : RequestBinding) (choice : String) :
    Attribution → Bool
  | .user reference => !reference.isEmpty && host.userDecision == some (binding, choice, reference)
  | .director reference => !reference.isEmpty && match host.approvalMode with
    | .auto provenance => provenance == reference
    | _ => false

def observedOperation (host : HostEvidence) (verified : VerifiedEvent) (binding : RequestBinding)
    (facts : OperationEvidence) : Option OperationObservation := do
  guard (matchingBinding verified binding && !facts.operation.trimAscii.isEmpty && facts.cwd.startsWith "/" &&
    !facts.privilege.trimAscii.isEmpty && !facts.network.trimAscii.isEmpty && facts.scope == "single_request")
  let inspection := host.inspection.bind (fun source => (Wire.parse source).toOption)
  let request := inspection.bind (fun json => (field json "request").toOption)
  let currentSeq := request.bind (fun json => (nat json "output_seq").toOption)
  host.operationObservations.find? fun observed =>
    observed.member == verified.proposal.key.sender && observed.binding == binding && observed.facts == facts &&
    match observed.source with
    | .authorizedCapture reference outputSeq => !reference.trimAscii.isEmpty && currentSeq == some outputSeq
    | .routedMember reference | .userInspection reference => !reference.trimAscii.isEmpty

private def progressPending (pending : Pending) (progress : Progress) (host : HostEvidence) :
    Except String Pending := do
  let some verified := pending.verified | throw "verify the durable event before acting"
  let bound (binding : RequestBinding) := matchingBinding verified binding
  let current := host.inspection.bind fun source => (inspectionBinding verified source).toOption
  let sameDecision (binding : RequestBinding) :=
    pending.decision.any fun (recorded, _, _, _) => recorded == binding
  match progress with
  | .decide binding choice attribution operation =>
    let observed := observedOperation host verified binding operation
    unless pending.stage == .verified && current == some binding && binding.choices.contains choice &&
        attributionValid host binding choice attribution && (verified.stage == some .question ||
          (verified.stage == some .permission && ["allow", "deny"].contains choice && observed.isSome)) do
      throw "no authority for this request-specific decision"
    return {pending with
      stage := .decision
      decision := some (binding, choice, attribution, operation)
      assessedOperation := observed}
  | .answerSubmitted binding stage =>
    unless pending.stage == .decision && bound binding && sameDecision binding && stage > 0 &&
        host.observedProgress.contains progress do
      throw "answer submission does not match the recorded decision"
    return {pending with stage := .answerSubmitted}
  | .manualAnswer binding attribution =>
    unless bound binding && !attribution.isEmpty && [Stage.verified, .decision].contains pending.stage &&
        host.observedProgress.contains progress do
      throw "manual answer is missing attributable evidence"
    return {pending with stage := .answerSubmitted}
  | .nativeObserved binding evidence =>
    unless bound binding && pending.stage == .answerSubmitted && !evidence.isEmpty &&
        host.observedProgress.contains progress do
      throw "native decision evidence is missing"
    return {pending with stage := .nativeObserved}
  | .episodeDisappeared binding reason screen =>
    unless bound binding && !reason.isEmpty && !screen.isEmpty && pending.stage != .continuationVerified &&
        host.observedProgress.contains progress do
      throw "episode closure evidence is missing"
    return {pending with stage := .episodeDisappeared}
  | .continuationVerified binding _ _ resumedWork =>
    unless bound binding && [.answerSubmitted, .nativeObserved, .episodeDisappeared].contains pending.stage &&
        !resumedWork.isEmpty && host.observedProgress.contains progress do
      throw "operation result and dependent continuation are required"
    return {pending with stage := .continuationVerified}

private def responseArgv (pending : Pending) : Option (List String) := do
  let verified ← pending.verified
  let (binding, choice, _, _) ← pending.decision
  let flag ← match verified.stage with
    | some .permission => some "--decision"
    | some .question => some "--choice"
    | _ => none
  return ["cafleet", "permission", "respond", toString binding.interaction,
    "--event-id", toString binding.event, "--from-member-id", toString pending.proposal.director.member,
    "--expected-run-id", toString binding.run, "--expected-owner-epoch", toString binding.ownerEpoch,
    "--request-token", binding.token, flag, choice, "--json"] ++ databaseArgs pending.proposal.key.database

def receive (state : State) (input : Input) (host : HostEvidence) : Transition :=
  match input with
  | .command invocation => match host.commandPolicy with
    | some policy => ⟨state, [.commandAuthorization invocation (authorizeCommand invocation policy)], .inspected⟩
    | none => unchanged state (.error "command policy evidence is missing")
  | .preview director database line nowMs =>
    match parseEnvelope database line with
    | none => unchanged state .ignored
    | some (key, rest) =>
      if state.processed.contains (identity key) then unchanged state .ignored
      else match parsePreview rest with
        | none => recover state director key host
        | some (.body text) =>
          if (findAssembly state key).isSome then recover state director key host
          else received state director key text false []
        | some (.part text index count) => addPart state director key text index count nowMs host
  | .recover director key =>
    if state.processed.contains (identity key) then unchanged state .ignored else recover state director key host
  | .service director key nowMs needed =>
    match findAssembly state key with
    | some assembly =>
      if needed || assembly.lastNewMs + 30000 <= nowMs then recover state director key host
      else unchanged state .waiting
    | none => unchanged state .ignored
  | .verify key => verify state key host
  | .advance key progress =>
    let next := match findPending state key with
      | some pending =>
        if receivedProposal state pending.proposal && pending.validVerification then
          progressPending pending progress host
        else .error "verify the durable event before acting"
      | none => .error "no pending Director action"
    match next with
    | .error cause => unchanged state (.error cause)
    | .ok pending =>
      let key := pending.proposal.key
      let effects := [.persisted key pending.stage] ++ if pending.stage == .decision then
        (responseArgv pending).toList.map (Effect.responseCommand key) else []
      ⟨storePending state pending, effects, .recorded⟩
  | .routedRefusal route =>
    if route.member > 0 && !route.command.isEmpty && route.cwd.startsWith "/" && !route.refusal.isEmpty
    then ⟨{state with routes := route :: state.routes}, [], .recorded⟩
    else unchanged state (.error "refusal requires the command, absolute working directory and actual refusal")

attribute [spec_entry] parseEnvelope parsePreview brokerVerb authorizeCommand inboxRecipient inspectionBinding
  observedOperation Effect.commandInvocation receive

end Agent

attribute [guide_entry] Agent.parseEnvelope Agent.parsePreview Agent.inboxRecipient
  Agent.observedOperation Agent.receive Agent.State.inheritedAuthority Agent.inspectionBinding
  Agent.authorizeCommand Agent.Effect.commandInvocation Agent.brokerVerb
