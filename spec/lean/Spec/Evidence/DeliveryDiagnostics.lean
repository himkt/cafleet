import Spec.Evidence.Delivery
import Spec.Screens.Raw

namespace Evidence.DeliveryDiagnostics

open Lean (Json)
open Evidence.Screens (allowed atField closed nullable)

def byteString (value : Json) : Except String ByteArray := do
  let encoded ← value.getStr?
  let digit (c : Char) : Except String Nat :=
    if '0' ≤ c && c ≤ '9' then pure (c.toNat - '0'.toNat)
    else if 'a' ≤ c && c ≤ 'f' then pure (c.toNat - 'a'.toNat + 10)
    else throw "expected lowercase hexadecimal"
  let mut remaining := encoded.toList
  let mut result := ByteArray.empty
  for _ in [:encoded.length / 2] do
    let high :: low :: tail := remaining | throw "incomplete hexadecimal byte"
    result := result.push (UInt8.ofNat ((← digit high) * 16 + (← digit low)))
    remaining := tail
  unless remaining.isEmpty do throw "incomplete hexadecimal byte"
  return result

private def array (decode : Json → Except String α) (value : Json) : Except String (List α) := do
  (← value.getArr?).toList.mapM decode

private def str (value : Json) (key : String) := atField value key Json.getStr?
private def int (value : Json) (key : String) := atField value key Json.getInt?
private def nat (value : Json) (key : String) := atField value key Json.getNat?
private def optStr (value : Json) (key : String) := atField value key (nullable Json.getStr?)
private def optInt (value : Json) (key : String) := atField value key (nullable Json.getInt?)

private def databaseIdentity (value : Json) : Except String Lifecycle.DatabaseIdentity := do
  closed value ["canonical_path", "instance_id", "device", "inode"]
  let path ← str value "canonical_path"
  unless path.startsWith "/" do throw "canonical database path must be absolute"
  let instanceId ← str value "instance_id"
  let device ← nat value "device"
  let inode ← nat value "inode"
  unless device < 2^64 && inode < 2^64 do throw "database file identity exceeds its range"
  return ⟨path, instanceId, ⟨device.toUInt64, inode.toUInt64⟩⟩

private def jsonColumn (value : Json) : Except String Json :=
  match value with
  | .str text => Json.parse text
  | .obj _ => pure value
  | _ => throw "expected JSON object or serialized JSON object"

private def fleetRow (value : Json) : Except String Storage.FleetRow := do
  return ⟨← int value "fleet_id", ← str value "name", ← str value "created_at",
    ← optStr value "deleted_at", ← optInt value "director_member_id",
    ← int value "last_window_ordinal"⟩

private def memberRow (value : Json) : Except String Storage.MemberRow := do
  return ⟨← int value "member_id", ← int value "fleet_id", ← str value "name",
    ← str value "description", ← str value "registered_at", ← str value "status"⟩

private def placementRow (value : Json) : Except String Storage.PlacementRow := do
  return ⟨← int value "member_id", ← str value "mux_session", ← str value "mux_server",
    ← str value "backend", ← str value "coding_agent", ← str value "created_at",
    ← int value "window_ordinal", ← str value "column_side", ← optStr value "mux_window_id",
    ← optStr value "mux_window_name", ← optStr value "mux_pane_id"⟩

private def showRun (value : Json) : Except String Cli.Member.ShowRun := do
  let identity : Cli.Doctor.MemberIdentity := {
    database := ← atField value "database_identity_json" (fun raw => jsonColumn raw >>= databaseIdentity)
    fleet := ← int value "fleet_id", member := ← int value "member_id"
    director := ← int value "director_member_id", run := ← int value "run_id"
    ownerEpoch := ← int value "owner_epoch", launchNonce := ← str value "launch_nonce" }
  let view : Cli.Member.RuntimeView := {
    id := identity.run, epoch := identity.ownerEpoch
    mode := ← str value "resolved_mode", status := ← str value "status"
    lastHealth := ← optStr value "last_health_at", coverage := ← str value "coverage"
    ownerKind := ← str value "owner_kind", ownerPid := ← int value "owner_pid"
    ownerIdentity := ← str value "owner_start_identity"
    runnerPid := ← optInt value "runner_pid", runnerIdentity := ← optStr value "runner_start_identity"
    childPid := ← optInt value "child_pid", childIdentity := ← optStr value "child_start_identity" }
  return ⟨view, identity⟩

