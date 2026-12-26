import Spec.Cli.Execution
import Spec.Multiplexer

namespace Cli.Doctor

inductive Status where
  | ok | info | warn | error
  deriving DecidableEq

def Status.text : Status → String
  | .ok => "ok"
  | .info => "info"
  | .warn => "warn"
  | .error => "error"

def Status.sgr : Status → Nat
  | .ok => 32
  | .info => 36
  | .warn => 33
  | .error => 31

structure Check where
  name : String
  status : Status
  detail : String

structure Report where
  environment : List Check
  sessions : List Check
  backends : List (Backend.Agent × List Check)

def Report.checks (report : Report) : List Check :=
  report.environment ++ report.sessions ++ (report.backends.flatMap Prod.snd)

def terminalColor (environment : Config.Environment) : Bool :=
  match Config.readVariable environment "TERM" with
  | .ok (some term) => !term.isEmpty && term != "dumb" &&
      !(environment.lookup "NO_COLOR").any (fun bytes => !bytes.isEmpty)
  | _ => false

private def terminalRows (color : Bool) (indent : String) (checks : List Check) : String :=
  String.join (checks.map fun check =>
    let label := check.status.text.toUpper
    let padding := String.ofList (List.replicate (5 - label.length) ' ')
    let shown := if color then s!"\x1b[{check.status.sgr}m{label}\x1b[0m" else label
    s!"\n{indent}{shown}{padding}  {check.name}: {Formatting.doctorDetail check.detail}")

def render (report : Report) (json terminal color : Bool) : Formatting.Result :=
  if json then .json (.arr (report.checks.map fun check =>
    .obj [("name", .str check.name), ("status", .str check.status.text),
      ("detail", .str check.detail)]))
  else if terminal then
    let environment := "Environment" ++ terminalRows color "  " report.environment
    let sessions := if report.sessions.isEmpty then "" else
      "\n\nSessions" ++ terminalRows color "  " report.sessions
    let backends := String.intercalate "\n\n" (report.backends.map fun (agent, checks) =>
      s!"  {agent.token}" ++ terminalRows color "    " checks)
    .text (environment ++ sessions ++ "\n\nBackends\n" ++ backends)
  else .text (String.intercalate "\n" (report.checks.map fun check =>
    s!"{check.status.text} {check.name}: {Formatting.doctorDetail check.detail}"))

inductive WalkEnd where
  | complete
  | unreadable (cause : String)
  | stopped (pid : Int)

structure ProcessEntry where
  pid : Int
  argv : List String

structure MuxEvidence where
  ancestors : List ProcessEntry
  walkEnd : WalkEnd
  herdrSessions : Except String String
  available : Except String Unit
  panePid : Except String (Option Int)
  nested : Except String Bool
  context : Except String (Option Multiplexer.Context)

private def retryPane : String := "; start cafleet launch from the intended Director pane"

private def callerVariable : Multiplexer.Kind → String
  | .tmux => "TMUX_PANE"
  | .herdr => "HERDR_PANE_ID"

private abbrev CallerVariables := List (String × Option String)

private def callerVariables (environment : Config.Environment) : Except String CallerVariables :=
  ["TMUX", "TMUX_PANE", "HERDR_ENV", "HERDR_SESSION", "HERDR_SOCKET_PATH", "HERDR_PANE_ID"].mapM
    (fun name => do return (name, ← Config.readVariable environment name))

private def present (variables : CallerVariables) (name : String) : Option String :=
  (variables.lookup name).join.filter (!·.isEmpty)

private def resolveServer (variables : CallerVariables) (evidence : MuxEvidence)
    (kind : Multiplexer.Kind) : Execution (Except String String) := do
  let selector ← match kind with
    | .tmux => pure (do
      let some value := present variables "TMUX" | throw "a detected tmux caller needs TMUX"
      let components := value.splitOn ","
      pure (String.intercalate "," (components.take (max 1 (components.length - 2)))))
    | .herdr =>
      let explicit := present variables "HERDR_SESSION"
      let socket := present variables "HERDR_SOCKET_PATH"
      if explicit.isNone && socket.isSome then
        Cli.request "discover herdr session" ["herdr", "session", "list", "--json"]
        pure (evidence.herdrSessions >>= fun body =>
          Multiplexer.Herdr.sessionName explicit socket body (fun _ => false))
      else pure (Multiplexer.Herdr.sessionName explicit socket "" (fun _ => false))
  if let .ok selector := selector then
    Cli.request "check multiplexer availability" [Multiplexer.token kind, selector]
    pure (evidence.available.map fun _ => selector)
  else pure selector

