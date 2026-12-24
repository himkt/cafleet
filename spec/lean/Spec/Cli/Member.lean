import Spec.Cli.Execution
import Spec.Multiplexer

namespace Cli.Member

open Wire (Value)

inductive PromptPiece where
  | text (value : String) | memberId
  deriving BEq, Repr

structure Prompt where
  pieces : List PromptPiece
  citesDatabase : Bool
  deriving BEq, Repr

private def braceHint := "Double literal braces ({{, }}) to keep them as text."

def parseSpawnPrompt (body : String) (fleet director : Int) (agent database : String) :
    Except String Prompt := do
  let chars := body.toList.toArray
  let mut index := 0
  let mut parts := []
  let mut cites := false
  for _ in [:chars.size] do
    let some ch := chars[index]? | break
    index := index + 1
    if ch != '{' && ch != '}' then
      parts := .text (String.singleton ch) :: parts
    else if chars[index]? == some ch then
      parts := .text (String.singleton ch) :: parts
      index := index + 1
    else
      if ch == '}' then
        throw ("Malformed custom prompt: single '}' encountered outside a placeholder. " ++ braceHint)
      let mut name := ""
      for letter in chars[index:chars.size] do
        if letter == '{' || letter == '}' then break
        name := name.push letter
      index := index + name.length
      match chars[index]? with
      | none => throw ("Malformed custom prompt: expected '}' before end of string. " ++ braceHint)
      | some '{' => throw ("Malformed custom prompt: unexpected '{' in placeholder name. " ++ braceHint)
      | some _ =>
        index := index + 1
        cites := cites || name == "database_url"
        let piece ← match name with
          | "fleet_id" => pure (.text (toString fleet) : PromptPiece)
          | "member_id" => pure .memberId
          | "director_member_id" => pure (.text (toString director))
          | "coding_agent" => pure (.text agent)
          | "database_url" => pure (.text database)
          | other => throw ("Unknown placeholder '" ++ other ++ "' in custom prompt. Supported placeholders: " ++
              "{fleet_id}, {member_id}, {director_member_id}, {coding_agent}, {database_url}. " ++ braceHint)
        parts := piece :: parts
  return ⟨parts.reverse, cites⟩

def Prompt.render (prompt : Prompt) (member : Int) : String :=
  String.join (prompt.pieces.map fun
    | .text text => text
    | .memberId => toString member)

private def number (value : Int) : Value := .num ⟨value, 0⟩
private def nullable (encode : α → Value) : Option α → Value := fun value =>
  (value.map encode).getD .null

private def role : Storage.MemberKind → String
  | .director => "director"
  | .member => "member"

private def side : Storage.ColumnSide → String
  | .left => "left"
  | .right => "right"

def placement (row : Storage.Placement) : Value :=
  .obj [("backend", .str row.backend), ("mux_session", .str row.session),
    ("mux_window_id", nullable .str (row.pane.map Storage.Pane.windowId)),
    ("mux_window_name", nullable .str (row.pane.map Storage.Pane.windowName)),
    ("window_ordinal", number row.ordinal), ("column_side", .str (side row.side)),
    ("mux_pane_id", nullable .str (row.pane.map Storage.Pane.paneId)),
    ("coding_agent", .str row.agent), ("created_at", .str row.createdAt)]

private def window (row : Storage.Placement) := (row.pane.map Storage.Pane.windowName).getD "(pending)"
private def paneLabel (row : Storage.Placement) := (row.pane.map Storage.Pane.paneId).getD "(pending)"
private def pad (width : Nat) (value : String) :=
  value ++ String.ofList (List.replicate (width - value.length) ' ')

def roster (rows : List Broker.MemberActivity) (json : Bool) : Formatting.Result :=
  if json then .json (.arr (rows.map fun row =>
    .obj [("member_id", number row.member.member.id), ("name", .str row.member.member.name),
      ("kind", .str (role row.member.kind)), ("placement", placement row.member.placement),
      ("last_sent", nullable .str row.lastSent), ("last_recv", nullable .str row.lastReceived),
      ("idle", nullable number row.idleSeconds)]))
  else if rows.isEmpty then .text "0 members."
  else
    let title := s!"{rows.length} member" ++ (if rows.length == 1 then ":" else "s:")
    let header := "  member_id  name           kind      backend   window         pane_id  idle"
    let lines := rows.map fun row =>
      let member := row.member
      let pane := member.placement
      let columns := [pad 9 (toString member.member.id), pad 13 member.member.name, pad 8 (role member.kind),
        pad 8 pane.agent, pad 13 (window pane), pad 7 (paneLabel pane),
        Formatting.idle (row.idleSeconds.map Int.toNat)]
      "  " ++ String.intercalate "  " columns
    .text (String.intercalate "\n" (title :: header :: lines))

