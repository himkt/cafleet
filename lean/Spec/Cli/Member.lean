import Spec.Cli.Execution
import Spec.Cli.Doctor
import Spec.ControlExchange
import Spec.ControlFrame
import Spec.DirectorStatus
import Spec.Multiplexer

namespace Cli.Member

open Wire (Value)

private def validateSpawnDatabase (database : Option String) : Except String Unit :=
  if database.any (fun url => url.contains '\r' || url.contains '\n') then
    .error "the member startup database URL must fit on one line"
  else .ok ()

def renderSpawnPrompt (body : String) (fleet director member : Int) (agent : String)
    (database : Option String) : Except String String := do
  validateSpawnDatabase database
  let option := database.elim "" (fun url => " --database-url " ++ Formatting.singleQuotedShellWord url)
  let ready := s!"cafleet message send --from-member-id {member} --to-member-id {director} \"ready\""
  return String.intercalate "\n" [
    s!"FLEET ID: {fleet}", s!"DIRECTOR MEMBER ID: {director}", s!"YOUR MEMBER ID: {member}",
    s!"CODING AGENT: {agent}", "DATABASE URL: " ++ database.getD "default",
    "READY COMMAND: " ++ ready ++ option, "", body]

private def number (value : Int) : Value := .num ⟨value, 0⟩
private def nullable (encode : α → Value) : Option α → Value := fun value =>
  (value.map encode).getD .null

private def role : Storage.MemberKind → String
  | .director => "director"
  | .member => "member"

def placement (row : Storage.Placement) : Value :=
  .obj [("backend", .str row.backend), ("mux_session", .str row.session),
    ("mux_window_id", nullable .str (row.pane.map Storage.Pane.windowId)),
    ("mux_window_name", nullable .str (row.pane.map Storage.Pane.windowName)),
    ("window_ordinal", number row.ordinal), ("column_side", .str row.side),
    ("mux_pane_id", nullable .str (row.pane.map Storage.Pane.paneId)),
    ("coding_agent", .str row.agent), ("created_at", .str row.createdAt)]

private def window (row : Storage.Placement) : String :=
  match row.pane with
  | none => "(pending)"
  | some pane =>
    if pane.windowName.toList.any (fun ch =>
      let scalar := ch.toNat
      scalar ≤ 0x1f || (0x7f ≤ scalar && scalar ≤ 0x9f) || scalar == 0x2028 || scalar == 0x2029)
    then Formatting.quoteText pane.windowName else pane.windowName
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
    ("owner_epoch", number view.epoch), ("last_health_at", nullable .str view.lastHealth), ("coverage", .str "tested"),
    ("current_interaction_id", nullable number view.interaction),
    ("unresolved_input_ids", .arr (view.unresolved.map number)), ("owner_kind", .str view.ownerKind),
    ("owner_pid", number view.ownerPid), ("owner_start_identity", .str view.ownerIdentity),
    ("runner_pid", nullable number view.runnerPid), ("runner_start_identity", nullable .str view.runnerIdentity),
    ("child_pid", nullable number view.childPid), ("child_start_identity", nullable .str view.childIdentity)]

private def runtimeLine (view : RuntimeView) : String :=
  s!"Runtime: run={view.id} mode={view.mode} status={view.status}"

structure Delivery where
  state : String
  message : Int
  deriving BEq

structure ShowGeometry where
  rows : Nat
  columns : Nat
  minRows : Nat
  minColumns : Nat
  belowMinimum : Bool

structure Observation where
  visibility : String
  eligibility : String
  degraded : Bool
  diagnostic : Option String := none
  writerDiagnostic : Option String := none
  pendingCount : Nat := 0
  gapCount : Nat := 0
  gapOpenSince : Option String := none
  geometry : Option ShowGeometry := none

structure Health where
  identity : Doctor.MemberIdentity
  runner : Lifecycle.ProcessIdentity
  runnerMatches : Except String Bool := .ok true
  child : Option Lifecycle.ProcessIdentity := none
  childMatches : Except String Bool := .ok true
  observation : Option Observation := none
  delivery : Option Delivery := none
  elapsedMs : Nat := 0

structure ShowRun where
  view : RuntimeView
  identity : Doctor.MemberIdentity

structure ShowEvidence where
  diagnostics : Except String (List Value) := .ok []
  probe : Except String Health := .error "runner health unavailable"
  directorBinding : Except String (Option Doctor.DirectorBinding) := .ok none
  directorProbe : Option Doctor.DirectorProbe := none
  databaseIdentity : Option Lifecycle.DatabaseIdentity := none
  canonicalDefault : Option Config.Canonicalization := none

inductive CreateInterruption where
  | spanStarted | registered | spawned | published | started
  deriving BEq

structure CreateTimes where
  probeFinishedMs : Option Nat := none
  registrationStartsMs : Option Nat := none
  registeredMs : Option Nat := none
  descriptorFinishedMs : Option Nat := none
  preparedMs : Option Nat := none
  publishedMs : Option Nat := none
  startMs : Option Nat := none

structure CreateEvidence where
  tentativeDatabase : String
  lockWaitMs : Nat
  layoutLock : Except String Bool
  deferTermination : Except String Unit
  muxExecutable : Except String String
  path : List String
  executableStat : String → Option Backend.ExecutableStat
  preset : String → Except String ByteArray
  readLayout : String → List String → Except String Multiplexer.LiveLayout
  readContext : String → Except String (Option Multiplexer.Context)
  beforeProbeMs : Nat
  versionProbe : Backend.ProbeResult
  canonicalDatabase : Except String String
  defaultDatabase : Config.Canonicalization
  artifactsCheck : Except String Unit
  size : Except String (Nat × Nat)
  nonce : Except String String
  creator : Except String String
  registered : Except String Lifecycle.Ownership
  descriptor : Except String String
  spawnStartsMs : Nat
  spawn : List Multiplexer.HostObservation
  prepared : Except (String × Option String) Lifecycle.StartupBinding
  published : Except String Unit
  started : Except String (Nat × Lifecycle.StartupBinding × Lifecycle.ProcessIdentity × Lifecycle.ProcessIdentity)
  runtime : Except String RuntimeView
  shutdown : String → Except String Unit
  close : Storage.Pane → List Multiplexer.HostObservation
  restore : Storage.Pane → List Multiplexer.HostObservation
  remove : String → Except String Unit
  rollbackRemove : String → Except String Unit
  rollback : Except String Unit
  signalMask : Multiplexer.Lock.SignalMask := ⟨0, []⟩
  deferredSignals : List Multiplexer.Lock.Signal := []
  killAt : Option CreateInterruption := none
  times : CreateTimes := {}
  layoutRetriesMs : List Nat := []

structure LockAttempt where
  timeMs : Nat
  acquired : Except String Bool

inductive TeardownRead where
  | unchanged
  | fresh (rows : Storage.Rows) (runtime : List Events.State)

