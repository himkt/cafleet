import Spec.Guide
import Spec.Wire

namespace Extension

inductive Status where
  | active | paused | complete
  deriving BEq, Repr

def Status.text : Status → String
  | .active => "active"
  | .paused => "paused"
  | .complete => "complete"

structure Goal where
  objective : String
  status : Status
  generation : Nat
  continuations : Nat
  idleStreak : Nat
  deriving BEq, Repr

def goalJson (goal : Goal) : String :=
  "{\"objective\":" ++ Wire.quote goal.objective ++
  ",\"status\":\"" ++ goal.status.text ++ "\",\"generation\":" ++ toString goal.generation ++
  ",\"continuations\":" ++ toString goal.continuations ++
  ",\"idle_streak\":" ++ toString goal.idleStreak ++ "}"

structure Session where
  storage : String
  server : String
  id : String
  deriving BEq, Repr

structure Local where
  touched : List String := []
  generations : List (String × Nat) := []
  awaitingProgress : List String := []
  deriving Repr

structure State where
  goals : List ((String × String) × Goal) := []
  generations : List ((String × String) × Nat) := []
  instructions : List ((String × String) × String) := []
  locals : List (String × Local) := []
  deriving Repr

inductive Tool where
  | status | progress | complete
  deriving BEq, Repr

def Tool.name : Tool → String
  | .status => "cafleet_goal_status"
  | .progress => "cafleet_goal_progress"
  | .complete => "cafleet_goal_complete"

structure Registration where
  argv : List String
  plugin : String
  command : String
  hook : String
  events : List String
  tools : List String
  deriving BEq, Repr

structure ToolContext where
  agent : String
  messageID : String
  callID : String
  recordPath : String
  environment : List (String × String)
  deriving BEq, Repr

inductive Event where
  | delivered (id : Option String) | succeeded | interrupted (reason : Option String)
  deriving Repr

def Event.name : Event → String
  | .delivered _ => "session.inbox.delivered"
  | .succeeded => "session.execution.succeeded"
  | .interrupted _ => "session.execution.interrupted"

def registration : Registration :=
  ⟨["opencode", "mini", "--standalone"], "cafleet", "cafleet-goal", "context",
    [Event.name (.delivered none), Event.name .succeeded, Event.name (.interrupted none)],
    [Tool.name .status, Tool.name .progress, Tool.name .complete]⟩

structure ContextMessage where
  id : Option String
  role : String
  textParts : List String
  metadataGeneration : Option Nat
  deriving BEq, Repr

inductive Input where
  | command (session : Session) (prompt : Option String)
  | tool (session : Session) (tool : Tool) (context : ToolContext) (arguments : String)
  | event (session : Session) (event : Event)
  | context (session : Session) (messages : List ContextMessage)
  deriving Repr

inductive Request where
  | permission (sessionID agent messageID callID action : String) (resources : List String)
  | readExecutable (path : String)
  | checkExecutable (path : String)
  | run (executable : String) (argv : List String) (environment : List (String × String))
      (timeoutMs : Nat)
  | readGoal (storage key : String)
  | storeGoal (storage key : String) (goal : Goal)
  | removeGoal (storage key : String)
  | readGeneration (storage key : String)
  | storeGeneration (storage key : String) (generation : Nat)
  | putInstruction (server sessionID key text : String)
  | removeInstruction (server sessionID key : String)
  | synthetic (server sessionID text delivery : String) (resume : Option Bool)
      (metadata : List (String × Nat))
  deriving BEq, Repr

inductive Response where
  | done
  | bytes (value : ByteArray)
  | process (status : Int) (stdout stderr : String) (processError : Option String)
  | item (id : String)
  | itemAcknowledgementLost (id cause : String)
  | goalObserved (goal : Option Goal)
  | generationObserved (generation : Option Nat)
  | goalStoredAcknowledgementLost (cause : String)
  | failed (cause : String)
  | noResponse
  | processLost

abbrev HostEvidence := Request → Nat → Response

inductive Effect where
  | request (request : Request)
  | queueCommitted (request : Request) (id : String)
  | log (label cause : String)
  deriving BEq, Repr

inductive Outcome where
  | commandDone | toolContent (content : String) | eventDone
  | contextMessages (messages : List ContextMessage)
  | error (cause : String)
  deriving BEq, Repr

structure Transition where
  successor : State
  effects : List Effect
  outcome : Outcome
  deriving Repr

private structure Execution where
  state : State
  effects : List Effect := []

private abbrev Action := ExceptT String (StateM Execution)

private def lookup [BEq α] (rows : List (α × β)) (key : α) : Option β :=
  (rows.find? fun row => row.1 == key).map Prod.snd