def decodeDirectorIdentity (value : Json) : Except String DirectorStatus.Identity := do
  closed value ["database_identity", "session_id", "runner_pid", "runner_start_identity",
    "native_pid", "native_start_identity", "fleet_id", "director_id"]
  let db ← atField value "database_identity" databaseIdentity
  let process := fun pid started => do
    let id ← nat value pid
    unless id > 0 do throw "invalid status probe PID"
    pure (⟨id, ← atField value started Screens.nonblank⟩ : Lifecycle.ProcessIdentity)
  let fleet ← int value "fleet_id"
  let director ← int value "director_id"
  unless fleet > 0 && director > 0 do throw "invalid status probe member identity"
  return ⟨db, ← atField value "session_id" Screens.nonblank,
    ← process "runner_pid" "runner_start_identity", ← process "native_pid" "native_start_identity",
    fleet, director⟩

private def observedProcess (value : Json) : Except String Lifecycle.ProcessIdentity := do
  return ⟨← nat value "pid", ← str value "start_identity"⟩

private def geometry (value : Json) : Except String Cli.Member.ShowGeometry := do
  return ⟨← nat value "rows", ← nat value "columns", ← nat value "min_rows",
    ← nat value "min_columns", ← atField value "below_minimum" Json.getBool?⟩

private def observation (value : Json) : Except String Cli.Member.Observation := do
  return {
    visibility := ← str value "visibility", eligibility := ← str value "eligibility"
    degraded := ← atField value "degraded" Json.getBool?
    diagnostic := ← optStr value "diagnostic", writerDiagnostic := ← optStr value "writer_diagnostic"
    pendingCount := ← nat value "pending_count", gapCount := ← nat value "gap_count"
    gapOpenSince := ← optStr value "gap_open_since"
    geometry := ← atField value "geometry" (nullable geometry) }

private structure Probe where
  request : Option ByteArray
  reply : Option ByteArray
  elapsedMs : Nat

private def probe (value : Json) : Except String Probe := do
  closed value ["request_hex", "reply_hex", "elapsed_ms"]
  return ⟨← atField value "request_hex" (nullable byteString),
    ← atField value "reply_hex" (nullable byteString), ← nat value "elapsed_ms"⟩

private def memberProbe (run : Cli.Member.ShowRun) (actual : Probe) : Except String Cli.Member.Health := do
  let some sent := actual.request | throw "missing member health request"
  let request ← ControlFrame.decodeRequest sent
  let id := run.identity
  let expected : ControlFrame.Identity := ⟨← Lifecycle.databaseIdentityPreimage id.database,
    id.fleet.toNat, id.member.toNat, id.director.toNat, id.run.toNat, id.ownerEpoch.toNat, id.launchNonce⟩
  unless request.kind == "health" && request.identity == expected do
    throw "health probe request differs from the durable run identity"
  let some reply := actual.reply | throw "missing member health reply"
  let .result observed ← ControlFrame.decodeReply request reply | throw "expected member health result"
  let value ← Json.parse (← Wire.encode observed)
  return {
    identity := id, elapsedMs := actual.elapsedMs
    runner := ← atField value "runner" observedProcess
    child := ← atField value "child" (nullable observedProcess)
    observation := ← atField value "observation" (nullable observation)
    delivery := ← atField value "message_delivery" (nullable (fun delivery => do
      return ⟨← str delivery "state", ← int delivery "message_id"⟩)) }

private def directorBinding (fleet : Storage.FleetRow) (value : Json) :
    Except String Cli.Doctor.DirectorBinding := do
  let some director := fleet.director | throw "expected a fleet Director"
  unless (← optInt value "fleet_id") == some fleet.id do throw "Director binding fleet differs"
  let identity : Cli.Doctor.DirectorIdentity := {
    database := ← atField value "database_identity" (fun raw => jsonColumn raw >>= databaseIdentity)
    session := ← str value "session_id"
    fleet := fleet.id, director
    runner := ⟨← nat value "runner_pid", ← str value "runner_started_at"⟩
    native := ⟨← nat value "native_pid", ← str value "native_started_at"⟩ }
  let sampled ← match ← optStr value "delivery_state" with
    | none => pure none
    | some state =>
      pure (some (⟨state, ← str value "reason", ← optInt value "message_id"⟩ : Cli.Doctor.DirectorDelivery))
  return {
    identity, agent := ← str value "coding_agent", mux := ← str value "mux_backend"
    server := ← str value "mux_server", muxSession := ← str value "mux_session"
    window := ← str value "mux_window_id", pane := ← str value "mux_pane_id"
    observedAt := ← optStr value "observed_at", sampled
    geometry := none, lastUncertain := none }