structure TeardownReads where
  beforeCleanup : TeardownRead := .unchanged
  beforeRecovery : TeardownRead := .unchanged
  beforeClose : TeardownRead := .unchanged
  afterClose : TeardownRead := .unchanged

inductive TeardownRecovery where
  | recovered (read : TeardownRead)
  | incomplete

structure DeleteTimes where
  layoutStartsMs : Option Nat := none
  cleanupMs : Option Nat := none
  shutdownFinishedMs : Option Nat := none
  recoveryStartsMs : Option Nat := none
  recoveryFinishedMs : Option Nat := none
  closeStartsMs : Option Nat := none
  closeFinishedMs : Option Nat := none
  finalizationStartsMs : Option Nat := none
  finalizationFinishedMs : Option Nat := none
  restoreStartsMs : Option Nat := none
  restoreFinishedMs : Option Nat := none

structure DeleteEvidence where
  paneLocks : List LockAttempt
  layoutLock : Except String Nat
  reads : TeardownReads := {}
  ownerProcess : Except String Lifecycle.ProcessEvidence
  shutdown : Except String (ControlExchange.Shutdown × ControlExchange.Exchange)
  recovery : Except String TeardownRecovery
  close : List Multiplexer.HostObservation
  finalize : Except String Unit
  restore : List Multiplexer.HostObservation
  rechecks : List (Nat × TeardownRead) := []
  times : DeleteTimes := {}

inductive DeleteInterruption where
  | spanStarted | paneClosed | deregistered
  deriving BEq

structure DeleteTermination where
  signalMask : Multiplexer.Lock.SignalMask := ⟨0, []⟩
  deferTermination : Except String Unit := .ok ()
  deferredSignals : List Multiplexer.Lock.Signal := []
  killAt : Option DeleteInterruption := none

structure Evidence where
  create : Option CreateEvidence := none
  delete : Int → Option DeleteEvidence := fun _ => none
  showMember : Int → Option ShowEvidence := fun _ => none
  readRun : Storage.RunIntent → Except String ShowRun := fun _ => .error "recorded run details are unavailable"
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
  let missing := Failure.app s!"Member {id} not found"
  let some member := rows.members.find? (·.id == id) | throw missing
  unless (← storageResult (Storage.memberStatus member.status)) == .active do throw missing
  let some decoded ← brokerResult (Broker.getMember rows id member.fleet)
    | throw missing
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
    Formatting.databaseOption database
  match delivery.state with
  | "accounting_pending" => some ("Restore write access to the original database and rerun this check. " ++
      "The same PTY owner retries recording automatically. Inspect " ++ lookup ++
      " and the pane before submitting the draft or arranging a resend.")
  | "fenced" => some ("Inspect " ++ lookup ++ " and the pane or transcript. End or recover the " ++
      "affected runner or Director session through CAFleet to retire its reservation, then check later " ++
      "queued messages before arranging a resend.")
  | _ => none

private def Observation.value (health : Observation) : Value :=
  .obj [("visibility", .str health.visibility), ("eligibility", .str health.eligibility),
    ("degraded", .bool health.degraded), ("diagnostic", nullable .str health.diagnostic),
    ("writer_diagnostic", nullable .str health.writerDiagnostic),
    ("pending_count", number health.pendingCount), ("gap_count", number health.gapCount),
    ("gap_open_since", nullable .str health.gapOpenSince), ("geometry", nullable (fun size =>
      .obj [("rows", number size.rows), ("columns", number size.columns),
        ("min_rows", number size.minRows), ("min_columns", number size.minColumns),
        ("below_minimum", .bool size.belowMinimum)]) health.geometry)]

private def processGeneration (pid : Option Int) (token : Option String) :
    Except String (Option Lifecycle.ProcessIdentity) :=
  match pid, token with
  | none, none => .ok none
  | some id, some identity =>
    if id > 0 && !identity.isEmpty then .ok (some ⟨id.toNat, identity⟩)
    else .error "invalid stored process generation"
  | _, _ => .error "incomplete stored process generation"

private def validateHealth (backend : String) (run : ShowRun) (answer : Health) : Except String Health := do
  unless answer.elapsedMs < 1000 do throw "runner health deadline exceeded"
  if let some observation := answer.observation then
    unless answer.child.isSome do throw "health observation requires a started child"
    (ControlFrame.healthObservation observation.value).mapError (fun _ => "invalid runner health response")
  let exceptional ← answer.delivery.mapM fun delivery => do
    let state ← match delivery.state with
      | "accounting_pending" => pure Doctor.Exceptional.accountingPending
      | "fenced" => pure Doctor.Exceptional.fenced
      | _ => throw "invalid runner health response"
    pure (Doctor.ExceptionalDelivery.mk state delivery.message)
  let view := run.view
  let expected : Doctor.MemberRun := ⟨run.identity, view.status, backend,
    ⟨view.ownerPid.toNat, view.ownerIdentity⟩,
    ← processGeneration view.runnerPid view.runnerIdentity,
    ← processGeneration view.childPid view.childIdentity⟩
  discard <| Doctor.validateMemberReply expected ⟨answer.identity, answer.runner, answer.runnerMatches,
    answer.child, answer.childMatches, none, exceptional⟩
  return answer

private inductive ObservationProbe where
  | skipped | failed (cause : String) | answered (health : Health)

private def ObservationProbe.label : ObservationProbe → String
  | .skipped => "skipped" | .failed _ => "failed" | .answered _ => "answered"

private def ObservationProbe.observation : ObservationProbe → Option Observation
  | .answered health => health.observation
  | _ => none

private def ObservationProbe.error : ObservationProbe → Option String
  | .failed cause => some cause
  | _ => none

private def ObservationProbe.delivery : ObservationProbe → Option Delivery
  | .answered health => health.delivery
  | _ => none

private def observationSuffix : ObservationProbe → String
  | .skipped => " observation=-"
  | .failed _ => " observation=unavailable"
  | .answered { observation := none, .. } => " observation=pending"
  | .answered { observation := some snapshot, .. } =>
    " observation=" ++ snapshot.eligibility ++ (if snapshot.degraded then " degraded" else "") ++
      ((snapshot.geometry.filter (·.belowMinimum)).map (fun size =>
        s!" geometry={size.rows}x{size.columns} below_minimum")).getD ""

private def matchingRuntime (host : CommonHost) (run : Doctor.MemberIdentity) : List Events.State :=
  host.runtime.filter (fun state =>
    state.run.owner.database == run.database && state.run.owner.runId == run.run.toNat &&
      state.run.memberId == run.member.toNat && state.run.fleetId == run.fleet.toNat &&
      state.run.directorId == run.director.toNat)

private def unresolvedInputs (host : CommonHost) (run : Doctor.MemberIdentity) : List Int :=
  matchingRuntime host run
  |>.flatMap (fun state => state.unresolvedInputIds.map Int.ofNat)
  |>.mergeSort (· ≤ ·)