structure RuntimeView where
  id : Int
  mode : String
  status : String
  epoch : Int
  lastHealth : Option String := none
  coverage : String
  interaction : Option Int := none
  unresolved : List Int := []
  ownerKind : String
  ownerPid : Int
  ownerIdentity : String
  runnerPid : Option Int := none
  runnerIdentity : Option String := none
  childPid : Option Int := none
  childIdentity : Option String := none

private def runtimeFields (view : RuntimeView) : List (String × Value) :=
  [("run_id", number view.id), ("resolved_mode", .str view.mode), ("status", .str view.status),
    ("owner_epoch", number view.epoch), ("last_health_at", nullable .str view.lastHealth),
    ("coverage", .str view.coverage), ("current_interaction_id", nullable number view.interaction),
    ("unresolved_input_ids", .arr (view.unresolved.map number)), ("owner_kind", .str view.ownerKind),
    ("owner_pid", number view.ownerPid), ("owner_start_identity", .str view.ownerIdentity),
    ("runner_pid", nullable number view.runnerPid), ("runner_start_identity", nullable .str view.runnerIdentity),
    ("child_pid", nullable number view.childPid), ("child_start_identity", nullable .str view.childIdentity)]

private def runtimeLine (view : RuntimeView) : String :=
  s!"Runtime: run={view.id} mode={view.mode} status={view.status} coverage={view.coverage}"

structure Delivery where
  state : String
  message : Int
  deriving BEq

structure DeliverySample where
  observedNs : Int
  value : Option Delivery

structure Observation where
  fields : Value
  eligibility : String
  degraded : Bool
  geometry : Option (Nat × Nat × Bool) := none

structure Health where
  observation : Option Observation
  delivery : Option Delivery

structure ShowEvidence where
  runtime : Option RuntimeView := none
  diagnostics : Except String (List Value) := .ok []
  probe : Except String Health := .error "runner health unavailable"
  directorBindingVerified : Bool := false
  directorLive : Except String (Option Delivery) := .error "Director health unavailable"
  directorSample : Option DeliverySample := none
  originalDatabase : Option String := none

inductive CreateInterruption where
  | spanStarted | registered | spawned | published | started
  deriving BEq

structure CreateEvidence where
  tentativeDatabase : String
  lockWaitMs : Nat
  layoutLock : Except String Bool
  deferTermination : Except String Unit
  muxExecutable : Except String String
  path : List String
  executableStat : String → Option Backend.ExecutableStat
  preset : String → Except String ByteArray
  readHeight : String → List String → Except String Nat
  beforeProbeMs : Nat
  versionProbe : Backend.ProbeResult
  canonicalDatabase : Except String String
  defaultDatabase : Config.Canonicalization
  artifactsCheck : Except String Unit
  size : Except String (Nat × Nat)
  nonce : Except String String
  creator : Except String String
  registered : Except String Unit
  descriptor : Except String String
  spawnStartsMs : Nat
  spawn : List Multiplexer.HostObservation
  prepared : Except (String × Option String) String
  published : Except String Unit
  started : Except String (Nat × String)
  runtime : Except String RuntimeView
  shutdown : String → Except String Unit
  close : Storage.Pane → Except String Unit
  restore : Storage.Pane → Except String Unit
  remove : String → Except String Unit
  rollback : Except String Unit
  signalMask : Multiplexer.Lock.SignalMask := ⟨0, []⟩
  deferredSignals : List Multiplexer.Lock.Signal := []
  killAt : Option CreateInterruption := none

structure LockAttempt where
  timeMs : Nat
  acquired : Except String Bool
  sameIdentity : Bool