private def statusIdentity (id : Cli.Doctor.DirectorIdentity) : DirectorStatus.Identity :=
  ⟨id.database, id.session, id.runner, id.native, id.fleet, id.director⟩

private def directorProbe (binding : Cli.Doctor.DirectorBinding) (actual : Probe) :
    Except String Cli.Doctor.DirectorProbe := do
  let id := binding.identity
  let expected := statusIdentity id
  if let some sent := actual.request then
    unless sent.data == (← DirectorStatus.request expected).data do
      throw "Director probe request differs from its durable binding"
  let result ← match actual.reply with
    | none => pure (.error "Director status probe received no reply")
    | some bytes => do
      unless actual.request.isSome do throw "Director status reply has no observed request"
      let .complete frame ← DirectorStatus.decodeFrame bytes | throw "incomplete Director status reply"
      let delivery ← DirectorStatus.decodeReply expected frame
      pure (.ok (id, ⟨delivery.state.text, delivery.reason, delivery.message⟩))
  return ⟨.ok true, .ok true, ⟨0, actual.elapsedMs * 1000000, result⟩, 0⟩

private def outputScenario (value : Json) : Except String DiagnosticScenario := do
  match ← value.getStr? with
  | "healthy_accounting_pending" => pure (.healthyDuring .accountingPending)
  | "healthy_fenced" => pure (.healthyDuring .fenced)
  | "original_database_recovery" => pure .originalDatabaseRecovery
  | "root_runtime_null" => pure .rootRuntimeNull
  | name => throw s!"unknown diagnostic output scenario {name}"

private def exceptionalName : ExceptionalDelivery → String
  | .accountingPending => "accounting_pending"
  | .fenced => "fenced"

private def statusDelivery (state reason : String) (message : Option Int) :
    Except String DirectorStatus.Delivery := do
  let typed ← match state with
    | "ready" => pure DirectorStatus.DeliveryState.ready
    | "held" => pure .held
    | "unavailable" => pure .unavailable
    | _ => throw "invalid Director delivery state"
  DirectorStatus.validateDelivery ⟨typed, reason, message⟩

private def contains (source detail : String) : Bool := (source.splitOn detail).length > 1

private def afterRead (text query : String) : Except String String := do
  let [_, tail] := text.splitOn query | throw s!"expected exactly one ordered read matching {query}"
  return tail

private def checkSql (sql : List String) (fleet member : Int) (run : Option Cli.Member.ShowRun) :
    Except String Unit := do
  let text := String.intercalate " " (Backend.words (String.intercalate "\n" sql))
  let schema := "FROM cafleet_database WHERE singleton_id=1"
  unless contains text schema do
    throw "missing database schema check before reading the member"
  let suffix := String.intercalate schema ((text.splitOn schema).drop 1)
  let suffix ← afterRead suffix s!"SELECT fleet_id, status FROM members WHERE member_id={member}"
  let suffix ← afterRead suffix s!"WHERE m.member_id={member} AND m.fleet_id={fleet} AND m.status='active'"
  let suffix ← afterRead suffix s!"FROM member_runs WHERE member_id={member} ORDER BY run_id DESC LIMIT 1"
  match run with
  | some run =>
    let suffix ← afterRead suffix s!"FROM member_runs WHERE run_id={run.identity.run}"
    let _ ← afterRead suffix
      s!"FROM member_runner_diagnostics WHERE run_id={run.identity.run} ORDER BY last_at DESC, diagnostic_id DESC LIMIT 5"
    pure ()
  | none =>
    let _ ← afterRead suffix s!"FROM director_sessions WHERE fleet_id={fleet}"
    pure ()