private def storedShowRun (host : CommonHost) (rows : Storage.Rows) (member : Broker.MemberRecord)
    (evidence : Evidence) : Execution (Option ShowRun) := do
  if member.kind == .director then return none
  let some intent := rows.latestRunIntent member.member.id | return none
  request "read selected member run" [toString intent.member, intent.generation]
  let run ← appResult (evidence.readRun intent)
  let identity := run.identity
  let view := run.view
  let fleet ← brokerResult (Broker.requireLiveFleet rows member.member.fleet)
  let owner ← appResult (processGeneration (some view.ownerPid) (some view.ownerIdentity))
  let some owner := owner | throw (Failure.app "selected member run identity changed")
  appResult (Doctor.validateRunIntent fleet intent identity owner)
  unless identity.run == view.id && identity.ownerEpoch == view.epoch do
    throw (Failure.app "selected member run identity changed")
  let openIds := ((matchingRuntime host identity).flatMap Events.State.openInteractionIds).map Int.ofNat
  let interaction ← match openIds with
    | [] => pure none
    | [id] => pure (some id)
    | _ => throw (Failure.app "multiple open interactions for the selected member run")
  unless view.interaction.isNone || view.interaction == interaction do
    throw (Failure.app "current interaction differs from the selected member run")
  return some {run with view := {view with interaction, unresolved := unresolvedInputs host identity}}

private def originalDatabase (host : CommonHost) (observed : ShowEvidence) (explicit : Option String)
    (canonical : String) : Option String := do
  let explicit ← explicit
  let defaultPath := match observed.canonicalDefault with
    | some reply => (Config.compareDefault host.environment host.release.version canonical reply).toOption
    | none => (Config.defaultPath host.environment host.release.version).toOption.map fun path =>
        if path == canonical then none else some path
  if defaultPath == some none then none else some explicit

private def directorStatus (reading : Doctor.DirectorDelivery) : Except String DirectorStatus.Delivery := do
  let state ← match reading.state with
    | "ready" => pure DirectorStatus.DeliveryState.ready
    | "held" => pure DirectorStatus.DeliveryState.held
    | "unavailable" => pure DirectorStatus.DeliveryState.unavailable
    | _ => throw "invalid Director delivery state"
  DirectorStatus.validateDelivery ⟨state, reading.reason, reading.message⟩

private def directorDelivery (host : CommonHost) (member : Broker.MemberRecord) (observed : ShowEvidence) :
    Execution (Option (Delivery × String × String)) := do
  let some pane := member.placement.pane | return none
  let some binding ← appResult observed.directorBinding | return none
  let placement := member.placement
  let owner := binding.identity
  unless observed.databaseIdentity == some owner.database && owner.director == member.member.id &&
      owner.fleet == member.member.fleet && binding.agent == placement.agent && binding.mux == placement.backend &&
      binding.server == placement.server && binding.muxSession == placement.session &&
      binding.window == pane.windowId && binding.pane == pane.paneId do return none
  let sample ← match binding.observedAt, binding.sampled with
    | none, none => pure none
    | some stamp, some value =>
      let sample ← appResult (directorStatus value)
      let fresh ← storageResult (DirectorStatus.freshAt (← nowNs host) stamp)
      pure (if fresh then some (sample, "sampled") else none)
    | _, _ => throw (Failure.app "incomplete stored Director delivery sample")
  let some probe := observed.directorProbe | return none
  request "Director runner generation liveness" [toString owner.runner.pid, owner.runner.started]
  unless probe.runnerAlive.toOption == some true do return none
  request "Director native generation liveness" [toString owner.native.pid, owner.native.started]
  unless probe.nativeAlive.toOption == some true do return none
  request "Director delivery status within 150 ms" [toString owner.fleet, owner.session]
  let current := do
    let (identity, value) ← probe.live.result.toOption
    guard (identity == owner && probe.live.started ≤ probe.live.finished &&
      probe.live.finished - probe.live.started < 150000000)
    let valid ← (directorStatus value).toOption
    return (valid, "live")
  return do
    let (value, source) ← current.or sample
    guard (["accounting_pending", "fenced"].contains value.reason)
    let id ← value.message
    return (⟨value.reason, id⟩, source, owner.database.canonicalPath)

private def diagnosticFields (runId : Nat) (value : Value) : Except String Events.StoredDiagnostic := do
  let .obj fields := value | throw "invalid stored runner diagnostic"
  let string (key : String) : Except String String := match fields.lookup key with
    | some (.str text) => pure text
    | _ => throw s!"invalid stored value for member_runner_diagnostics.{key}"
  let positive (key : String) : Except String Nat := match fields.lookup key with
    | some (.num n) =>
      if n.exponent == 0 && n.mantissa > 0 && n.mantissa < 2 ^ 63 then pure n.mantissa.toNat
      else throw s!"invalid stored value for member_runner_diagnostics.{key}"
    | _ => throw s!"invalid stored value for member_runner_diagnostics.{key}"
  let id ← positive "diagnostic_id"
  let source ← string "source"
  unless ["event_writer", "observation", "deferred_input", "queue_housekeeping", "preview_sweep",
      "input_result", "permission_answer", "shutdown"].contains source do
    throw "invalid stored value for member_runner_diagnostics.source"
  return ⟨id, runId, ⟨source, ← string "message", ← positive "count", ← string "first_at", ← string "last_at"⟩⟩

private def recentDiagnostics (runId : Nat) (values : List Value) : Except String (List Value) := do
  let rows ← values.mapM (diagnosticFields runId)
  let ranked := rows.mergeSort (fun a b =>
    a.item.lastAt > b.item.lastAt || (a.item.lastAt == b.item.lastAt && a.id >= b.id))
  return (ranked.take 5).map fun row =>
    let item := row.item
    .obj [("source", .str item.source), ("message", .str item.message),
      ("first_at", .str item.firstAt), ("last_at", .str item.lastAt), ("count", number item.count)]

private def showOutput (host : CommonHost) (member : Broker.MemberRecord) (run : Option ShowRun)
    (observed : ShowEvidence) (explicit : Option String) (json : Bool) : Execution Unit := do
  let id := member.member.id
  let record := member.member
  let pane := member.placement
  let mut details := ""
  let mut runtime := Value.null
  let mut delivery := none
  if let some entry := run then
    let view := entry.view
    request "read runner diagnostics" [toString view.id, "5"]
    let diagnostics ← appResult (observed.diagnostics >>= recentDiagnostics view.id.toNat)
    let probe : ObservationProbe ← if ["running", "degraded"].contains view.status then do
      request "probe member health" [toString view.id, "1000"]
      pure (match observed.probe >>= validateHealth pane.agent entry with
        | .ok answer => .answered answer
        | .error cause => .failed cause)
      else pure .skipped
    delivery := probe.delivery.map (·, "live", entry.identity.database.canonicalPath)
    runtime := .obj (runtimeFields view ++ [("observation_probe", .str probe.label),
      ("observation", nullable Observation.value probe.observation), ("observation_error", nullable .str probe.error),
      ("diagnostics", .arr diagnostics)])
    details := "\n" ++ runtimeLine view ++ observationSuffix probe
  else if member.kind == .director then
    delivery ← directorDelivery host member observed
  let mut deliveryJson := Value.null
  if let some (value, source, canonical) := delivery then
    if let some recovery := deliveryRecovery value (originalDatabase host observed explicit canonical) then
      deliveryJson := .obj [("state", .str value.state), ("message_id", number value.message),
        ("source", .str source), ("recovery", .str recovery)]
      details := details ++ s!"\nMessage delivery: state={value.state} message={value.message} source={source}. {recovery}"
  if json then
    emit host (.json (.obj [("member_id", number id), ("name", .str record.name),
      ("description", .str record.description), ("status", .str record.status), ("registered_at", .str record.registeredAt), ("kind", .str (role member.kind)),
      ("placement", placement pane), ("runtime", runtime), ("message_delivery", deliveryJson)]))
  else emit host (.text (s!"{id} {record.name} window={window pane}" ++ details))