private def verifiedPane (evidence : MuxEvidence) (server : Multiplexer.Server)
    (paneVariable pane : String) : Execution (Status × String) := do
  let backend := Multiplexer.token server.kind
  let refuse := fun cause =>
    (Status.warn, s!"cannot verify that {paneVariable}={pane} is this session's pane: {cause}" ++ retryPane)
  Cli.request "multiplexer pane process" (Multiplexer.paneProcessArgs server pane)
  let pid ← match evidence.panePid with
    | .error cause => return (.error, cause)
    | .ok none => return refuse s!"the pane does not exist on the {backend} server {server.selector}"
    | .ok (some pid) => pure pid
  Cli.request "inspect PID namespace" []
  match evidence.nested with
  | .error cause => return (.error, cause)
  | .ok true => return refuse "this command runs in a nested PID namespace"
  | .ok false => pure ()
  if evidence.ancestors.any (fun entry => entry.pid == pid) then
    Cli.request "multiplexer pane context" (Multiplexer.paneContextArgs server pane)
    return match evidence.context with
      | .error cause => (.error, cause)
      | .ok none => (.error, s!"pane {pane} was not found on the {backend} server {server.selector}")
      | .ok (some context) =>
        (.ok, s!"{paneVariable}={context.pane} session={context.session} window={context.window}")
  return refuse (match evidence.walkEnd with
    | .unreadable cause => s!"the process ancestry could not be read: {cause}"
    | .stopped pid => s!"the process ancestry stopped at pid {pid} before reaching pid 1"
    | .complete => s!"the pane's process {pid} is not an ancestor of this command")

def multiplexerChecks (environment : Config.Environment) (evidence : MuxEvidence) :
    Execution (List Check) := do
  let unavailable := fun cause =>
    [⟨"multiplexer", .error, cause⟩,
     ⟨"multiplexer.caller_pane", .info, "unavailable: the multiplexer is unavailable"⟩]
  let variables ← match callerVariables environment with
    | .error cause => return unavailable cause
    | .ok variables => pure variables
  Cli.request "walk process ancestry" []
  if let some (pid, label) := evidence.ancestors.findSome? (fun entry =>
      (Backend.sharedServer entry.argv).map (entry.pid, ·)) then
    return [⟨"multiplexer", .info,
      s!"not checked: a shared {label} server (pid {pid}) supplies the caller environment"⟩,
      ⟨"multiplexer.caller_pane", .warn,
        s!"cannot verify this session's pane: a shared {label} server (pid {pid}) runs this command, so its multiplexer environment can belong to another pane" ++ retryPane⟩]
  let kind ← match Multiplexer.detect (present variables "HERDR_ENV") (present variables "TMUX") with
    | .error cause => return unavailable cause
    | .ok kind => pure kind
  let backend := Multiplexer.token kind
  let selector ← match ← resolveServer variables evidence kind with
    | .error cause => return unavailable cause
    | .ok selector => pure selector
  let paneVariable := callerVariable kind
  let (status, detail) ← match present variables paneVariable with
    | some pane => verifiedPane evidence ⟨kind, selector⟩ paneVariable pane
    | none => pure (.warn,
      s!"cannot identify its {backend} pane because {paneVariable} is not set" ++ retryPane)
  pure [⟨"multiplexer", .ok, s!"{backend} server={selector}"⟩,
    ⟨"multiplexer.caller_pane", status, detail⟩]

inductive Exceptional where
  | accountingPending | fenced
  deriving DecidableEq

def Exceptional.text : Exceptional → String
  | .accountingPending => "accounting_pending"
  | .fenced => "fenced"

structure ExceptionalDelivery where
  state : Exceptional
  message : Int

structure Dimensions where
  rows : Nat
  columns : Nat

structure Geometry where
  size : Dimensions
  minimum : Dimensions

def Geometry.below (geometry : Geometry) : Bool :=
  geometry.size.rows < geometry.minimum.rows || geometry.size.columns < geometry.minimum.columns

def Geometry.sizeText (geometry : Geometry) : String :=
  s!"rows={geometry.size.rows} columns={geometry.size.columns}"

def Geometry.minimumText (geometry : Geometry) : String :=
  s!"{geometry.minimum.rows}x{geometry.minimum.columns}"

structure Health where
  eligibility : String
  degraded : Bool
  diagnostic : Option String
  gap : Option String
  geometry : Option Geometry

abbrev DatabaseIdentity := Lifecycle.DatabaseIdentity
abbrev ProcessGeneration := Lifecycle.ProcessIdentity

structure MemberIdentity where
  database : DatabaseIdentity
  fleet : Int
  member : Int
  director : Int
  run : Int
  ownerEpoch : Int
  launchNonce : String
  deriving DecidableEq

structure MemberReply where
  identity : MemberIdentity
  runner : ProcessGeneration
  runnerMatches : Except String Bool
  child : Option ProcessGeneration
  childMatches : Except String Bool
  observation : Option Health
  exceptional : Option ExceptionalDelivery

structure MemberRun where
  identity : MemberIdentity
  status : String
  backend : String
  owner : ProcessGeneration
  runner : Option ProcessGeneration
  child : Option ProcessGeneration

private def MemberRun.member (run : MemberRun) : Int := run.identity.member
private def MemberRun.run (entry : MemberRun) : Int := entry.identity.run

def validateRunIntent (fleet : Storage.Fleet) (intent : Storage.RunIntent)
    (identity : MemberIdentity) (owner : ProcessGeneration) : Except String Unit := do
  unless identity.member == intent.member && identity.fleet == fleet.id &&
      identity.director == fleet.director && identity.launchNonce == intent.generation &&
      identity.run > 0 && owner.pid > 0 && owner.started == intent.owner do
    throw "selected member run identity changed"
  if let .text "registered" :: .text database :: _ := intent.payload then
    unless identity.database.canonicalPath == database do
      throw "selected member run database changed"