private def remove [BEq α] (rows : List (α × β)) (key : α) : List (α × β) :=
  rows.filter fun row => row.1 != key

private def store [BEq α] (rows : List (α × β)) (key : α) (value : β) : List (α × β) :=
  (key, value) :: remove rows key

private def state : Action State := return (← get).state

private def update (f : State → State) : Action Unit :=
  modify fun execution => { execution with state := f execution.state }

private def emit (effect : Effect) : Action Unit :=
  modify fun execution => { execution with effects := effect :: execution.effects }

private def query (host : HostEvidence) (request : Request) : Action Response := do
  let occurrence := (← get).effects.count (.request request)
  emit (.request request)
  match host request occurrence with
  | .failed cause => throw cause
  | .noResponse => throw "host did not respond"
  | .processLost => throw "host process lost"
  | response => return response

private def enqueue (host : HostEvidence) (request : Request) : Action String := do
  match ← query host request with
  | .item id =>
    emit (.queueCommitted request id)
    return id
  | .itemAcknowledgementLost id cause =>
    emit (.queueCommitted request id)
    throw cause
  | _ => throw "unexpected host response"

private def requireDone (host : HostEvidence) (request : Request) : Action Unit := do
  match ← query host request with
  | .done => pure ()
  | _ => throw "unexpected host response"

private def goalKey (session : Session) := (session.storage, "goal/" ++ session.id)
private def generationKey (session : Session) := (session.storage, "goal-generation/" ++ session.id)
private def instructionKey (session : Session) := (session.server, session.id)

private def serverLocal (session : Session) : Action Local := do
  return (lookup (← state).locals session.server).getD {}

private def updateLocal (session : Session) (f : Local → Local) : Action Unit := do
  let changed := f (← serverLocal session)
  update fun current => {current with locals := store current.locals session.server changed}

private def readGoal (host : HostEvidence) (session : Session) : Action (Option Goal) := do
  let (storage, key) := goalKey session
  match ← query host (.readGoal storage key) with
  | .done => return lookup (← state).goals (storage, key)
  | .goalObserved goal =>
    update fun current => { current with goals := match goal with
      | some stored => store current.goals (storage, key) stored
      | none => remove current.goals (storage, key) }
    return goal
  | _ => throw "unexpected host response"

def instruction (goal : Goal) : String :=
  "CAFleet goal (" ++ goal.status.text ++ "): " ++ goal.objective ++ "\n" ++
  "While the goal is active, keep working toward it; call cafleet_goal_progress after each step " ++
  "and cafleet_goal_complete when it is achieved."

private def writeGoal (host : HostEvidence) (session : Session) (goal : Goal) : Action Unit := do
  let (storage, key) := goalKey session
  let failure ← match ← query host (.storeGoal storage key goal) with
    | .done => pure none
    | .goalStoredAcknowledgementLost cause => pure (some cause)
    | _ => throw "unexpected host response"
  update fun current => {current with goals := store current.goals (storage, key) goal}
  if let some cause := failure then throw cause
  let text := instruction goal
  requireDone host (.putInstruction session.server session.id "cafleet-goal" text)
  update fun current =>
    {current with instructions := store current.instructions (instructionKey session) text}

private def nextGeneration (host : HostEvidence) (session : Session) : Action Nat := do
  let (storage, key) := generationKey session
  let observed ← match ← query host (.readGeneration storage key) with
    | .done => pure (lookup (← state).generations (storage, key))
    | .generationObserved value => pure value
    | _ => throw "unexpected host response"
  let generation := observed.getD 0 + 1
  requireDone host (.storeGeneration storage key generation)
  update fun current =>
    {current with generations := store current.generations (storage, key) generation}
  return generation

private def clearGoal (host : HostEvidence) (session : Session) : Action Unit := do
  let _ ← nextGeneration host session
  let (storage, key) := goalKey session
  requireDone host (.removeGoal storage key)
  update fun current => {current with goals := remove current.goals (storage, key)}
  requireDone host (.removeInstruction session.server session.id "cafleet-goal")
  update fun current =>
    {current with instructions := remove current.instructions (instructionKey session)}

private def touch (host : HostEvidence) (session : Session) : Action Unit := do
  unless (← serverLocal session).touched.contains session.id do
    if let some goal ← readGoal host session then
      if goal.status == .active then writeGoal host session goal
    updateLocal session fun current => {current with touched := session.id :: current.touched}

private def pause (host : HostEvidence) (session : Session) (goal : Goal) : Action Unit := do
  let generation ← nextGeneration host session
  writeGoal host session {goal with status := .paused, generation}

private def pauseFailed (session : Session) (cause : String) : Action Unit :=
  emit (.log ("[cafleet goal] pausing session " ++ session.id ++ " failed:") cause)