private def outputRecord (record : Json) : Except String DeliveryComparison := do
  closed record ["role", "format", "scenario", "status", "stdout", "stderr", "requests",
    "version", "database_url", "selected_database_path", "default_database_path", "member_id", "message_id", "fleet",
    "member", "director", "placement", "run", "director_session", "sql"]
  let role := if (← atField record "role" (allowed ["member", "director"])) == "member"
    then Runner.Role.member else .director
  let format := if (← atField record "format" (allowed ["text", "json"])) == "text"
    then OutputFormat.text else .json
  let scenario ← atField record "scenario" outputScenario
  let comparison := DeliveryComparison.diagnosticOutput role format scenario
  unless requiredDeliveryComparisons.contains comparison do throw "unexpected diagnostic output comparison"
  let id ← int record "member_id"
  let message ← optInt record "message_id"
  let version ← str record "version"
  let url ← str record "database_url"
  let path ← Storage.databasePath url
  let selectedPath ← str record "selected_database_path"
  let defaultPath ← optStr record "default_database_path"
  let fleet ← atField record "fleet" fleetRow
  let member ← atField record "member" memberRow
  let director ← atField record "director" memberRow
  let placement ← atField record "placement" placementRow
  let run ← atField record "run" (nullable showRun)
  let binding ← atField record "director_session" (nullable (directorBinding fleet))
  let calls ← atField record "requests" (array probe)
  let sql ← atField record "sql" (array Json.getStr?)
  checkSql sql fleet.id id run
  unless member.id == id && placement.member == id && fleet.director == some director.id &&
      (id == director.id) == (role == .director) do throw "diagnostic member identity or role differs"
  let canonical := (run.map (·.identity.database.canonicalPath)).or
    (binding.map (·.identity.database.canonicalPath))
  unless selectedPath.startsWith "/" && canonical.all (· == selectedPath) do
    throw "probe belongs to a different canonical database"
  let selected ← match role, run, binding, calls with
    | .member, some run, none, [call] => do
      let health ← memberProbe run call
      pure (some health, none)
    | .director, none, some binding, [call] => do
      pure (none, some (← directorProbe binding call))
    | .director, none, none, [] =>
      if scenario == .rootRuntimeNull then pure (none, none) else throw "missing Director status probe"
    | _, _, _, _ => throw "wrong diagnostic probe count or role"
  let (health, live) := selected
  let observedDelivery := (health.bind (·.delivery)).map (fun delivery => (delivery.state, delivery.message))
  let observedDelivery := observedDelivery.or (live.bind fun probe => do
    let (_, delivery) ← probe.live.result.toOption
    return (delivery.reason, ← delivery.message))
  match scenario with
  | .healthyDuring state =>
    let some message := message | throw "healthy diagnostic requires a message ID"
    unless observedDelivery == some (exceptionalName state, message) do
      throw "probe reply did not report the required delivery condition"
    if role == .member then
      unless health.any (fun value => value.observation.any (!·.degraded)) do
        throw "member probe must report healthy observation during exceptional delivery"
  | .originalDatabaseRecovery =>
    let some (_, reported) := observedDelivery | throw "missing recovery probe delivery"
    unless message == some reported && defaultPath != some selectedPath do
      throw "original database recovery requires a different selected database"
  | .rootRuntimeNull => pure ()
  | _ => throw "diagnostic output scenario has no output contract"
  let environment : Config.Environment := [("HOME", "/diagnostic-home".toUTF8)]
  let requestedDefault ← Config.defaultPath environment version
  let canonicalDefault : Config.Canonicalization := ⟨requestedDefault,
    defaultPath.elim (.error "default database absent") Except.ok⟩
  let stamp : Storage.WallTime := ⟨2026, 1, 1, 0, 0, 0, 0⟩
  let current : Storage.FileObservation := .existing
    ⟨.readable, .ok Storage.applicationId, .ok [⟨.table, "cafleet_database"⟩],
      .ok (some (.text version))⟩
  let showEvidence : Cli.Member.ShowEvidence := {
    probe := health.elim (.error "no member health reply") Except.ok
    directorBinding := .ok binding, directorProbe := live
    databaseIdentity := binding.map (·.identity.database)
    canonicalDefault := some canonicalDefault }
  let host : Cli.HostEvidence := {
    common := {
      release := ⟨version, ByteArray.empty, .ok [], .ok [], .ok [], []⟩
      wallTime := stamp, canonicalExecutable := "/bin/cafleet", stdoutWrites := [.written]
      environment, database := [{ path, preflight := current, opened := current, initialized := current }]
      rows := {
        fleets := [fleet], members := if member.id == director.id then [director] else [member, director]
        placements := [placement]
        runs := run.toList.map (fun row =>
          ⟨row.identity.member, row.identity.launchNonce, row.view.ownerIdentity,
            [.text "registered", .text row.identity.database.canonicalPath]⟩) } }
    setup := {}, messages := {}, control := {}, fleet := {}
    member := {
      showMember := fun memberId => if memberId == id then some showEvidence else none
      readRun := fun _ => Evidence.Screens.orError run "missing selected run snapshot" }
    doctor := {
      mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
      databaseIdentity := .error "member show fixture" } }
  let argv := ["--database-url", url, "member", "show", toString id] ++
    (if format == .json then ["--json"] else [])
  let observed : Evidence.CliBytes := ⟨← nat record "status", ← atField record "stdout" byteString,
    ← atField record "stderr" byteString⟩
  Evidence.checkCliBytes (argv.map String.toUTF8) host observed
  return comparison