structure DirectorIdentity where
  database : DatabaseIdentity
  session : String
  fleet : Int
  director : Int
  runner : ProcessGeneration
  native : ProcessGeneration
  deriving DecidableEq

structure DirectorDelivery where
  state : String
  reason : String
  message : Option Int

structure DirectorBinding where
  identity : DirectorIdentity
  agent : String
  mux : String
  server : String
  muxSession : String
  window : String
  pane : String
  observedAt : Option String
  geometry : Option Geometry
  sampled : Option DirectorDelivery
  lastUncertain : Option (Int × String)

structure Timed (α : Type) where
  started : Nat
  finished : Nat
  result : α

private def within (probe : Timed α) (budget : Nat) : Bool :=
  probe.started ≤ probe.finished && probe.finished - probe.started < budget * 1000000

structure DirectorProbe where
  runnerAlive : Except String Bool
  nativeAlive : Except String Bool
  live : Timed (Except String (DirectorIdentity × DirectorDelivery))
  wallNow : Int

structure Evidence where
  mux : MuxEvidence
  runs : Except String (List MemberRun) := .ok []
  memberReplies : List (Int × Timed (Except String MemberReply)) := []
  memberWallNow : Int := 0
  databaseIdentity : Except String DatabaseIdentity
  directorBindings : List (Int × Except String (Option DirectorBinding)) := []
  directorProbes : List (Int × DirectorProbe) := []
  canonicalDefault : Option Config.Canonicalization := none
  fileMetadata : List (String × Except String (Option Backend.ExecutableStat)) := []
  symlinkAbsent : List (String × Bool) := []
  versions : List (String × Timed Backend.ProbeResult) := []
  nativeFileMetadata : List (List UInt8 × Except String (Option Backend.ExecutableStat)) := []
  nativeVersions : List (List UInt8 × Timed Backend.ProbeResult) := []

private def escapeDatabase (database : Option String) : String :=
  (database.map (fun url => " --database-url " ++ Formatting.shellWord url)).getD ""

private def recoveryHint (member : Int) (database : Option String) : String :=
  let suffix := escapeDatabase database
  s!"inspect with `cafleet member show {member} --json{suffix}`; if it does not recover, run `cafleet member delete {member}{suffix}` and create a replacement member"

private def deliveryRecovery (delivery : ExceptionalDelivery) (database : Option String) : String :=
  let lookup := s!"cafleet message show {delivery.message} --json" ++ escapeDatabase database
  match delivery.state with
  | .accountingPending =>
    s!"Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect {lookup} and the pane before submitting the draft or arranging a resend."
  | .fenced =>
    s!"Inspect {lookup} and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend."

private def deliveryDetail (delivery : ExceptionalDelivery) (source : String)
    (database : Option String) : String :=
  s!"reason={delivery.state.text} message={delivery.message} source={source}. " ++
    deliveryRecovery delivery database

private def deliveryDatabase (host : CommonHost) (evidence : Evidence) (explicit : Option String)
    (canonical : String) : Option String := do
  let url ← explicit
  let compared := do
    let reply ← evidence.canonicalDefault
    (Config.actionDatabase host.environment host.release.version canonical reply).toOption
  if compared == some [] then none else some url

def gapExpired (now : Int) (since : String) : Except Storage.Error Bool := do
  pure (now - (← Storage.parseAgeTimestamp since) > 30000000000)

def sampleFresh (now : Int) (observedAt : String) : Except Storage.Error Bool := do
  let stamp ← Storage.parseAgeTimestamp observedAt
  pure (stamp ≤ now && now - stamp ≤ 5000000000)

private def memberGeometry (run : MemberRun) (observation : Option Health) : Status × String :=
  match observation.bind Health.geometry with
  | none => (.info, s!"run={run.run} geometry=unavailable")
  | some geometry =>
    let detail := s!"run={run.run} {geometry.sizeText}"
    if geometry.below then (.warn, detail ++
      s!" below the {run.backend} minimum {geometry.minimumText}; previews shorten or hold until the pane grows")
    else (.ok, detail)

private def memberRuntime (run : MemberRun) (now : Int)
    (explicit : Option String) (reply : Option (Except String MemberReply)) :
    Except Storage.Error (Status × String) := do
  let runText := s!"run={run.run}"
  match reply with
  | none => pure (.info, s!"{runText} status={run.status}: not probed")
  | some (.error cause) =>
    pure (.error, s!"{runText} health probe failed: {cause}; {recoveryHint run.member explicit}")
  | some (.ok { observation := none, .. }) => pure (.info, s!"{runText} observation=pending")
  | some (.ok { observation := some health, .. }) =>
    let observation := s!"{runText} observation={health.eligibility}"
    if !health.degraded then return (.ok, observation)
    match health.diagnostic with
    | none => throw (.invalidValue "runner observation diagnostic" "required")
    | some diagnostic =>
      let degraded := s!"{observation} diagnostic={diagnostic}"
      if let some gap := health.gap then
        if ← gapExpired now gap then
          return (.error, s!"{degraded} gap_open_since={gap}; {recoveryHint run.member explicit}")
      pure (.warn, degraded)