structure DeleteEvidence where
  paneLocks : List LockAttempt
  layoutLock : Except String Nat
  beforeCleanup : Bool
  runStatus : Option String
  liveOwner : Bool
  shutdown : Except String (List String)
  beforeRecovery : Bool
  recovery : Except String Bool
  beforeClose : Bool
  close : Except String Unit
  afterClose : Bool
  finalize : Except String Unit
  restore : Except String Unit

inductive DeleteInterruption where
  | spanStarted | paneClosed | deregistered
  deriving BEq

structure DeletionSignalObservation where
  attempt : Nat
  maskSetup : Option (Except String Unit) := none
  deferredSignals : List Multiplexer.Lock.Signal := []

structure DeleteTermination where
  signalMask : Multiplexer.Lock.SignalMask := ⟨0, []⟩
  deferTermination : Except String Unit := .ok ()
  deferredSignals : List Multiplexer.Lock.Signal := []
  observations : List DeletionSignalObservation := []
  killAt : Option DeleteInterruption := none

structure Evidence where
  create : Option CreateEvidence := none
  delete : Int → Option DeleteEvidence := fun _ => none
  showMember : Int → Option ShowEvidence := fun _ => none
  deleteTermination : Int → DeleteTermination := fun _ => {}

private def need (value : Option α) (detail : String) : Execution α :=
  match value with
  | some value => pure value
  | none => throw (Failure.missingEvidence detail)

private def currentRows : Execution Storage.Rows := return (← get).storage

private def persist (rows : Storage.Rows) (operation : String) : Execution Unit := do
  modify fun state => {state with storage := rows}
  record (.commit operation)

private def active (rows : Storage.Rows) (id : Int) : Execution Broker.MemberRecord := do
  let some member := rows.members.find? (fun row => row.id == id && row.status == "active")
    | throw (Failure.app s!"Member {id} not found")
  let some decoded ← brokerResult (Broker.getMember rows id member.fleet)
    | throw (Failure.app s!"Member {id} not found")
  return decoded

private def nowNs (host : CommonHost) : Execution Int := do
  let truncated ← storageResult (Storage.parseAgeTimestamp host.wallTime.stamp)
  return truncated + Int.ofNat (host.wallTime.nanosecond % 1000)

private def list (host : CommonHost) (inv : Invocation) : Execution Nat := do
  let fleet ← inv.requiredInteger "<FLEET_ID>"
  let rows ← brokerResult (Broker.listMembers (← currentRows) fleet (← nowNs host))
  emit host (roster rows (inv.flag "--json"))
  return 0

private def deliveryRecovery (delivery : Delivery) (database : Option String) : Option String := do
  guard (delivery.message > 0)
  let lookup := s!"cafleet message show {delivery.message} --json" ++
    ((database.map fun url => " --database-url " ++ Formatting.shellWord url).getD "")
  match delivery.state with
  | "accounting_pending" => some ("Restore write access to the original database and rerun this check. " ++
      "The same PTY owner retries recording automatically. Inspect " ++ lookup ++
      " and the pane before submitting the draft or arranging a resend.")
  | "fenced" => some ("Inspect " ++ lookup ++ " and the pane or transcript. End or recover the " ++
      "affected runner or Director session through CAFleet to retire its reservation, then check later " ++
      "queued messages before arranging a resend.")
  | _ => none