private def sampleExchange (scenario : DiagnosticScenario) (record : Json) :
    Except String DeliveryComparison := do
  closed record ["scenario", "fleet", "director_session", "request", "now_ns", "selected"]
  let fleet ← atField record "fleet" fleetRow
  let stored ← record.getObjVal? "director_session"
  let binding ← directorBinding fleet stored
  let some observedAt := binding.observedAt | throw "missing stored observation timestamp"
  let some sampled := binding.sampled | throw "missing durable Director delivery sample"
  let delivery ← statusDelivery sampled.state sampled.reason sampled.message
  let sample : DirectorStatus.Sample :=
    ⟨observedAt, ⟨← nat stored "rows", ← nat stored "columns"⟩, none, delivery, none⟩
  let now ← int record "now_ns"
  let probe ← directorProbe binding (← atField record "request" probe)
  let live := probe.live.result >>= fun (_, delivery) =>
    statusDelivery delivery.state delivery.reason delivery.message
  let fresh ← (DirectorStatus.fresh now sample).mapError Cli.storageDetail
  match scenario with
  | .liveOverFreshPendingSample =>
    unless fresh && delivery.reason == "accounting_pending" &&
        (live.toOption.any (· != delivery)) && probe.live.finished < 150000000 do
      throw "live status must supersede a different fresh pending sample"
  | .freshSampleAfterProbeFailure =>
    unless fresh && !live.isOk do throw "sample fallback requires a failed probe and a fresh sample"
  | .staleSampleAfterProbeFailure =>
    let sampleTime ← (Storage.parseAgeTimestamp observedAt).mapError Cli.storageDetail
    unless sampleTime + 5000000000 < now && !live.isOk do
      throw "stale-sample case requires a failed probe and an expired observation"
  | _ => throw "unexpected sampled diagnostic exchange"
  let projected ← (DirectorStatus.selectEvidence now true live (some sample)).mapError Cli.storageDetail
  let independent ← atField record "selected" (nullable (fun value => do
    closed value ["source", "state", "message_id"]
    return (← str value "source", ← str value "state", ← int value "message_id")))
  let expected := projected.delivery.bind fun (source, delivery) =>
    if ["accounting_pending", "fenced"].contains delivery.reason then
      delivery.message.map fun id => (if source == .live then "live" else "sampled", delivery.reason, id)
    else none
  unless independent == expected do throw "selected Director status differs from the timed wire and stored sample"
  return .diagnosticExchange scenario

private inductive PeerEvent where
  | connect
  | send (bytes : ByteArray)
  | receive (bytes : ByteArray)
  | wouldBlock
  | eof

private structure PeerObservation where
  atMs : Nat
  id : Nat
  event : PeerEvent

private structure Peer where
  id : Nat
  connectedOrdinal : Nat
  sent : ByteArray := ByteArray.empty
  received : ByteArray := ByteArray.empty
  lastReplyOrdinal : Option Nat := none
  eofAt : Option Nat := none

private def peerObservation (value : Json) : Except String PeerObservation := do
  let tag ← str value "tag"
  closed value ["at_ms", "id", "tag", "bytes_hex"]
  let bytes ← atField value "bytes_hex" (nullable byteString)
  let event ← match tag, bytes with
    | "send", some bytes => pure (.send bytes)
    | "receive", some bytes => pure (.receive bytes)
    | "connect", none => pure .connect
    | "would_block", none => pure .wouldBlock
    | "eof", none => pure .eof
    | _, _ => throw s!"invalid peer observation {tag}"
  return ⟨← nat value "at_ms", ← nat value "id", event⟩