def validateMemberReply (run : MemberRun) (reply : MemberReply) : Except String MemberReply := do
  unless reply.identity == run.identity do
    throw "control run/database/nonce/epoch identity mismatch"
  if let some health := reply.observation then
    unless reply.child.isSome do throw "health observation requires a started child"
    if let some gap := health.gap then
      unless health.degraded && health.eligibility == "hold:gap" do
        throw "health gap start outside a degraded gap hold"
      let _ ← (Storage.parseAgeTimestamp gap).mapError (fun _ => "invalid runner health response")
    if health.degraded && health.diagnostic.isNone then
      throw "degraded health omits its diagnostic"
  if let some delivery := reply.exceptional then
    unless delivery.message > 0 do throw "health delivery message ID must be positive"
    unless reply.child.isSome do throw "health delivery requires a started child"
  unless run.runner == some reply.runner && run.owner == reply.runner && (← reply.runnerMatches) do
    throw "health runner generation mismatch"
  if let some child := reply.child then
    unless run.child == some child && (← reply.childMatches) do
      throw "health child generation mismatch"
  else unless run.child.isNone do
    throw "health omitted native child identity"
  pure reply

def memberChecks (host : CommonHost) (evidence : Evidence) (explicit : Option String)
    (run : MemberRun) : Execution (List Check) := do
  let reply ← if ["running", "degraded"].contains run.status then
      match evidence.memberReplies.lookup run.run with
      | some probe =>
        if probe.result.isOk && !within probe 1000 then
          throw (Failure.missingEvidence s!"on-time runner health {run.run}")
        pure (some (probe.result >>= validateMemberReply run))
      | none => throw (Failure.missingEvidence s!"runner health {run.run}")
    else pure none
  let answered := reply.bind Except.toOption
  let (status, detail) ← storageResult (memberRuntime run evidence.memberWallNow explicit reply)
  let (geometryStatus, geometryDetail) := memberGeometry run (answered.bind MemberReply.observation)
  let name := s!"member.{run.member}"
  let checks := [⟨name ++ ".runtime", status, detail⟩,
    ⟨name ++ ".geometry", geometryStatus, geometryDetail⟩]
  if let some exceptional := answered.bind MemberReply.exceptional then
    let database := deliveryDatabase host evidence explicit run.identity.database.canonicalPath
    return checks ++ [⟨name ++ ".delivery", .warn, deliveryDetail exceptional "live" database⟩]
  pure checks

private def exceptionalDirector (delivery : DirectorDelivery) :
    Except String (Option ExceptionalDelivery) := do
  let exceptional ← match delivery.reason with
    | "accounting_pending" => pure (some (Exceptional.accountingPending, "held"))
    | "fenced" => pure (some (Exceptional.fenced, "unavailable"))
    | _ => pure none
  if let some (state, expected) := exceptional then
    unless delivery.state == expected do throw "Director delivery state and reason disagree"
    let some message := delivery.message.filter (· > 0)
      | throw "exceptional Director delivery requires a positive message ID"
    return some ⟨state, message⟩
  unless (delivery.state == "ready" && delivery.reason == "ready") ||
      (delivery.state == "unavailable" && delivery.reason == "storage_unavailable") ||
      (delivery.state == "held" &&
        ["pane_busy", "draining", "composer_too_small", "paste_disabled",
         "waiting_for_clear", "composer_busy"].contains delivery.reason) do
    throw "invalid Director delivery state and reason"
  pure none

structure DirectorTarget where
  fleet : Int
  director : Int
  backend : String
  binding : Option DirectorBinding

private def validateSample (binding : DirectorBinding) : Except String Unit := do
  if let some stamp := binding.observedAt then
    discard ((Storage.parseAgeTimestamp stamp).mapError fun _ =>
      s!"invalid stored value for director_sessions.observed_at: {stamp}")
  match binding.observedAt, binding.sampled with
  | none, none => pure ()
  | some _, some sample =>
    unless ["ready", "held", "unavailable"].contains sample.state do
      throw s!"invalid stored value for director_sessions.delivery_state: {sample.state}"
    discard ((exceptionalDirector sample).mapError fun cause =>
      s!"invalid stored value for director_sessions.reason: {sample.reason}: {cause}")
  | _, _ => throw "invalid stored value for director_sessions.delivery_state: incomplete delivery sample"

private def bindingMatches (fleet director : Int) (placement : Storage.Placement)
    (pane : Storage.Pane) (binding : DirectorBinding) : Bool :=
  binding.identity.fleet == fleet && binding.identity.director == director &&
    binding.agent == placement.agent && binding.mux == placement.backend &&
    binding.server == placement.server && binding.muxSession == placement.session &&
    binding.window == pane.windowId && binding.pane == pane.paneId