@[spec_entry] def showMember (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let rows ← currentRows
  let member ← active rows id
  let run ← storedShowRun host rows member evidence
  let observed := (evidence.showMember id).getD {}
  showOutput host member run observed inv.databaseUrl (inv.flag "--json")
  return 0

private def optionText (inv : Invocation) (key : String) := (inv.texts key).head?

private def validated (result : Except String α) : Execution α :=
  match result with
  | .ok value => pure value
  | .error detail =>
    throw (if detail.startsWith "Error: " then {exitCode := 2, diagnostics := detail ++ "\n"}
      else Failure.usage detail)

private def creationTarget (fleet : Storage.Fleet) (director : Storage.Placement)
    (latestOrdinal : Nat) (agent : Backend.Agent) (observed : CreateEvidence) (database : Option String) :
    Execution (Broker.PendingPlacement × Broker.WindowAllocation × Multiplexer.Server × Multiplexer.SlotPlacement) := do
  let kind ← appResult (Multiplexer.recorded director.backend)
  let server : Multiplexer.Server := ⟨kind, director.server⟩
  let some directorPane := director.pane | throw (Failure.app "fleet layout is missing its Director window")
  request "scan fleet layout" [toString fleet.id, director.server, director.session]
  let rows ← currentRows
  let members := (rows.members.filter fun row => row.fleet == fleet.id && row.id != fleet.director &&
    row.status == "active").mergeSort (fun left right => left.id <= right.id)
  let residents : List Multiplexer.Resident ← members.filterMapM fun member => do
    let some raw := rows.placements.find? (·.member == member.id) |
      throw (Failure.app s!"active member {member.id} has no placement; inspect with 'cafleet doctor'")
    let placement ← storageResult (Storage.decodePlacement member raw)
    let some pane := placement.pane | return none
    unless placement.backend == director.backend && placement.server == director.server &&
        0 ≤ placement.ordinal && placement.ordinal ≤ latestOrdinal do
      throw (Failure.app s!"window {pane.windowId} has an invalid registered placement for member {member.id}; inspect with 'cafleet doctor'")
    return some ⟨member.id, placement.ordinal.toNat, ⟨placement.session, pane.windowId, pane.paneId⟩,
      pane.windowName⟩
  let choice ← appResult (Multiplexer.choosePlacement fleet.id server
    ⟨director.session, directorPane.windowId, directorPane.paneId⟩ directorPane.windowName latestOrdinal
    residents observed.readLayout observed.readContext database)
  let allocation := (choice.advanceFrom.map (fun ordinal => Broker.WindowAllocation.new ordinal)).getD .existing
  return (⟨director.session, director.backend, agent.token, choice.ordinal,
    if choice.side == .left then "left" else "right"⟩, allocation, server, choice)

def survivingWindow (fleet removed : Int) (placement : Storage.Placement) (pane : Storage.Pane)
    (rows : Storage.Rows) : Except String Multiplexer.ManagedWindow := do
  let members := rows.members.filter fun member =>
    member.fleet == fleet && member.id != removed && member.status == "active"
  let pins ← members.filterMapM fun member => do
    let raw ← Backend.orError (rows.placements.find? (·.member == member.id))
      s!"active member {member.id} has no placement"
    let bound ← (Storage.decodePlacement member raw).mapError fun cause =>
      (storageFailure cause).diagnostics
    let some target := bound.pane | return none
    if bound.ordinal != placement.ordinal && target.windowId != pane.windowId then return none
    unless target.windowId == pane.windowId && bound.ordinal == placement.ordinal &&
        bound.session == placement.session && bound.backend == placement.backend &&
        bound.server == placement.server do
      throw s!"window {pane.windowId} disagrees with the registered placement of member {member.id}"
    return some (member.id, target.paneId)
  let fleetRow ← Backend.orError (rows.fleets.find? (·.id == fleet))
    s!"window {pane.windowId} has no registered fleet {fleet}"
  let director ← Backend.orError fleetRow.director
    s!"window {pane.windowId} has no registered Director"
  return ⟨placement.session, pane.windowId, pane.windowName, placement.ordinal.toNat,
    pins.map Prod.snd, pins.lookup director, "Restore supported geometry, then retry"⟩

private def stepResult (operation : String) (args : List String)
    (result : Except String α) : Execution α := do
  request operation args
  appResult result

private def clockSample (previous : Nat) (atMs : Option Nat) (stage : String) : Execution Nat := do
  let now := atMs.getD previous
  unless previous ≤ now do throw (Failure.missingEvidence s!"monotonic time at {stage}")
  return now

private def withinDeadline (now deadline : Nat) : Execution Unit := do
  if now ≥ deadline then throw (Failure.app "operation exceeded its deadline")

private def phaseTime (previous deadline : Nat) (atMs : Option Nat)
    (stage : String) : Execution Nat := do
  let now ← clockSample previous atMs stage
  withinDeadline now deadline
  return now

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
  | some path => cleanup "remove launch descriptor" [path] (observed.rollbackRemove path)

private def rollbackPane (server : Multiplexer.Server) (slot : Multiplexer.SlotPlacement)
    (observed : CreateEvidence) (pane : Storage.Pane) : Execution (List String) := do
  let window : Except String Multiplexer.ManagedWindow := match slot.managed, slot.target with
    | some window, _ => .ok window
    | none, .newWindow session _ => .ok ⟨session, pane.windowId, slot.windowName, slot.ordinal,
        [], none, "Inspect the window and retry"⟩
    | none, .column .. => .error "spawned window has inconsistent managed placement"
  request "close failed launch pane" [pane.windowId, pane.paneId]
  let closed := window >>= fun placement =>
    Multiplexer.runOperation observed.spawnStartsMs (observed.close pane)
      (Multiplexer.closeOwnedPane server none ⟨placement.session, pane.windowId, pane.paneId⟩
        (fun _ => false))
  match closed with
  | .error cause => return [cause]
  | .ok (result, trace) =>
    for call in trace.requests do request "multiplexer command" call.argv
    if let .error cause := result then
      return trace.diagnostics ++ [s!"cleanup failed for pane {pane.paneId}: {cause.render}"]
    request "restore spawned window" [pane.windowId]
    let restored := window >>= fun placement =>
      Multiplexer.runOperation trace.now (observed.restore pane)
        (Multiplexer.restoreWindow server none placement (fun _ => false))
    match restored with
    | .error cause => return trace.diagnostics ++ [cause]
    | .ok (result, restoredTrace) =>
      for call in restoredTrace.requests do request "multiplexer command" call.argv
      let notices := trace.diagnostics ++ restoredTrace.diagnostics
      return match result with
      | .ok () => notices
      | .error cause => notices ++ [cause.render]

private def compensate (observed : CreateEvidence) (server : Multiplexer.Server)
    (slot : Multiplexer.SlotPlacement) (id : Int) (nonce : String) (descriptor : Option String)
    (pane : Option Storage.Pane) (owner : Option String) (diagnostics : List String)
    (failure : Failure) : Execution α := do
  let mut notes := diagnostics
  if let some owner := owner then
    notes := notes ++ (← cleanup "shutdown owned runner" [owner] (observed.shutdown owner))
  if let some pane := pane then
    notes := notes ++ (← rollbackPane server slot observed pane)
  notes := notes ++ (← removeDescriptor observed descriptor)
  request "rollback member registration" [toString id]
  match observed.rollback with
  | .error cause => notes := notes ++ [cause]
  | .ok _ =>
    match Broker.deregisterMember (← currentRows) id with
    | .error cause => notes := notes ++ [(brokerFailure cause).diagnostics]
    | .ok (rows, true) =>
      let runs := rows.runs.map fun run => if run.member == id && run.generation == nonce then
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

private def creationDeadline : Nat := 10000

private def launch (host : CommonHost) (observed : CreateEvidence) (member : Storage.MemberRow)
    (agent : Backend.Agent) (executable canonical nonce : String) (server : Multiplexer.Server)
    (slot : Multiplexer.SlotPlacement)
    (terminalSize : Nat × Nat) (forwarded : Option (String × String))
    (director : Int) (database : Option String) (body : String)
    (mode model effort : Option String) (registrationStarted : Nat) (allocated : Lifecycle.Ownership) :
    Execution (List String) := do
  let id := member.id
  let deadline := creationDeadline
  let times := observed.times
  let (registered, child, descriptor) ← try
    let registered ← phaseTime registrationStarted deadline times.registeredMs "member registration result"
    let rows ← currentRows
    let some intent := rows.latestRunIntent id | throw (Failure.missingEvidence "registered startup run")
    unless allocated.database.canonicalPath == canonical && allocated.runId > 0 && allocated.epoch == 1 &&
        allocated.kind == .creator && allocated.nonce == nonce && allocated.process.started == intent.owner do
      throw (Failure.app "allocated creator run differs from the registered launch intent")
    let prompt ← appResult (renderSpawnPrompt body member.fleet director id agent.token database)
    let (_, child) ← appResult (Backend.launchArgv agent executable mode model effort
      (Multiplexer.paneName id member.name) prompt)
    appResult (Lifecycle.validateChildInvocation child host.cwd forwarded.toList)
    unless 0 < terminalSize.1 && terminalSize.1 ≤ 65535 && 0 < terminalSize.2 && terminalSize.2 ≤ 65535 do
      throw (Failure.app "terminal dimensions must be positive")
    let descriptor ← stepResult "prepare launch descriptor" [toString id] observed.descriptor
    pure (registered, child, descriptor)
    catch failure => compensate observed server slot id nonce none none none [] failure
  let spawnStarted ← try
    let descriptorReady ← phaseTime registered deadline times.descriptorFinishedMs "launch descriptor"
    phaseTime descriptorReady deadline (some observed.spawnStartsMs) "member pane spawn"
    catch failure => compensate observed server slot id nonce (some descriptor) none none [] failure
  let runner := [host.canonicalExecutable, "--database-url", "sqlite:///" ++ canonical,
    "__member-run", "--descriptor", descriptor]
  let environment := (forwarded.map fun (key, value) => [key, value]).getD []
  request "write native child descriptor" ([descriptor, host.cwd, toString terminalSize.1, toString terminalSize.2,
    nonce] ++ environment ++ child)
  let (spawned, trace) ← match Multiplexer.runOperation spawnStarted observed.spawn
      (Multiplexer.spawnPane server deadline slot host.cwd runner id member.name (fun _ => false)) with
    | .ok result => pure result
    | .error cause => throw (Failure.missingEvidence cause)
  for call in trace.requests do request "multiplexer command" call.argv
  let withDiagnostics := fun (failure : Failure) =>
    {failure with diagnostics := failure.diagnostics ++ String.join (trace.diagnostics.map (· ++ "\n"))}
  let created ← match spawned with
    | .ok (pane, window) => pure (⟨window, slot.windowName, pane⟩ : Storage.Pane)
    | .error cause =>
      let notes := match cause.cleanup with
        | some .unknown => ["pane ID unknown; pane cleanup unconfirmed"]
        | some (.closeFailed pane detail) => [s!"cleanup failed for pane {pane}: {detail}"]
        | none | some .closed | some (.restorationFailed ..) => []
      let primary := match cause.cleanup with
        | some (.restorationFailed ..) => cause.render
        | _ => cause.message
      compensate observed server slot id nonce (some descriptor) none none notes
        (withDiagnostics (Failure.app primary))
  checkInterruption observed.killAt .spawned
  try withinDeadline trace.now deadline catch failure =>
    compensate observed server slot id nonce (some descriptor) (some created) none [] (withDiagnostics failure)
  request "await prepared" [descriptor, nonce, toString (deadline - trace.now)]
  let binding ← match observed.prepared with
    | .ok binding => pure binding
    | .error (cause, verifiedOwner) =>
      compensate observed server slot id nonce (some descriptor) (some created) verifiedOwner []
        (withDiagnostics (Failure.app cause))
  try appResult (Lifecycle.checkPrepared allocated created.paneId binding) catch failure =>
    compensate observed server slot id nonce (some descriptor) (some created) none [] (withDiagnostics failure)
  let owner := binding.owner.process.started
  try
    let rows ← currentRows
    let runs := rows.runs.map fun run => if run.member == id && run.generation == nonce then
      {run with owner} else run
    persist {rows with runs} "transfer creator ownership to runner"
    let prepared ← phaseTime trace.now deadline times.preparedMs "prepared runner reply"
    let _ ← stepResult "publish placement" [toString id, created.windowId, created.windowName, created.paneId]
      observed.published
    let next ← brokerResult (Broker.publishPlacement (← currentRows) id created)
    persist next "publish placement"
    checkInterruption observed.killAt .published
    let published ← phaseTime prepared deadline times.publishedMs "placement publication result"
    let start ← phaseTime published deadline times.startMs "runner start"
    let (elapsed, reply, child, committed) ← stepResult "start and await started"
      [owner, nonce, toString (deadline - start)] observed.started
    withinDeadline (start + elapsed) deadline
    appResult (Lifecycle.checkStarted binding reply child committed)
    let rows ← currentRows
    let runs := rows.runs.map fun run => if run.member == id && run.generation == nonce then
      {run with payload := run.payload ++ [.text "started", .integer (Int.ofNat child.pid),
        .text child.started]} else run
    persist {rows with runs} "mark member started"
    checkInterruption observed.killAt .started
    let _ ← stepResult "remove launch descriptor" [descriptor] (observed.remove descriptor)
  catch failure =>
    if terminated failure then throw failure
    compensate observed server slot id nonce (some descriptor) (some created) (some owner) []
      (withDiagnostics failure)
  return trace.diagnostics

structure LaunchIntent where
  database : String
  policy : Backend.LaunchPolicy
  nativeVersion : Option String

@[spec_entry] def LaunchIntent.encode (intent : LaunchIntent) : List Storage.Value :=
  let optionalText := fun value : Option String => (value.map Storage.Value.text).getD .null
  [.text "registered", .text intent.database, .text intent.policy.resolved,
    optionalText intent.nativeVersion, optionalText intent.policy.requested]

@[spec_entry] def create (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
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
  let lockArgs := [observed.tentativeDatabase, toString fleetId, "60000"]
  let lockTimeout := Failure.app s!"fleet {fleetId} pane layout remained busy for 60 seconds; member was not created."
  request "acquire fleet layout lock" lockArgs
  let mut previous := 0
  for retry in observed.layoutRetriesMs do
    if 60000 ≤ retry then throw lockTimeout
    unless previous ≤ retry && retry ≤ observed.lockWaitMs do
      throw (Failure.missingEvidence "fleet layout retry before acquisition")
    request "retry fleet layout lock" lockArgs
    previous := retry
  unless (← appResult observed.layoutLock) && observed.lockWaitMs < 60000 do throw lockTimeout
  let action : Execution (List String × Except Failure Storage.MemberRow) := do
    checkInterruption observed.killAt .spanStarted
    let lockedRows ← currentRows
    let fleet ← brokerResult (Broker.requireLiveFleet lockedRows fleetId)
    let director ← brokerResult (Broker.directorPlacement lockedRows fleet)
    let _ ← stepResult "resolve placement multiplexer" [director.backend, director.server] observed.muxExecutable
    let (config, executable) ← appResult (Backend.available backend policy.resolved
      (host.environment.lookup "HOME") (host.environment.lookup backend.configBackend.variable) observed.path
      observed.executableStat observed.preset)
    let row ← need (lockedRows.fleets.find? (·.id == fleetId)) "fleet ordinal"
    let (target, allocation, server, slot) ← creationTarget fleet director row.lastWindowOrdinal.toNat backend observed inv.databaseUrl
    let deadline := creationDeadline
    let probeStart ← phaseTime 0 deadline (some observed.beforeProbeMs) "native version probe"
    let probeBudget := Backend.probeBudget (deadline - probeStart)
    request "probe native version" (Backend.probeArgv executable ++ [toString probeBudget])
    let impliedFinish := match observed.versionProbe with
      | .runningAtDeadline | .pipesOpenAtDeadline => probeStart + probeBudget
      | _ => probeStart
    let probeFinished ← clockSample impliedFinish observed.times.probeFinishedMs "native version probe result"
    unless probeFinished ≤ probeStart + probeBudget do
      throw (Failure.missingEvidence "native version probe result within its bound")
    let (version, warning) := match Backend.interpretProbe backend observed.versionProbe with
      | .ok version => (some version, none)
      | .error cause => (none, some cause)
    try
      let canonical ← stepResult "read canonical database identity" [observed.tentativeDatabase] observed.canonicalDatabase
      request "canonicalize default database" [observed.defaultDatabase.path]
      let database ← appResult (Config.compareDefault host.environment host.release.version canonical observed.defaultDatabase)
      appResult (validateSpawnDatabase database)
      let _ ← stepResult "validate runtime artifact paths" [canonical] observed.artifactsCheck
      let size ← if host.stdinTerminal then stepResult "read terminal size" [] observed.size else pure (24, 80)
      let nonce ← stepResult "read launch nonce" [] observed.nonce
      let creator ← stepResult "identify creator process" [] observed.creator
      let registration : Broker.MemberRegistration := {
        description := (optionText inv "--description").getD ""
        name := ← inv.requiredText "--name"
        stamp := host.wallTime.stamp
        target
        allocation
        generation := nonce
        owner := creator
        intent := (⟨canonical, policy, version⟩ : LaunchIntent).encode }
      let registrationStarted ← phaseTime probeFinished deadline observed.times.registrationStartsMs
        "member registration"
      let allocated ← stepResult "register pending member and run" [toString fleetId, slot.windowName]
        observed.registered
      let (rows, member) ← brokerResult (Broker.registerMember (← currentRows) fleetId registration)
      persist rows "register pending member and run"
      checkInterruption observed.killAt .registered
      let diagnostics ← launch host observed member backend executable canonical nonce server slot
        size config.override fleet.director database body mode model effort registrationStarted allocated
      return (warning.toList ++ diagnostics, .ok member)
    catch failure =>
      if terminated failure then throw failure
      return (warning.toList, .error failure)
  let release := request "release fleet layout lock" [toString fleetId]
  let span ← try beginTerminationSpan observed.signalMask observed.deferTermination catch failure =>
    release
    throw failure
  let (warnings, result) ← try action catch failure =>
    unless terminated failure do
      release
      let _ ← restoreTermination span observed.deferredSignals
    throw failure
  release
  let _ ← restoreTermination span observed.deferredSignals
  for warning in warnings do emitStderr (warning ++ "\n").toUTF8
  let member ← liftExcept result
  let run ← appResult observed.runtime
  let memberRecord ← active (← currentRows) member.id
  let pane := memberRecord.placement
  if inv.flag "--json" then
    emit host (.json (.obj [("member_id", number member.id), ("name", .str member.name),
      ("description", .str member.description), ("status", .str member.status),
      ("registered_at", .str member.registeredAt), ("placement", placement pane),
      ("runtime", .obj (runtimeFields run))]))
  else emit host (.text (s!"{member.id} {member.name} backend={pane.agent} pane={paneLabel pane} window={window pane}\n" ++ runtimeLine run))
  return 0

private def deleteOutput (host : CommonHost) (id : Int) (status : String) (json : Bool) : Execution Nat := do
  emit host (if json then .json (.obj [("member_id", number id), ("pane_status", .str status)])
    else .text s!"Member deleted.\n  member_id: {id}\n  pane_id:   {status}")
  return 0

private def deregister (id : Int) : Execution Unit := do
  let (rows, deleted) ← brokerResult (Broker.deregisterMember (← currentRows) id)
  unless deleted do throw (Failure.app s!"Member {id} not found")
  persist rows "deregister member"

private def selectedDeletionRun (member : Broker.MemberRecord) : Execution (Option Events.Run) := do
  let id := member.member.id
  let rows ← currentRows
  let runtime := (← get).runtime.filterMap fun current =>
    if Int.ofNat current.run.memberId == id then some current.run else none
  let some intent := rows.latestRunIntent id | do
    unless runtime.isEmpty do
      throw (Failure.app "member runtime is missing from the locked registry")
    return none
  let fleet ← brokerResult (Broker.requireLiveFleet rows member.member.fleet)
  let matching := runtime.filter fun run =>
    Int.ofNat run.fleetId == fleet.id && Int.ofNat run.directorId == fleet.director &&
      run.backend == member.placement.agent && run.owner.nonce == intent.generation &&
      run.owner.process.started == intent.owner && run.owner.runId > 0 && run.owner.epoch > 0
  let [run] := matching | throw (Failure.app "could not verify the registered member runtime")
  if let .text "registered" :: .text database :: _ := intent.payload then
    unless run.owner.database.canonicalPath == database do
      throw (Failure.app "registered member runtime database changed")
  return some run

structure DeletionTarget where
  member : Broker.MemberRecord
  run : Option Events.Run

def deletionTarget (id : Int) : Execution DeletionTarget := do
  let member ← active (← currentRows) id
  return ⟨member, ← selectedDeletionRun member⟩

def TeardownRead.apply : TeardownRead → Execution Unit
  | .unchanged => pure ()
  | .fresh rows runtime => modify fun current => {current with storage := rows, runtime}

private def sameRunIdentity (expected current : Events.Run) : Bool :=
  expected.owner == current.owner && expected.memberId == current.memberId &&
    expected.fleetId == current.fleetId && expected.directorId == current.directorId &&
    expected.backend == current.backend

def DeletionTarget.matches (expected current : DeletionTarget) : Bool :=
  expected.member.member.id == current.member.member.id &&
    expected.member.member.fleet == current.member.member.fleet &&
    expected.member.kind == current.member.kind && expected.member.placement == current.member.placement &&
    match expected.run, current.run with
    | none, none => true
    | some expected, some current => sameRunIdentity expected current
    | _, _ => false

def DeletionTarget.revalidate (target : DeletionTarget) (read : TeardownRead)
    (stage : String) : Execution DeletionTarget := do
  read.apply
  let fresh ← deletionTarget target.member.member.id
  unless target.matches fresh do
    throw (Failure.app ("member placement or runtime ownership changed " ++ stage))
  return fresh

def DeletionTarget.revalidateClosedPane (target : DeletionTarget) (read : TeardownRead)
    (pane : String) : Execution Unit := do
  try
    let _ ← target.revalidate read "after pane close"
  catch failure =>
    let cause := (failure.diagnostics.drop 7).trimAscii.toString
    throw (Failure.app s!"pane {pane} was closed, but deregister failed: {cause}")

def liveDeletionOwner (run : Events.Run) (process : Except String Lifecycle.ProcessEvidence) :
    Execution Bool := do
  if run.status.terminal then return false
  request "verify runtime owner" [toString run.memberId]
  return Lifecycle.maySignal run.owner.process (← appResult process) true

def recoverDeletionTarget (target : DeletionTarget) (recovery : TeardownRecovery) :
    Execution DeletionTarget := do
  let .recovered read := recovery |
    throw (Failure.app "member recovery remains incomplete; inspect with cafleet doctor")
  read.apply
  let recovered ← deletionTarget target.member.member.id
  let (some expected, some current) := (target.run, recovered.run) |
    throw (Failure.app "recovery completion does not match the pinned deletion target")
  let owner := current.owner
  let updatedOwner := {expected.owner with epoch := owner.epoch, kind := owner.kind, process := owner.process}
  unless current.status.terminal &&
      sameRunIdentity {expected with owner := updatedOwner} current &&
      (owner == expected.owner || (owner.epoch == expected.owner.epoch + 1 && owner.kind == .reconciler)) &&
      ({target with run := some current}).matches recovered do
    throw (Failure.app "recovery completion does not match the pinned deletion target")
  return recovered

private def shutdownMember (selected : Events.Run) (id : Int) (observed : DeleteEvidence)
    (now deadline : Nat) : Execution Nat := do
  let (service, exchange) ← stepResult "shutdown member runtime" [toString id, toString (deadline - now)]
    observed.shutdown
  let wire := exchange.conversation
  let since := now * 1000000
  unless wire.originalDeadline == deadline * 1000000 && since ≤ wire.firstHeaderAt &&
      exchange.client.all (fun sample => since ≤ sample.atNs) do
    throw (Failure.app "member shutdown exchange differs from the pinned deletion deadline")
  let outcome ← appResult (ControlExchange.checkShutdown selected service exchange)
  let finished ← phaseTime (wire.repliedAt / 1000000) deadline observed.times.shutdownFinishedMs
    "runtime shutdown reply"
  match outcome.cleanupState with
  | .complete => return finished
  | .incomplete =>
    throw (Failure.app (s!"member {id} child cleanup remains unconfirmed: " ++
      String.intercalate "; " outcome.diagnostics ++ "; inspect with cafleet doctor"))

private def closeMember (target : DeletionTarget) (pane : Storage.Pane)
    (observed : DeleteEvidence) (killAt : Option DeleteInterruption)
    (started deadline : Nat) :
    Execution (Option String) := do
  let id := target.member.member.id
  let times := observed.times
  let mut now ← phaseTime started deadline times.cleanupMs "member cleanup"
  request "revalidate member before cleanup" [toString id]
  let mut pinned ← target.revalidate observed.reads.beforeCleanup "before cleanup"
  if let some selected := pinned.run then
    if ← liveDeletionOwner selected observed.ownerProcess then
      now ← shutdownMember selected id observed now deadline
    now ← phaseTime now deadline times.recoveryStartsMs "runtime recovery"
    request "revalidate member before recovery" [toString id]
    pinned ← pinned.revalidate observed.reads.beforeRecovery "during cleanup"
    let recovered ← stepResult "recover member runtime" [toString id, toString (deadline - now)] observed.recovery
    now ← phaseTime now deadline times.recoveryFinishedMs "runtime recovery result"
    pinned ← recoverDeletionTarget pinned recovered
  now ← phaseTime now deadline times.closeStartsMs "member pane close"
  request "revalidate member before pane close" [toString id]
  let _ ← pinned.revalidate observed.reads.beforeClose "before pane close"
  let placement := target.member.placement
  let kind ← appResult (Multiplexer.recorded placement.backend)
  let server : Multiplexer.Server := ⟨kind, placement.server⟩
  request "close member pane" [pane.windowId, pane.paneId, toString (deadline - now)]
  let (close, trace) ← liftExcept ((Multiplexer.runOperation now observed.close
    (Multiplexer.closeOwnedPane server (some deadline) ⟨placement.session, pane.windowId, pane.paneId⟩
      (fun _ => false))).mapError Failure.missingEvidence)
  for call in trace.requests do request "multiplexer command" call.argv
  appResult (close.mapError fun cause =>
    let detail := String.intercalate "\n" (cause.render :: trace.diagnostics)
    s!"pane {pane.paneId} could not be closed: {detail}. Verify with 'cafleet doctor'.")
  checkInterruption killAt .paneClosed
  let closed ← clockSample trace.now times.closeFinishedMs "member pane close result"
  let finalization ← clockSample closed times.finalizationStartsMs "member deregistration"
  let finalizationDeadline := max deadline (finalization + 1000)
  request "finalize member deletion" [toString id, toString finalizationDeadline]
  let finalizationError := fun cause => s!"pane {pane.paneId} was closed, but deregister failed: {cause}"
  pinned.revalidateClosedPane observed.reads.afterClose pane.paneId
  let _ ← appResult (observed.finalize.mapError finalizationError)
  let finalized ← clockSample finalization times.finalizationFinishedMs "member deregistration result"
  if finalized ≥ finalizationDeadline then
    throw (Failure.app (finalizationError "operation exceeded its deadline"))
  deregister id
  checkInterruption killAt .deregistered
  let restoration ← clockSample finalized times.restoreStartsMs "member layout restoration"
  let restored : Except String Unit ← if restoration ≥ deadline then
      pure (.error "operation exceeded its deadline")
    else do
      request "restore recorded window" [pane.windowId, toString (deadline - restoration)]
      let rows ← currentRows
      let evidence := do
        let survivors ← survivingWindow target.member.member.fleet id placement pane rows
        Multiplexer.runOperation restoration observed.restore
          (Multiplexer.restoreWindow server (some deadline) survivors (fun _ => false))
      match evidence with
      | .error cause => pure (.error cause)
      | .ok (result, trace) =>
        for call in trace.requests do request "multiplexer command" call.argv
        let finished ← clockSample trace.now times.restoreFinishedMs "member layout restoration result"
        pure (if finished ≥ deadline then .error "operation exceeded its deadline"
          else result.mapError (fun cause => String.intercalate "\n" (cause.render :: trace.diagnostics)))
  return match restored with
  | .ok () => none
  | .error cause => some s!"Member {id} was deregistered; optional layout restoration failed: {cause}\n"

private def rejectDirector (member : Broker.MemberRecord) : Execution Unit := do
  if member.kind == .director then
    throw (Failure.app "cannot deregister the root Director; use 'cafleet fleet delete' instead")

private def closeWithLayout (target : DeletionTarget) (pane : Storage.Pane)
    (observed : DeleteEvidence) (killAt : Option DeleteInterruption)
    (lockedAt deadline : Nat) :
    Execution (Option String) := do
  let member := target.member
  request "resolve placement multiplexer" [member.placement.backend, member.placement.server]
  let started ← phaseTime lockedAt deadline observed.times.layoutStartsMs "member layout lock"
  let fleet := member.member.fleet
  let wait ← stepResult "acquire fleet layout lock" [toString fleet, "60000"] observed.layoutLock
  unless wait < 60000 do
    throw (Failure.app s!"fleet {fleet} pane layout remained busy for 60 seconds; member was not deleted.")
  let acquired := started + wait
  let extended := Multiplexer.Lock.deletionDeadline deadline started acquired
  let warning ← try closeMember target pane observed killAt acquired extended catch failure =>
    unless terminated failure do request "release fleet layout lock" [toString fleet]
    throw failure
  request "release fleet layout lock" [toString fleet]
  return warning

private def deleteWithRetries (id : Int) (observed : DeleteEvidence)
    (killAt : Option DeleteInterruption) : Execution (String × Option String) := do
  let deadline := 5000
  let busy := Failure.app s!"member {id}'s pane input remained busy for 5 seconds; member was not deleted."
  let mut next := 0
  for (attempt, index) in observed.paneLocks.zipIdx do
    if attempt.timeMs ≥ deadline then throw busy
    unless attempt.timeMs >= next do throw (Failure.missingEvidence "pane lock retry timing")
    request "read member deletion target" [toString id, toString deadline]
    let target ← deletionTarget id
    let member := target.member
    let pane := member.placement.pane
    let acquired ← match pane with
      | some pane => do
        stepResult "try pane input lock" [pane.paneId, toString attempt.timeMs, toString deadline]
          attempt.acquired
      | none => pure true
    if acquired then
      let done ← try
        request (if pane.isSome then "revalidate locked member" else "revalidate pending member") [toString id]
        let some read := observed.rechecks.lookup index |
          throw (Failure.missingEvidence "fresh member, placement and run after pane lock")
        read.apply
        let fresh ← deletionTarget id
        if !target.matches fresh then pure none else do
          rejectDirector member
          match pane with
          | some pane =>
            let warning ← closeWithLayout fresh pane observed killAt attempt.timeMs deadline
            pure (some (pane.paneId ++ " (killed)", warning))
          | none =>
            deregister id
            checkInterruption killAt .deregistered
            pure (some ("(pending — no pane)", none))
        catch failure =>
          unless terminated failure do
            for held in pane.toList do request "release pane input lock" [held.paneId]
          throw failure
      for held in pane.toList do request "release pane input lock" [held.paneId]
      if let some status := done then return status
    next := min deadline (attempt.timeMs + 50)
    request "wait for member deletion retry" [toString next]
    if next == deadline then
      throw (if acquired then Failure.app "operation exceeded its deadline" else busy)
  throw (Failure.missingEvidence "member deletion lock attempt through the original deadline")

@[spec_entry] def delete (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<MEMBER_ID>"
  let termination := evidence.deleteTermination id
  let ((status, warning), _) ←
    withTerminationSpan termination.signalMask termination.deferTermination termination.deferredSignals do
      checkInterruption termination.killAt .spanStarted
      let member ← active (← currentRows) id
      if let some observed := evidence.delete id then
        if member.placement.pane.isSome || !observed.paneLocks.isEmpty || !observed.rechecks.isEmpty then
          return ← deleteWithRetries id observed termination.killAt
      match member.placement.pane with
      | none =>
        request "revalidate pending member" [toString id]
        rejectDirector member
        deregister id
        checkInterruption termination.killAt .deregistered
        return ("(pending — no pane)", none)
      | some _ => throw (Failure.missingEvidence s!"member deletion {id}")
  if let some warning := warning then emitStderr warning.toUTF8
  deleteOutput host id status (inv.flag "--json")

def execute (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat :=
  match inv.command with
  | .memberCreate => create host evidence inv
  | .memberDelete => delete host evidence inv
  | .memberList => list host inv
  | .memberShow => showMember host evidence inv
  | _ => throw (Failure.missingEvidence "member lifecycle command")

attribute [spec_entry] renderSpawnPrompt placement roster execute

end Cli.Member