private def showOutput (host : CommonHost) (member : Broker.MemberRecord) (observed : ShowEvidence)
    (json : Bool) : Execution Unit := do
  let id := member.member.id
  let record := member.member
  let pane := member.placement
  let mut details := ""
  let mut runtime := Value.null
  let mut delivery := none
  if let some run := observed.runtime then
    unless member.kind == .member do throw (Failure.app "root Director has an ordinary member run")
    request "read runner diagnostics" [toString run.id, "5"]
    let diagnostics ← appResult observed.diagnostics
    let mut probe := "skipped"
    let mut health := none
    let mut error := none
    if ["running", "degraded"].contains run.status then
      request "probe member health" [toString run.id, "1000"]
      match observed.probe with
      | .ok answer =>
        probe := "answered"
        health := answer.observation
        delivery := answer.delivery.map (·, "live")
      | .error cause =>
        probe := "failed"
        error := some cause
    runtime := .obj (runtimeFields run ++ [("observation_probe", .str probe),
      ("observation", nullable Observation.fields health), ("observation_error", nullable .str error),
      ("diagnostics", .arr (diagnostics.take 5))])
    details := "\n" ++ runtimeLine run
    if let some snapshot := health then
      details := details ++ " observation=" ++ snapshot.eligibility ++
        (if snapshot.degraded then " degraded" else "")
      if let some (rows, columns, true) := snapshot.geometry then
        details := details ++ s!" geometry={rows}x{columns} below_minimum"
  else if member.kind == .director && observed.directorBindingVerified then
    request "probe Director delivery" [toString id]
    match observed.directorLive with
    | .ok live => delivery := live.map (·, "live")
    | .error _ =>
      if let some sample := observed.directorSample then
        let now ← nowNs host
        if sample.observedNs <= now && now - sample.observedNs <= 5000000000 then
          delivery := sample.value.map (·, "sampled")
  let mut deliveryJson := Value.null
  if let some (value, source) := delivery then
    if let some recovery := deliveryRecovery value observed.originalDatabase then
      deliveryJson := .obj [("state", .str value.state), ("message_id", number value.message),
        ("source", .str source), ("recovery", .str recovery)]
      details := details ++ s!"\nMessage delivery: state={value.state} message={value.message} source={source}. {recovery}"
  if json then
    emit host (.json (.obj [("member_id", number id), ("name", .str record.name),
      ("description", .str record.description), ("status", .str record.status),
      ("registered_at", .str record.registeredAt), ("kind", .str (role member.kind)),
      ("placement", placement pane), ("runtime", runtime), ("message_delivery", deliveryJson)]))
  else emit host (.text (s!"{id} {record.name} {record.status} window={window pane}" ++ details))