private def storedDetail (cause : Storage.Error) : String :=
  match cause with
  | .sqlite cause => s!"database error: {cause}"
  | .wrongType field => s!"invalid stored value for {field}: unexpected SQLite value"
  | .invalidValue field value => s!"invalid stored value for {field}: {value}"
  | .invalidUtf8 field => s!"invalid stored value for {field}: not valid UTF-8"
  | .arity projection => s!"invalid stored value for {projection}: unexpected column count"
  | .missingDatabase => "no cafleet database; run 'cafleet setup'"
  | .incompatible path =>
    s!"database format is incompatible at '{path}'; choose an empty database path and run 'cafleet setup'."

private def validateDatabaseIdentity (identity : DatabaseIdentity) : Except String Unit := do
  unless identity.canonicalPath.startsWith "/" do
    throw "invalid stored value for database_identity_json: absolute canonical path required"
  let hex := fun character => character.isDigit || ('a' ≤ character && character ≤ 'f') ||
    ('A' ≤ character && character ≤ 'F')
  unless identity.instanceId.utf8ByteSize == 32 && identity.instanceId.toList.all hex do
    throw "invalid stored value for database_identity_json: invalid hexadecimal identity"

private def selectDirectors (rows : Storage.Rows) (evidence : Evidence) :
    Except String (List DirectorTarget) := do
  let mut targets := []
  let fleets := rows.fleets.mergeSort (fun left right => left.id ≤ right.id)
  for fleet in fleets do
    if fleet.deletedAt.isSome then continue
    let some director := fleet.director
      | throw s!"fleet {fleet.id} has no recorded Director"
    let some member := rows.members.find? (fun row => row.id == director && row.fleet == fleet.id)
      | continue
    if (← (Storage.memberStatus member.status).mapError storedDetail) != .active then continue
    let some raw := rows.placements.find? (·.member == director)
      | throw s!"fleet {fleet.id} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
    let placement ← (Storage.decodePlacement raw).mapError storedDetail
    let some pane := placement.pane | continue
    discard (Backend.stored placement.agent)
    let mut verified := none
    if let some stored := evidence.directorBindings.lookup fleet.id then
      if let some binding ← stored then
        if bindingMatches fleet.id director placement pane binding then
          validateDatabaseIdentity binding.identity.database
          if binding.identity.database == (← evidence.databaseIdentity) then
            validateSample binding
            verified := some binding
    targets := ⟨fleet.id, director, placement.agent, verified⟩ :: targets
  pure targets.reverse

private def selectRuns (rows : Storage.Rows) (raw : List MemberRun) :
    Except String (List MemberRun) := do
  let mut runs := []
  for member in rows.members.mergeSort (fun left right => left.id ≤ right.id) do
    if member.status != "active" then continue
    let some fleetRow := rows.fleets.find? (·.id == member.fleet) | continue
    let fleet ← (Storage.decodeFleet fleetRow).mapError storedDetail
    if fleet.director == member.id then continue
    let some intent := rows.latestRunIntent member.id | continue
    let some latest := (raw.filter (·.member == member.id)).find?
      (·.identity.launchNonce == intent.generation)
      | throw "recorded run details are unavailable"
    validateRunIntent fleet intent latest.identity latest.owner
    validateDatabaseIdentity latest.identity.database
    if ["exited", "failed", "lost"].contains latest.status then continue
    unless ["starting", "prepared", "running", "degraded", "recovering"].contains latest.status do
      throw s!"invalid stored value for member_runs.status: {latest.status}"
    let _ ← Backend.stored latest.backend
    runs := latest :: runs
  pure runs.reverse

private def directorGeometry (target : DirectorTarget) (geometry : Option Geometry) :
    Status × String :=
  match geometry with
  | none => (.info, "geometry=unavailable: no fresh size and minimum")
  | some geometry =>
    if geometry.below then
      (.warn, s!"{geometry.sizeText} below the {target.backend} minimum {geometry.minimumText}; Director previews shorten or hold until the pane grows")
    else (.ok, geometry.sizeText)

private def directorRead (host : CommonHost) (evidence : Evidence) (explicit : Option String)
    (binding : DirectorBinding) (probe : DirectorProbe) (fresh : Bool) :
    Except String (Status × String) := do
  let fallback := if fresh then binding.sampled.map (·, "sampled") else none
  let reading := match probe.live.result with
    | .ok (identity, delivery) =>
      if within probe.live 150 && identity == binding.identity && (exceptionalDirector delivery).isOk then
        some (delivery, "live")
      else fallback
    | .error _ => fallback
  let some (delivery, source) := reading |
    return (.warn, "missing or stale sample; check that cafleet launch is responsive and rerun doctor")
  if let some exceptional ← exceptionalDirector delivery then
    let database := deliveryDatabase host evidence explicit binding.identity.database.canonicalPath
    return (.warn, deliveryDetail exceptional source database)
  let message := (delivery.message.map fun id => s!" message={id}").getD ""
  let last := if fresh then
      (binding.lastUncertain.map fun (id, stamp) => s!" last_uncertain={id} at={stamp}").getD ""
    else ""
  let detail := s!"{delivery.state} reason={delivery.reason}{message}{last} source={source}"
  match delivery.state with
  | "ready" => pure (.ok, detail)
  | "held" => pure (.info, detail)
  | _ => pure (.warn, detail ++
      "; resolve the reported reason (check database availability for storage_unavailable)")