private def goalPrefix := "[cafleet goal] "
private def continuationPrefix := goalPrefix ++ "Continue working toward the active goal: "
private def noGoal := "no CAFleet goal is set for this session"

private def notice (host : HostEvidence) (session : Session) (text : String) (resume : Bool) :
    Action Unit := do
  discard <| enqueue host (.synthetic session.server session.id (goalPrefix ++ text) "queue" (some resume) [])

private def queueContinuation (host : HostEvidence) (session : Session) (goal : Goal) : Action Unit := do
  let next := {goal with continuations := goal.continuations + 1}
  writeGoal host session next
  let text := continuationPrefix ++ goal.objective ++ ". " ++
    "Call cafleet_goal_progress after each step and cafleet_goal_complete when it is achieved."
  let id ← enqueue host (.synthetic session.server session.id text "queue" none
    [("cafleetGoalGeneration", goal.generation)])
  updateLocal session fun current =>
    {current with generations := store current.generations id goal.generation}

private def trim (text : String) : String :=
  let whitespace (c : Char) :=
    (c.toNat >= 9 && c.toNat <= 13) || (c.toNat >= 0x2000 && c.toNat <= 0x200a) ||
    [0x20, 0xa0, 0x1680, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff].contains c.toNat
  String.ofList (((text.toList.dropWhile whitespace).reverse.dropWhile whitespace).reverse)

private def goalContent : Option Goal → String
  | none => "null"
  | some goal => goalJson goal

private def recoverActivation (host : HostEvidence) (session : Session) (generation : Nat) : Action Unit := do
  let status ← try
    let mut persisted ← readGoal host session
    if let some goal := persisted then
      if goal.status == .active && goal.generation == generation then
        try pause host session goal catch error => pauseFailed session error
        persisted ← readGoal host session
    pure (goalContent persisted)
  catch cause =>
    emit (.log (goalPrefix ++ "reading persisted status for session " ++ session.id ++ " failed:") cause)
    pure "unknown"
  emit (.log (goalPrefix ++ "persisted status for session " ++ session.id ++ ":") status)

private def requireGoal : Option Goal → Action Goal
  | some goal => pure goal
  | none => throw noGoal

private def command (host : HostEvidence) (session : Session) (prompt : Option String) : Action Outcome := do
  touch host session
  let argument := trim (prompt.getD "")
  let previous ← readGoal host session
  match argument with
  | "" | "status" => notice host session ("status: " ++ goalContent previous) true
  | "pause" => pause host session (← requireGoal previous)
  | "clear" =>
    let _ ← requireGoal previous
    clearGoal host session
  | _ =>
    let objective ← if argument == "resume" then
      (requireGoal previous).map Goal.objective
    else pure argument
    let generation ← nextGeneration host session
    try queueContinuation host session ⟨objective, .active, generation, 0, 0⟩
    catch cause =>
      recoverActivation host session generation
      throw cause
  return .commandDone

private def parseTool (tool : Tool) (source : String) : Except String (Int × Option String) := do
  let json ← Wire.parse source
  let object ← json.getObj?
  let permitted := ["director_id", "database_url"] ++ match tool with
    | .status => []
    | .progress => ["note"]
    | .complete => ["summary"]
  unless object.toList.all (fun field => permitted.contains field.1) do
    throw "unexpected goal-tool argument"
  let id ← (← json.getObjVal? "director_id").getInt?
  let database ← (object.get? "database_url").mapM Lean.Json.getStr?
  match tool with
  | .status => pure ()
  | .progress => discard <| (← json.getObjVal? "note").getStr?
  | .complete => discard <| (← json.getObjVal? "summary").getStr?
  return (id, database)

private def toolError (error : String) : Outcome :=
  .toolContent ("{\"ok\":false,\"error\":" ++ Wire.quote error ++ "}")

private def executable (host : HostEvidence) (recordPath : String) : Action String := do
  try
    let .bytes content ← query host (.readExecutable recordPath)
      | throw "unexpected host response"
    let target := trim (← Wire.decodeUtf8 content)
    requireDone host (.checkExecutable target)
    return target
  catch error =>
    throw ("executable record " ++ recordPath ++ ": " ++ error ++
      "; run 'cafleet setup --coding-agent opencode'")

private def verifyDirector (host : HostEvidence) (target : String) (argv : List String)
    (environment : List (String × String)) : Action (Option String) := do
  let refusal := "cafleet tools run only in a Director session: "
  try
    let .process status stdout stderr error ← query host (.run target argv environment 10000)
      | return some (refusal ++ "unexpected host response")
    let kind := do
      let json ← Wire.parse stdout
      (← json.getObjVal? "kind").getStr?
    if status == 0 && error.isNone && (kind.toOption == some "director") then
      return none
    let detail := trim stderr
    return some (refusal ++ if detail.isEmpty then error.getD "" else detail)
  catch error => return some (refusal ++ error)