private def observePeers (events : List PeerObservation) : Except String (List Peer) := do
  let mut peers : List Peer := []
  let mut time := 0
  for (event, ordinal) in events.zipIdx do
    unless event.atMs ≥ time do throw "peer observations moved backwards in time"
    time := event.atMs
    let existing := peers.find? (·.id == event.id)
    let peer ← match event.event with
      | .connect =>
        unless existing.isNone do throw "duplicate observation of a peer connection"
        pure { id := event.id, connectedOrdinal := ordinal }
      | progress =>
        let some peer := existing | throw "socket event preceded the peer connection"
        unless peer.eofAt.isNone do throw "socket event occurred after EOF"
        match progress with
        | .send bytes =>
          unless !bytes.isEmpty && peer.received.isEmpty do throw "invalid outbound peer bytes"
          pure { peer with sent := peer.sent ++ bytes }
        | .receive bytes =>
          unless !bytes.isEmpty && !peer.sent.isEmpty do throw "unexpected unsolicited status bytes"
          pure { peer with received := peer.received ++ bytes, lastReplyOrdinal := some ordinal }
        | .wouldBlock => pure peer
        | .eof => pure { peer with eofAt := some time }
        | .connect => pure peer
    peers := peer :: peers.filter (·.id != peer.id)
  return peers

private def mismatchedRequest (expected : ByteArray) (peer : Peer) : Except String Bool := do
  let .complete wanted ← DirectorStatus.decodeFrame expected | throw "invalid model request"
  let .obj fields := wanted | throw "invalid model envelope"
  let .ok (.complete (.obj observed)) := DirectorStatus.decodeFrame peer.sent | return false
  unless observed.map Prod.fst == fields.map Prod.fst do return false
  let some (.str "message_delivery_status") := observed.lookup "op" | return false
  let some identity := observed.lookup "identity" | return false
  let some expectedIdentity := fields.lookup "identity" | throw "missing model request identity"
  return (← Wire.canonical identity) != (← Wire.canonical expectedIdentity)

private def socketExchange (scenario : DiagnosticScenario) (record : Json) :
    Except String DeliveryComparison := do
  closed record ["scenario", "fleet", "director_session", "delivery", "events"]
  let fleet ← atField record "fleet" fleetRow
  let binding ← atField record "director_session" (directorBinding fleet)
  let delivery ← atField record "delivery" (fun value => do
    closed value ["delivery_state", "reason", "message_id"]
    statusDelivery (← str value "delivery_state") (← str value "reason") (← optInt value "message_id"))
  let events ← atField record "events" (array peerObservation)
  let peers ← observePeers events
  let identity := statusIdentity binding.identity
  let request ← DirectorStatus.request identity
  let reply ← DirectorStatus.reply identity delivery
  let mut mismatched := false
  let mut successful : List Peer := []
  for peer in peers do
    unless !peer.sent.isEmpty do throw "missing observed peer request"
    if peer.sent.data == request.data then
      unless peer.received.data == reply.data do throw "Director status reply bytes differ"
      successful := peer :: successful
    else
      unless peer.received.isEmpty && peer.eofAt.isSome do throw "invalid status requester received a reply"
      mismatched := mismatched || (← mismatchedRequest request peer)
  match scenario with
  | .concurrentClients =>
    let overlap := successful.any fun left => successful.any fun right =>
      left.id != right.id &&
        left.lastReplyOrdinal.any (right.connectedOrdinal < ·) &&
        right.lastReplyOrdinal.any (left.connectedOrdinal < ·)
    unless overlap do throw "two overlapping client requests must receive valid replies"
  | .identityMismatch =>
    unless mismatched do throw "missing independently mismatched Director status request"
  | _ => throw "unexpected native socket comparison"
  return .diagnosticExchange scenario

private def platform (value : Json) : Except String Lifecycle.HostPlatform := do
  if (← allowed ["linux", "macos"] value) == "linux" then pure .linux else pure .macOS