def directorChecks (host : CommonHost) (evidence : Evidence) (explicit : Option String)
    (target : DirectorTarget) : Execution (List Check) := do
  let mk := fun label status detail =>
    Check.mk s!"fleet.{target.fleet}.director.{label}" status s!"director={target.director} {detail}"
  let recreate := fun reason => [mk "delivery" .warn (reason ++
    "; inspect or tear down this fleet, then start a supported Director and register a new fleet")]
  let some binding := target.binding | return recreate "no live Director launch binding"
  let probe ← match evidence.directorProbes.lookup target.fleet with
    | none => throw (Failure.missingEvidence s!"Director process evidence {target.fleet}")
    | some probe => pure probe
  let unavailable := fun cause => [mk "delivery" .warn s!"process unavailable: {cause}",
    mk "geometry" .info "geometry=unavailable: process unavailable"]
  let runner := binding.identity.runner
  Cli.request "Director runner generation liveness" [toString runner.pid, runner.started]
  match probe.runnerAlive with
  | .error cause => return unavailable cause
  | .ok false => return recreate "Director launch process exited"
  | .ok true => pure ()
  let native := binding.identity.native
  Cli.request "Director native generation liveness" [toString native.pid, native.started]
  match probe.nativeAlive with
  | .error cause => return unavailable cause
  | .ok false => return recreate "Director launch process exited"
  | .ok true => pure ()
  Cli.request "Director delivery status within 150 ms" [toString target.fleet, binding.identity.session]
  let fresh ← match binding.observedAt with
    | none => pure false
    | some stamp => storageResult (sampleFresh probe.wallNow stamp)
  let (status, detail) ← appResult (directorRead host evidence explicit binding probe fresh)
  let (geometryStatus, geometryDetail) := directorGeometry target (if fresh then binding.geometry else none)
  pure [mk "delivery" status detail, mk "geometry" geometryStatus geometryDetail]

private def databaseChecks (host : CommonHost) (evidence : Evidence) (settings : Config.Settings) :
    Execution (Check × List MemberRun × List DirectorTarget) := do
  let failure := fun cause => (Check.mk "database" .error cause, [], [])
  let path ← match Config.databasePath settings.databaseURL with
    | .error cause => return failure cause
    | .ok path => pure path
  let version := host.release.version
  Cli.request "classify database read-only within 5000 ms" [path]
  let some database := host.database.find? (·.path == host.resolvePath path)
    | throw (Failure.missingEvidence s!"doctor database {path}")
  let preflight ← preflightDatabase path version database
  if let .error cause := preflight >>= requireCurrentDatabase path then return failure cause
  Cli.request "open existing database read-only" [Config.sqliteFilename path]
  let live ← classifyLiveDatabase path version .readOnly false database
  if let .error cause := live >>= requireCurrentDatabase path then return failure cause
  Cli.request "read live member runs" [path]
  Cli.request "read live Director placements" [path]
  let members := evidence.runs >>= selectRuns host.rows
  let directors := selectDirectors host.rows evidence
  return match members, directors with
    | .error cause, _ | _, .error cause => failure cause
    | .ok members, .ok directors =>
      (⟨"database", .ok, s!"cafleet {version} at {path}"⟩, members, directors)

private def configBackend : Backend.Agent → Config.Backend
  | .claude => .claude
  | .codex => .codex
  | .opencode => .opencode

private def pathEntries (environment : Config.Environment) : List ByteArray :=
  match environment.lookup "PATH" with
  | none => []
  | some bytes => Id.run do
    let mut entries := []
    let mut component := ByteArray.empty
    for byte in bytes.data do
      if byte == 58 then
        entries := component :: entries
        component := ByteArray.empty
      else component := component.push byte
    return (component :: entries).reverse

inductive ExecutablePath where
  | utf8 (path : String)
  | native (bytes : List UInt8)

private def ExecutablePath.requestArgument : ExecutablePath → String
  | .utf8 path => path
  | .native bytes => "os-path-bytes " ++ reprStr bytes

private def resolveExecutable (evidence : Evidence) (agent : Backend.Agent) (path : List ByteArray) :
    Option ExecutablePath :=
  path.findSome? fun entry => do
    guard (entry.data[0]? == some 47)
    let directory := if entry.data.back? == some 47 then entry else entry.push 47
    let candidate := directory ++ agent.token.toUTF8
    let (path, metadata) := match String.fromUTF8? candidate with
      | some path => (ExecutablePath.utf8 path, evidence.fileMetadata.lookup path)
      | none =>
        let bytes := candidate.data.toList
        (ExecutablePath.native bytes, evidence.nativeFileMetadata.lookup bytes)
    let stat ← metadata.bind (fun reading => reading.toOption.join)
    guard stat.isExecutable
    return path

structure BackendRead where
  agent : Backend.Agent
  paths : Except String Config.BackendPaths
  executable : Option ExecutablePath