private def showMember (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let rows ← currentRows
  let member ← active rows id
  let observed ← match evidence.showMember id with
    | some result => pure result
    | none =>
      if rows.runs.any (·.member == id) then throw (Failure.missingEvidence s!"run {id}")
      else pure {}
  showOutput host member observed (inv.flag "--json")
  return 0

private def optionText (inv : Invocation) (key : String) := (inv.texts key).head?

private def validated (result : Except String α) : Execution α :=
  match result with
  | .ok value => pure value
  | .error detail =>
    throw (if detail.startsWith "Error: " then {exitCode := 2, diagnostics := detail ++ "\n"}
      else Failure.usage detail)

private def creationTarget (fleet : Storage.Fleet) (director : Storage.Placement)
    (latestOrdinal : Nat) (agent : Backend.Agent) (observed : CreateEvidence) :
    Execution (Broker.PendingPlacement × Broker.WindowAllocation × Multiplexer.Server × Multiplexer.SlotPlacement) := do
  let kind ← appResult (Multiplexer.recorded director.backend)
  let server : Multiplexer.Server := ⟨kind, director.server⟩
  let some directorPane := director.pane | throw (Failure.app "fleet layout is missing its Director window")
  request "scan fleet layout" [toString fleet.id, director.server, director.session]
  let rows ← currentRows
  let members := (rows.members.filter fun row => row.fleet == fleet.id && row.id != fleet.director &&
    row.status == "active").mergeSort (fun left right => left.id <= right.id)
  let mut residents : List Multiplexer.Resident := []
  for member in members do
    let some raw := rows.placements.find? (·.member == member.id) | continue
    let placement ← storageResult (Storage.decodePlacement raw)
    if let some pane := placement.pane then
      let backend ← appResult (Backend.stored placement.agent)
      let side := match placement.side with | .left => Layout.Side.left | .right => .right
      residents := residents ++ [⟨member.id, placement.ordinal.toNat, side, backend,
        some (pane.windowId, pane.windowName, pane.paneId)⟩]
  let choice ← appResult (Multiplexer.choosePlacement fleet.id server
    ⟨director.session, directorPane.windowId, directorPane.paneId⟩ directorPane.windowName latestOrdinal agent
    residents observed.readHeight)
  let side := match choice.side with | .left => Storage.ColumnSide.left | .right => .right
  let allocation := (choice.advanceFrom.map (fun ordinal => Broker.WindowAllocation.new ordinal)).getD .existing
  return (⟨director.session, director.backend, agent.token, choice.ordinal, side⟩, allocation, server, choice)

private def stepResult (operation : String) (args : List String)
    (result : Except String α) : Execution α := do
  request operation args
  appResult result

private def checkInterruption [BEq α] (observed : Option α) (phase : α) : Execution Unit := do
  if observed == some phase then
    request "deliver signal" ["SIGKILL"]
    throw (signalExit .kill)

private def cleanup (operation : String) (args : List String) (result : Except String Unit) :
    Execution (List String) := do
  request operation args
  return match result with
    | .ok _ => []
    | .error cause => [cause]

private def removeDescriptor (observed : CreateEvidence) (descriptor : Option String) :
    Execution (List String) :=
  match descriptor with
  | none => pure []
  | some path => cleanup "remove launch descriptor" [path] (observed.remove path)

private def compensate (observed : CreateEvidence) (id : Int) (descriptor : Option String)
    (pane : Option Storage.Pane) (owner : Option String) (diagnostics : List String)
    (failure : Failure) : Execution α := do
  let mut notes := diagnostics
  if let some owner := owner then
    notes := notes ++ (← cleanup "shutdown owned runner" [owner] (observed.shutdown owner))
  if let some pane := pane then
    let close := (observed.close pane).mapError (fun cause => s!"cleanup failed for pane {pane.paneId}: {cause}")
    notes := notes ++ (← cleanup "close failed launch pane" [pane.windowId, pane.paneId] close)
    notes := notes ++ (← cleanup "restore spawned window" [pane.windowId] (observed.restore pane))
  notes := notes ++ (← removeDescriptor observed descriptor)
  request "rollback member registration" [toString id]
  match observed.rollback with
  | .error cause => notes := notes ++ [cause]
  | .ok _ =>
    match Broker.deregisterMember (← currentRows) id with
    | .error cause => notes := notes ++ [(brokerFailure cause).diagnostics]
    | .ok (rows, true) =>
      let runs := rows.runs.map fun run => if run.member == id then
        {run with payload := run.payload ++ [.text "failed",
          .text (if notes.isEmpty then "complete" else "incomplete")]}
        else run
      persist {rows with runs} "rollback member registration"
    | .ok (_, false) => notes := notes ++ [s!"Member {id} not found during compensation"]
  let diagnostics := failure.diagnostics ++ String.join (notes.map fun note =>
    match Events.diagnosticText note with
    | .ok text => text ++ "\n"
    | .error cause => cause ++ "\n")
  throw {failure with diagnostics}

private def launch (host : CommonHost) (observed : CreateEvidence) (member : Storage.MemberRow)
    (agent : Backend.Agent) (executable canonical nonce : String) (server : Multiplexer.Server)
    (slot : Multiplexer.SlotPlacement)
    (terminalSize : Nat × Nat) (forwarded : Option (String × String)) (prompt : Prompt)
    (mode model effort : Option String) : Execution (Storage.Pane × RuntimeView) := do
  let id := member.id
  let descriptor ← try stepResult "prepare launch descriptor" [toString id] observed.descriptor
    catch failure => compensate observed id none none none [] failure
  let (_, child) ← try
    appResult (Backend.launchArgv agent executable mode model effort (Multiplexer.paneName id member.name) (prompt.render id))
    catch failure => compensate observed id (some descriptor) none none [] failure
  let runner := [host.canonicalExecutable, "--database-url", "sqlite:///" ++ canonical,
    "__member-run", "--descriptor", descriptor]
  let environment := (forwarded.map fun (key, value) => [key, value]).getD []
  request "write native child descriptor" ([descriptor, host.cwd, toString terminalSize.1, toString terminalSize.2,
    nonce] ++ environment ++ child)
  let (spawned, trace) ← match Multiplexer.runOperation observed.spawnStartsMs observed.spawn
      (Multiplexer.spawnPane server 10000 slot.target host.cwd runner id member.name (fun _ => false)) with
    | .ok result => pure result
    | .error cause => throw (Failure.missingEvidence cause)
  for call in trace.requests do request "multiplexer command" call.argv
  for detail in trace.diagnostics do emitStderr (detail ++ "\n").toUTF8
  let created ← match spawned with
    | .ok (pane, window) => pure (⟨window, slot.windowName, pane⟩ : Storage.Pane)
    | .error cause =>
      let notes := match cause.cleanup with
        | some .unknown => ["pane ID unknown; pane cleanup unconfirmed"]
        | some (.closeFailed pane detail) => [s!"cleanup failed for pane {pane}: {detail}"]
        | none | some .closed => []
      compensate observed id (some descriptor) none none notes (Failure.app cause.message)
  checkInterruption observed.killAt .spawned
  request "await prepared" [descriptor, nonce, "10000"]
  let owner ← match observed.prepared with
    | .ok owner => pure owner
    | .error (cause, verifiedOwner) =>
      compensate observed id (some descriptor) (some created) verifiedOwner [] (Failure.app cause)
  try
    let _ ← stepResult "publish placement" [toString id, created.windowId, created.windowName, created.paneId]
      observed.published
    let next ← brokerResult (Broker.publishPlacement (← currentRows) id created)
    persist next "publish placement"
    checkInterruption observed.killAt .published
    let (elapsed, identity) ← stepResult "start and await started" [owner, nonce, "10000"] observed.started
    if elapsed >= 10000 || identity != owner then throw (Failure.app "runner did not start under the prepared identity")
  catch failure =>
    if terminated failure then throw failure
    compensate observed id (some descriptor) (some created) (some owner) [] failure
  let rows ← currentRows
  let runs := rows.runs.map fun run => if run.member == id then
    {run with owner, payload := run.payload ++ [.text "started"]} else run
  persist {rows with runs} "mark member started"
  checkInterruption observed.killAt .started
  let _ ← stepResult "remove launch descriptor" [descriptor] (observed.remove descriptor)
  return (created, ← appResult observed.runtime)

private def create (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let fleetId ← inv.requiredInteger "--fleet-id"
  let rows ← currentRows
  let fleet ← brokerResult (Broker.requireFleet rows fleetId)
  if fleet.deletedAt.isSome then throw (Failure.app s!"fleet {fleetId} is deleted")
  let backend ← match optionText inv "--coding-agent" with
    | some token => appResult (Backend.stored token)
    | none =>
      let _ ← brokerResult (Broker.requireLiveFleet rows fleetId)
      let director ← brokerResult (Broker.directorPlacement rows fleet)
      appResult (Backend.stored director.agent)
  let model := optionText inv "--model"
  let effort := optionText inv "--effort"
  let mode := optionText inv "--permission-mode"
  let _ ← validated (Backend.validateModel backend model)
  let _ ← validated (Backend.effortTokens backend effort)
  let policy ← validated (Backend.policy backend mode)
  let body ← resolveBody host inv "<PROMPT>"
  let observed ← need evidence.create "member creation"
  let locked ← stepResult "acquire fleet layout lock" [observed.tentativeDatabase, toString fleetId, "60000"]
    observed.layoutLock
  unless locked && observed.lockWaitMs < 60000 do
    throw (Failure.app s!"fleet {fleetId} pane layout remained busy for 60 seconds; member was not created.")
  let action : Execution Unit := do
    checkInterruption observed.killAt .spanStarted
    let director ← brokerResult (Broker.directorPlacement (← currentRows) fleet)
    let _ ← stepResult "resolve placement multiplexer" [director.backend, director.server] observed.muxExecutable
    let (config, executable) ← appResult (Backend.available backend policy.resolved
      (host.environment.lookup "HOME") (host.environment.lookup backend.configBackend.variable) observed.path
      observed.executableStat observed.preset)
    let row ← need (rows.fleets.find? (·.id == fleetId)) "fleet ordinal"
    let (target, allocation, server, slot) ← creationTarget fleet director row.lastWindowOrdinal.toNat backend observed
    request "probe native version" (Backend.probeArgv executable ++
      [toString (Backend.probeBudget (10000 - observed.beforeProbeMs))])
    let version ← match Backend.interpretProbe backend observed.versionProbe with
      | .ok version => pure (some version)
      | .error cause =>
        emitStderr (cause ++ "\n").toUTF8
        pure none
    let canonical ← stepResult "read canonical database identity" [observed.tentativeDatabase] observed.canonicalDatabase
    request "canonicalize default database" [observed.defaultDatabase.path]
    let database ← appResult (Config.spawnDatabase host.environment host.release.version canonical observed.defaultDatabase)
    let prompt ← validated (parseSpawnPrompt body fleetId fleet.director backend.token database)
    if database != "default" && !prompt.citesDatabase then
      throw (Failure.app "the fleet database is not the default; the spawn prompt must include {database_url} so the member passes --database-url")
    let _ ← stepResult "validate runtime artifact paths" [canonical] observed.artifactsCheck
    let size ← if host.stdinTerminal then stepResult "read terminal size" [] observed.size else pure (24, 80)
    let nonce ← stepResult "read launch nonce" [] observed.nonce
    let creator ← stepResult "identify creator process" [] observed.creator
    let registration : Broker.MemberRegistration := {
      name := ← inv.requiredText "--name"
      description := ← inv.requiredText "--description"
      stamp := host.wallTime.stamp
      target
      allocation
      generation := nonce
      owner := creator
      intent := [.text "registered", .text canonical, .text policy.resolved,
        (version.map Storage.Value.text).getD .null] }
    let _ ← stepResult "register pending member and run" [toString fleetId, slot.windowName] observed.registered
    let (rows, member) ← brokerResult (Broker.registerMember (← currentRows) fleetId registration)
    persist rows "register pending member and run"
    checkInterruption observed.killAt .registered
    let (_, run) ← launch host observed member backend executable canonical nonce server slot
      size config.override prompt mode model effort
    let memberRecord ← active (← currentRows) member.id
    let pane := memberRecord.placement
    if inv.flag "--json" then
      emit host (.json (.obj [("member_id", number member.id), ("name", .str member.name),
        ("registered_at", .str member.registeredAt), ("placement", placement pane),
        ("runtime", .obj (runtimeFields run))]))
    else emit host (.text (s!"{member.id} {member.name} backend={pane.agent} pane={paneLabel pane} window={window pane}\n" ++ runtimeLine run))
  try
    let _ ← withTerminationSpan observed.signalMask observed.deferTermination observed.deferredSignals action
  catch failure =>
    unless terminated failure do request "release fleet layout lock" [toString fleetId]
    throw failure
  request "release fleet layout lock" [toString fleetId]
  return 0

private def deleteOutput (host : CommonHost) (id : Int) (status : String) (json : Bool) : Execution Nat := do
  emit host (if json then .json (.obj [("member_id", number id), ("pane_status", .str status)])
    else .text s!"Member deleted.\n  member_id: {id}\n  pane_id:   {status}")
  return 0

private def deregister (id : Int) : Execution Unit := do
  let (rows, deleted) ← brokerResult (Broker.deregisterMember (← currentRows) id)
  unless deleted do throw (Failure.app s!"Member {id} not found")
  persist rows "deregister member"

private def requireStable (success : Bool) (stage : String) : Execution Unit := do
  unless success do throw (Failure.app ("member placement or runtime ownership changed " ++ stage))

private def closeMember (member : Broker.MemberRecord) (pane : Storage.Pane)
    (observed : DeleteEvidence) (killAt : Option DeleteInterruption) : Execution Unit := do
  let id := member.member.id
  request "revalidate member before cleanup" [toString id]
  requireStable observed.beforeCleanup "before cleanup"
  if let some status := observed.runStatus then
    if !["exited", "failed", "lost"].contains status && observed.liveOwner then
      let diagnostics ← stepResult "shutdown member runtime" [toString id, "5000"] observed.shutdown
      unless diagnostics.isEmpty do
        throw (Failure.app (s!"member {id} child cleanup remains unconfirmed: " ++
          String.intercalate "; " diagnostics ++ "; inspect with cafleet doctor"))
    request "revalidate member before recovery" [toString id]
    unless observed.beforeRecovery do throw (Failure.app "member runtime ownership changed during cleanup")
    let recovered ← stepResult "recover member runtime" [toString id] observed.recovery
    unless recovered do throw (Failure.app "member recovery remains incomplete; inspect with cafleet doctor")
  request "revalidate member before pane close" [toString id]
  requireStable observed.beforeClose "before pane close"
  let _ ← stepResult "close member pane" [pane.windowId, pane.paneId]
    (observed.close.mapError fun cause => s!"pane {pane.paneId} could not be closed: {cause}. Verify with 'cafleet doctor'.")
  checkInterruption killAt .paneClosed
  request "finalize member deletion" [toString id, "at least 1000ms"]
  requireStable observed.afterClose "after pane close"
  let _ ← appResult (observed.finalize.mapError fun cause => s!"pane {pane.paneId} was closed, but deregister failed: {cause}")
  deregister id
  checkInterruption killAt .deregistered
  request "restore recorded window" [pane.windowId]
  if let .error cause := observed.restore then
    emitStderr s!"Member {id} was deregistered; optional layout restoration failed: {cause}\n".toUTF8

private def rejectDirector (member : Broker.MemberRecord) : Execution Unit := do
  if member.kind == .director then
    throw (Failure.app "cannot deregister the root Director; use 'cafleet fleet delete' instead")

private def closeWithLayout (member : Broker.MemberRecord) (pane : Storage.Pane)
    (observed : DeleteEvidence) (killAt : Option DeleteInterruption) : Execution Unit := do
  request "resolve placement multiplexer" [member.placement.backend, member.placement.server]
  let fleet := member.member.fleet
  let wait ← stepResult "acquire fleet layout lock" [toString fleet, "60000"] observed.layoutLock
  unless wait < 60000 do
    throw (Failure.app s!"fleet {fleet} pane layout remained busy for 60 seconds; member was not deleted.")
  try closeMember member pane observed killAt catch failure =>
    unless terminated failure do request "release fleet layout lock" [toString fleet]
    throw failure
  request "release fleet layout lock" [toString fleet]

private def deletionSpan (termination : DeleteTermination) (index : Nat) (stable : Bool) :
    Except String Unit × List Multiplexer.Lock.Signal :=
  let observed := termination.observations.find? (·.attempt == index)
  ((observed.bind (·.maskSetup)).getD termination.deferTermination,
    (observed.map (·.deferredSignals)).getD [] ++ if stable then termination.deferredSignals else [])

private def deleteConcrete (member : Broker.MemberRecord) (pane : Storage.Pane) (observed : DeleteEvidence)
    (termination : DeleteTermination) : Execution Unit := do
  let id := member.member.id
  let mut next := 0
  let mut mask := termination.signalMask
  for (attempt, index) in observed.paneLocks.zipIdx do
    if attempt.timeMs >= 5000 then break
    unless attempt.timeMs >= next do throw (Failure.missingEvidence "pane lock retry timing")
    let acquired ← stepResult "try pane input lock" [pane.paneId, toString attempt.timeMs, "5000"] attempt.acquired
    if acquired then
      let (setup, signals) := deletionSpan termination index attempt.sameIdentity
      let (done, restored) ← try
        withTerminationSpan mask setup signals do
          checkInterruption termination.killAt .spanStarted
          request "revalidate locked member" [toString id]
          unless attempt.sameIdentity do return false
          rejectDirector member
          closeWithLayout member pane observed termination.killAt
          return true
        catch failure =>
          unless terminated failure do request "release pane input lock" [pane.paneId]
          throw failure
      mask := restored
      request "release pane input lock" [pane.paneId]
      if done then return ()
    next := if acquired then attempt.timeMs else attempt.timeMs + 50
  throw (Failure.app s!"member {id}'s pane input remained busy for 5 seconds; member was not deleted.")

private def delete (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let member ← active (← currentRows) id
  let termination := evidence.deleteTermination id
  match member.placement.pane with
  | none =>
    let (setup, signals) := deletionSpan termination 0 true
    let _ ← withTerminationSpan termination.signalMask setup signals do
      checkInterruption termination.killAt .spanStarted
      request "revalidate pending member" [toString id]
      rejectDirector member
      deregister id
      checkInterruption termination.killAt .deregistered
    deleteOutput host id "(pending — no pane)" (inv.flag "--json")
  | some pane =>
    let observed ← need (evidence.delete id) s!"member deletion {id}"
    deleteConcrete member pane observed termination
    deleteOutput host id (pane.paneId ++ " (killed)") (inv.flag "--json")

def execute (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat :=
  match inv.command with
  | .memberCreate => create host evidence inv
  | .memberDelete => delete host evidence inv
  | .memberList => list host inv
  | .memberShow => showMember host evidence inv
  | _ => throw (Failure.missingEvidence "member lifecycle command")

attribute [spec_entry] parseSpawnPrompt Prompt.render placement roster execute

end Cli.Member