private def namespaceExchange (scenario : DiagnosticScenario) (record : Json) :
    Except String DeliveryComparison := do
  closed record ["scenario", "platform", "fleet", "director_session", "socket_path",
    "namespace_identity", "ordinary_members_before", "ordinary_members_after", "member_run", "request"]
  let fleet ← atField record "fleet" fleetRow
  let binding ← atField record "director_session" (directorBinding fleet)
  let identity := statusIdentity binding.identity
  let socket ← str record "socket_path"
  let expected ← DirectorStatus.namespacePath (← atField record "platform" platform) identity
  unless socket == expected do throw "observed Director socket belongs to a different namespace"
  let manifest ← atField record "namespace_identity" (fun value => jsonColumn value >>= databaseIdentity)
  unless manifest == identity.database do throw "manifest identity differs from the Director database"
  let before ← nat record "ordinary_members_before"
  let after ← nat record "ordinary_members_after"
  unless before == 0 do throw "the Director status fixture must begin without ordinary members"
  let run ← record.getObjVal? "member_run"
  match scenario, run with
  | .directorBeforeMembers, .null =>
    unless after == 0 do throw "the early Director probe must precede the first ordinary member"
  | .firstMemberSameNamespace, .obj _ =>
    unless after == 1 do throw "expected the first ordinary member"
    let member ← showRun run
    unless member.identity.fleet == identity.fleet && member.identity.director == identity.director &&
        member.identity.member != identity.director && member.identity.database == manifest do
      throw "first member run belongs to a different database, fleet, or Director"
    let paths ← Lifecycle.runtimePaths manifest member.identity.run.toNat
    unless (← str run "runtime_path") == paths.runDir do
      throw "first member did not use the Director namespace"
  | _, _ => throw "namespace observations do not match the comparison"
  let checked ← directorProbe binding (← atField record "request" probe)
  unless checked.live.result.isOk && checked.live.finished < 150000000 do
    throw "missing successful on-time status probe on the observed socket"
  return .diagnosticExchange scenario

private def attachmentExchange (record : Json) : Except String DeliveryComparison := do
  closed record ["scenario", "platform", "selected_database", "attachment_before",
    "attachment_after", "requests"]
  let _ ← atField record "platform" platform
  let before ← record.getObjVal? "attachment_before"
  let after ← record.getObjVal? "attachment_after"
  closed before ["director_session", "placement", "fleet"]
  unless before == after do throw "repeated attachment changed durable rows"
  let selected ← atField record "selected_database" databaseIdentity
  let fleet ← atField before "fleet" fleetRow
  let binding ← atField before "director_session" (directorBinding fleet)
  let placement ← atField before "placement" placementRow
  unless binding.identity.database == selected && binding.identity.director == placement.member &&
      binding.agent == placement.agent && binding.mux == placement.backend &&
      binding.server == placement.server && binding.muxSession == placement.session &&
      some binding.window == placement.windowId && some binding.pane == placement.paneId do
    throw "repeated attachment must retain its original database and pane identity"
  let statements ← atField record "requests" (array Json.getStr?)
  let phase := statements.take (statements.length / 2)
  unless !phase.isEmpty && statements == phase ++ phase do
    throw "read-only attachment requests differ across the two calls"
  unless phase.all (fun statement =>
      let sql := Backend.trim statement
      sql.startsWith "SELECT " || ["PRAGMA schema_version", "PRAGMA application_id"].contains sql) &&
      phase.any (fun sql => contains sql "FROM runtime_database_identity WHERE singleton_id=1") do
    throw "attachment must compare the current database identity without mutation"
  return .diagnosticExchange .unchangedAttachment

private def stalledStep (value : Json) : Except String (String × Nat × Option ByteArray) := do
  let operation ← atField value "operation" (allowed ["connect", "send", "would_block", "regular_turn", "eof"])
  let fields := ["operation", "at_ms"]
  let bytes ← if operation == "send" then do
    closed value (fields ++ ["bytes_hex"])
    some <$> atField value "bytes_hex" byteString
  else closed value fields *> pure none
  return (operation, ← nat value "at_ms", bytes)