private def readBackends (host : CommonHost) (evidence : Evidence) : Execution (List BackendRead) := do
  let environment := host.environment
  let home := Config.home environment
  let path := pathEntries environment
  Backend.registry.mapM fun agent => do
    Cli.request "resolve backend executable" [agent.token]
    let exe := resolveExecutable evidence agent path
    pure ⟨agent, home >>= Config.resolveAtHome environment (configBackend agent), exe⟩

private def versionText (version : Backend.Version) : String :=
  s!"{version.major}.{version.minor}.{version.patch}"

def parseProbe : Backend.ProbeResult → Except String String :=
  Backend.decodeProbe

private def versionCheck (evidence : Evidence) (backend : BackendRead) : Execution Check := do
  let agent := backend.agent
  let name := agent.token ++ ".version"
  let some executable := backend.executable
    | return ⟨name, .info, "unavailable: executable is absent"⟩
  let argument := executable.requestArgument
  Cli.request "probe native version within 2000 ms" (Backend.probeArgv argument)
  let probe := match executable with
    | .utf8 path => evidence.versions.lookup path
    | .native bytes => evidence.nativeVersions.lookup bytes
  let some probe := probe | throw (Failure.missingEvidence s!"version probe {argument}")
  if let .exited .. := probe.result then
    unless within probe 2000 do
      throw (Failure.missingEvidence s!"on-time version probe {argument}")
  let minimum := versionText (Backend.directorMinimum agent)
  return match parseProbe probe.result with
    | .ok version =>
      if Backend.supportsDirectorVersion agent version then
        ⟨name, .ok, s!"{version} supports Director PTY delivery"⟩
      else ⟨name, .warn, s!"{version} is below the Director PTY minimum of {minimum}"⟩
    | .error cause =>
      ⟨name, .warn, s!"{agent.token} --version {cause} (minimum Director version: {minimum})"⟩

private def readAsset (host : CommonHost) (path : String) :
    Execution (Except String ByteArray) := do
  Cli.request "read installed file" [path]
  let resolved := host.resolvePath path
  let some file := host.files.lookup resolved | throw (Failure.missingEvidence s!"file {resolved}")
  return match file with
    | .bytes bytes => .ok bytes
    | .notRegular cause | .unreadable cause => .error cause

private def assetProblem (host : CommonHost) (path : String) (expected : ByteArray) :
    Execution (Option String) := do
  return match ← readAsset host path with
    | .ok bytes => if bytes == expected then none else some "differs from the embedded copy"
    | .error cause => some cause

private def fixable (agent : Backend.Agent) (name : String) (status : Status) (detail : String) :
    Check :=
  ⟨name, status, s!"{detail}; run 'cafleet setup --coding-agent {agent.token}'"⟩

private def skillsCheck (host : CommonHost) (evidence : Evidence) (agent : Backend.Agent)
    (name dir : String) (assets : List Release.File) : Execution Check := do
  let mut allAbsent := true
  for file in assets do
    let target := Config.joinPath dir file.path
    Cli.request "lstat installed skill" [target]
    let some absent := evidence.symlinkAbsent.lookup (host.resolvePath target)
      | throw (Failure.missingEvidence s!"symlink metadata {target}")
    if !absent then
      allAbsent := false
      break
  if allAbsent then
    return fixable agent name .warn s!"skills not installed at {dir}"
  for file in assets do
    let target := Config.joinPath dir file.path
    if let some cause ← assetProblem host target file.bytes then
      return fixable agent name .error s!"{target}: {cause}"
  pure ⟨name, .ok, dir⟩

private def presetCheck (host : CommonHost) (name base mode : String) : Execution Check := do
  let path := Config.joinPath base s!"agents/{mode}.md"
  return match ← readAsset host path with
    | .ok _ => ⟨name, .ok, path⟩
    | .error cause => fixable .opencode name .error s!"{path}: {cause}"

private def executableRecord (host : CommonHost) (evidence : Evidence) (record : String) :
    Execution (Option String) := do
  let bytes ← match ← readAsset host record with
    | .ok bytes => pure bytes
    | .error cause => return some cause
  let some text := String.fromUTF8? bytes | return some "stream did not contain valid UTF-8"
  let executable := Backend.trim text
  if executable.isEmpty then return some "the record is empty"
  Cli.request "stat recorded executable" [executable]
  let some result := evidence.fileMetadata.lookup (host.resolvePath executable)
    | throw (Failure.missingEvidence s!"executable record metadata {executable}")
  return match result with
    | .ok (some info) =>
      if info.regular && (info.mode &&& 73) != 0 then none
      else some s!"{executable} is not an executable file"
    | .ok none => some s!"{executable}: No such file or directory"
    | .error cause => some s!"{executable}: {cause}"

private def extensionCheck (host : CommonHost) (evidence : Evidence) (name base : String)
    (assets : List Release.File) : Execution Check := do
  let plugins := Config.joinPath base "plugins"
  let mut paths := []
  for file in assets do
    if let some relative := file.path.dropPrefix? "opencode/" then
      let path := Config.joinPath plugins relative.toString
      if let some cause ← assetProblem host path file.bytes then
        return fixable .opencode name .error s!"{path}: {cause}"
      paths := path :: paths
  if paths.isEmpty then throw (Failure.missingEvidence "embedded OpenCode extension files")
  let record := Config.joinPath plugins "cafleet.executable"
  if let some cause ← executableRecord host evidence record then
    return fixable .opencode name .error s!"{record}: {cause}"
  pure ⟨name, .ok, String.intercalate ", " paths.reverse⟩