private def runTool (host : HostEvidence) (session : Session) (tool : Tool)
    (context : ToolContext) (source : String) : Action Outcome := do
  let (id, database) ← parseTool tool source
  requireDone host (.permission session.id context.agent context.messageID context.callID "cafleet" [tool.name])
  let target ← try pure (.ok (← executable host context.recordPath) : Except String String)
    catch error => pure (.error error)
  let path ← match target with
    | .ok path => pure path
    | .error error => return toolError error
  let args := match database with
    | some url => if url.isEmpty then [] else ["--database-url", url]
    | none => []
  if let some refusal ← verifyDirector host path (args ++ ["member", "show", toString id, "--json"])
      context.environment then return toolError refusal
  touch host session
  let previous ← readGoal host session
  if tool == .status then return .toolContent (goalContent previous)
  let some goal := previous | return toolError noGoal
  let next ← if tool == .progress then pure {goal with idleStreak := 0} else do
    let generation ← nextGeneration host session
    pure {goal with status := .complete, generation}
  writeGoal host session next
  updateLocal session fun current =>
    {current with awaitingProgress := current.awaitingProgress.filter (· != session.id)}
  return .toolContent "{\"ok\":true}"

private def handleEvent (host : HostEvidence) (session : Session) (event : Event) : Action Unit := do
  touch host session
  let current ← serverLocal session
  match event with
  | .delivered id =>
    if (id.bind fun key => lookup current.generations key).isSome then
      updateLocal session fun value =>
        {value with awaitingProgress := session.id :: value.awaitingProgress.filter (· != session.id)}
  | .succeeded | .interrupted _ =>
    let withoutProgress := current.awaitingProgress.contains session.id
    updateLocal session fun value =>
      {value with awaitingProgress := value.awaitingProgress.filter (· != session.id)}
    let some goal ← readGoal host session | return ()
    unless goal.status == .active do return ()
    if let .interrupted reason := event then
      if reason == some "user" then pause host session goal
      return ()
    let goal := {goal with idleStreak := goal.idleStreak + if withoutProgress then 1 else 0}
    let reason := if goal.idleStreak >= 3 then
        some "no progress in 3 consecutive continuation turns"
      else if goal.continuations >= 50 then some "reached 50 continuations"
      else none
    match reason with
    | some text =>
      pause host session goal
      notice host session ("paused: " ++ text ++ "; the operator resumes it with /cafleet-goal resume") false
    | none => queueContinuation host session goal

private def runEvent (host : HostEvidence) (session : Session) (event : Event) : Action Outcome := do
  try handleEvent host session event catch error =>
    emit (.log (goalPrefix ++ event.name ++ " for session " ++ session.id ++ " failed:") error)
    try
      if let some goal ← readGoal host session then
        if goal.status == .active then
          pause host session goal
          notice host session ("paused: the goal cannot continue (" ++ error ++
            "); the operator resumes it with /cafleet-goal resume") false
    catch recoveryError => pauseFailed session recoveryError
  return .eventDone

def filterContext (goal : Option Goal) (generations : List (String × Nat))
    (messages : List ContextMessage) : List ContextMessage :=
  let lastAssistant := messages.zipIdx.foldl (fun result (message, index) =>
    if message.role == "assistant" then index + 1 else result) 0
  (messages.zipIdx.filter fun (message, index) =>
    if index < lastAssistant || message.role != "user" ||
        !message.textParts.any (·.startsWith continuationPrefix) then true
    else match goal with
      | some active =>
        let generation := (message.id.bind (lookup generations)).orElse (fun _ => message.metadataGeneration)
        active.status == .active && generation.all (· == active.generation)
      | none => false).map Prod.fst

private def perform (host : HostEvidence) : Input → Action Outcome
  | .command session prompt => command host session prompt
  | .tool session tool context arguments => runTool host session tool context arguments
  | .event session event => runEvent host session event
  | .context session messages => do
    let goal ← readGoal host session
    return .contextMessages (filterContext goal (← serverLocal session).generations messages)

def step (state : State) (input : Input) (host : HostEvidence) : Transition :=
  let (result, execution) := ((perform host input).run).run {state}
  ⟨execution.state, execution.effects.reverse, match result with
    | .ok outcome => outcome
    | .error cause => .error cause⟩

attribute [spec_entry] registration goalJson instruction filterContext step

end Extension

attribute [guide_entry] Extension.registration Extension.step Extension.goalJson
  Extension.instruction Extension.filterContext