private def stalledExchange (record : Json) : Except String DeliveryComparison := do
  closed record ["scenario", "platform", "timeline", "regular_deadline_ms", "occupied_deadline_ms",
    "editor_frame_hex", "editor_before", "editor_after", "child_bytes_before", "child_bytes_after"]
  let _ ← atField record "platform" platform
  let steps ← atField record "timeline" (array stalledStep)
  let [("connect", connected, none), ("send", sent, some bytes), ("would_block", waiting, none),
      ("regular_turn", served, none), ("would_block", stillWaiting, none), ("eof", expired, none)] := steps
    | throw "stalled peer timeline lacks its partial request, occupied turn, or timeout"
  let .incomplete ← DirectorStatus.decodeFrame bytes | throw "stalled client must send an incomplete frame"
  let regular ← nat record "regular_deadline_ms"
  let occupied ← nat record "occupied_deadline_ms"
  unless !bytes.isEmpty && connected ≤ sent && sent ≤ waiting && waiting < served &&
      served == occupied && occupied < regular && served ≤ stillWaiting && stillWaiting < expired &&
      expired == connected + 100 do
    throw "stalled socket delayed the occupied turn or outlived its deadline"
  let before ← record.getObjVal? "editor_before"
  let after ← record.getObjVal? "editor_after"
  let rows ← nat before "rows"
  let cols ← nat before "cols"
  let editor ← str before "editor"
  let beforeAt ← (Storage.parseAgeTimestamp (← str before "now")).mapError Cli.storageDetail
  let afterAt ← (Storage.parseAgeTimestamp (← str after "now")).mapError Cli.storageDetail
  let message ← int before "message_id"
  unless (← nat before "inbox_due_in_ms") == regular - connected &&
      (← optInt before "draft_due_in_ms") == some (Int.ofNat (occupied - connected)) &&
      (← atField before "matching_header" Json.getBool?) &&
      (← atField before "screen_current" Json.getBool?) &&
      afterAt - beforeAt == Int.ofNat ((served - connected) * 1000000) &&
      (← nat after "inbox_due_in_ms") == regular - served &&
      (← nat after "screen_seq") == (← nat before "screen_seq") &&
      (← int after "message_id") == message &&
      (← nat after "rows") == rows && (← nat after "cols") == cols &&
      (← str after "editor") == editor &&
      (← atField after "matching_header" Json.getBool?) do
    throw "observed editor and deadlines differ across the occupied turn"
  let raw ← atField record "editor_frame_hex" byteString
  let frame := Terminal.snapshot (Terminal.feedFinal (← Terminal.initial rows cols) raw)
  let lines := frame.grid.toList.map (fun row =>
    String.intercalate "" (row.cells.toList.map (·.contents)))
  let some header := (editor.splitOn "\n").find? (contains · s!"[cafleet #{message} ")
    | throw "observed editor lacks the occupied message header"
  unless lines.any (contains · (Backend.trim header)) do
    throw "terminal frame does not contain the occupied message header"
  let childBefore ← atField record "child_bytes_before" byteString
  let childAfter ← atField record "child_bytes_after" byteString
  unless childAfter.data == (childBefore.push 13).data &&
      (← nat before "child_bytes") == childBefore.size && (← nat after "child_bytes") == childAfter.size do
    throw "occupied turn must append exactly one Enter to the previous child bytes"
  return .diagnosticExchange .stalledClientThroughOccupiedDeadline

private def exchangeRecord (record : Json) : Except String DeliveryComparison := do
  match ← str record "scenario" with
  | "live_over_fresh_pending_sample" => sampleExchange .liveOverFreshPendingSample record
  | "fresh_sample_after_probe_failure" => sampleExchange .freshSampleAfterProbeFailure record
  | "stale_sample_after_probe_failure" => sampleExchange .staleSampleAfterProbeFailure record
  | "concurrent_clients" => socketExchange .concurrentClients record
  | "identity_mismatch" => socketExchange .identityMismatch record
  | "director_before_members" => namespaceExchange .directorBeforeMembers record
  | "first_member_same_namespace" => namespaceExchange .firstMemberSameNamespace record
  | "unchanged_attachment" => attachmentExchange record
  | "stalled_client_through_occupied_deadline" => stalledExchange record
  | name => throw s!"unknown local diagnostic exchange {name}"

private def jsonLines (file : System.FilePath) : IO (List Json) := do
  let some source := String.fromUTF8? (← IO.FS.readBinFile file)
    | throw <| IO.userError s!"{file}: expected UTF-8 JSONL"
  let "" :: records := (source.splitOn "\n").reverse
    | throw <| IO.userError s!"{file}: truncated JSONL"
  records.reverse.zipIdx.mapM fun (line, index) =>
    match Json.parse line with
    | .ok record => pure record
    | .error cause => throw <| IO.userError s!"{file}:{index + 1}: {cause}"

private def loadRecords (file : System.FilePath) (decode : Json → Except String DeliveryComparison) :
    IO (List (DeliveryComparison × List ComparedObservation)) := do
  let records ← jsonLines file
  records.zipIdx.mapM fun (record, index) =>
    match decode record with
    | .ok comparison => pure (comparison, comparison.observables)
    | .error cause => throw <| IO.userError s!"{file}:{index + 1}: {cause}"

def loadOutput (root : System.FilePath) : IO (List (DeliveryComparison × List ComparedObservation)) :=
  loadRecords (root / "output.jsonl") outputRecord

def loadLocal (root : System.FilePath) : IO (List (DeliveryComparison × List ComparedObservation)) := do
  let outputs ← loadOutput root
  let exchanges ← loadRecords (root / "exchange.jsonl") exchangeRecord
  return outputs ++ exchanges

end Evidence.DeliveryDiagnostics