private def installationCheck (name : String) (paths : Except String Config.BackendPaths)
    (inspect : Config.BackendPaths → Execution Check) : Execution Check :=
  match paths with
  | .ok paths => inspect paths
  | .error cause => pure ⟨name, .info, cause⟩

def backendChecks (host : CommonHost) (evidence : Evidence) (embedded : Release.Embedded)
    (backend : BackendRead) : Execution (List Check) := do
  let name := backend.agent.token
  let cfg := match backend.paths with
    | .ok paths => Check.mk (name ++ ".configuration") .ok paths.base
    | .error cause => Check.mk (name ++ ".configuration") .error cause
  let executable := if backend.executable.isSome then
      Check.mk (name ++ ".executable") .ok s!"{name} is on PATH"
    else Check.mk (name ++ ".executable") .info s!"{name} is optional and absent from PATH"
  let version ← versionCheck evidence backend
  let install := match backend.paths with
    | .error cause => .error s!"unavailable: configuration failed: {cause}"
    | .ok paths => if backend.executable.isSome then .ok paths
      else .error "unavailable: executable is absent"
  let mut checks := [cfg, executable, version]
  if backend.agent == .opencode then
    for (mode, _) in Backend.choices backend.agent do
      let row := if mode == Backend.defaultMode backend.agent then "opencode.preset"
        else s!"opencode.preset.{mode}"
      let check ← installationCheck row install fun paths => presetCheck host row paths.base mode
      checks := checks ++ [check]
    let extension ← installationCheck "opencode.extension" install fun paths =>
      extensionCheck host evidence "opencode.extension" paths.base embedded.extensions
    checks := checks ++ [extension]
  let skillName := name ++ ".skills"
  let skills ← installationCheck skillName install fun paths =>
    skillsCheck host evidence backend.agent skillName paths.skills embedded.skills
  pure (checks ++ [skills])

def gather (host : CommonHost) (evidence : Evidence) (settings : Config.Settings) :
    Execution Report := do
  let backends ← readBackends host evidence
  let mux ← multiplexerChecks host.environment evidence.mux
  let (database, members, directors) ← databaseChecks host evidence settings
  for member in members do
    if ["running", "degraded"].contains member.status then
      Cli.request "start member health probe within 1000 ms" [toString member.run, toString member.member]
  let embedded ← appResult (Release.embed host.release)
  let backendReports ← backends.mapM fun backend => do
    let checks ← backendChecks host evidence embedded backend
    pure (backend.agent, checks)
  let explicit := if settings.explicit then some settings.databaseURL else none
  let memberReports ← members.mapM (memberChecks host evidence explicit)
  let directorReports ← directors.mapM (directorChecks host evidence explicit)
  pure ⟨mux ++ [database], memberReports.flatten ++ directorReports.flatten, backendReports⟩

def executeSelected (host : Cli.CommonHost) (evidence : Evidence) (inv : Cli.Invocation)
    (settings : Config.Settings) : Cli.Execution Nat := do
  let report ← gather host evidence settings
  Cli.emit host (render report (inv.flag "--json") host.stdoutTerminal (terminalColor host.environment))
  if report.checks.any (fun check => check.status == .error) then
    throw (Failure.app "doctor found errors")
  pure 0

def execute (host : Cli.CommonHost) (evidence : Evidence) (inv : Cli.Invocation) : Cli.Execution Nat := do
  let settings ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
  executeSelected host evidence inv settings

theorem sampleFresh_inclusive (now : Int) (stamp : String)
    (h : Storage.parseAgeTimestamp stamp = .ok (now - 5000000000)) :
    sampleFresh now stamp = .ok true := by
  unfold sampleFresh
  rw [h]
  change Except.ok (decide (now - 5000000000 ≤ now) &&
    decide (now - (now - 5000000000) ≤ 5000000000)) = Except.ok true
  have chronological : now - 5000000000 ≤ now := by omega
  have withinWindow : now - (now - 5000000000) ≤ 5000000000 := by omega
  simp [chronological, withinWindow]

attribute [spec_entry] terminalColor render multiplexerChecks gapExpired sampleFresh
  sampleFresh_inclusive validateMemberReply memberChecks directorChecks parseProbe backendChecks
  gather execute

end Cli.Doctor

attribute [guide_entry] Cli.Doctor.execute Cli.Doctor.gather Cli.Doctor.render
  Cli.Doctor.terminalColor Cli.Doctor.multiplexerChecks Cli.Doctor.backendChecks
  Cli.Doctor.parseProbe Cli.Doctor.validateMemberReply Cli.Doctor.memberChecks Cli.Doctor.gapExpired
  Cli.Doctor.directorChecks Cli.Doctor.sampleFresh Cli.Doctor.sampleFresh_inclusive
