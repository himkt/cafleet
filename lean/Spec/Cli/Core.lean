import Spec.Cli.Execution
import Spec.Cli.Presentation
import Spec.Multiplexer

namespace Cli

def settings (host : CommonHost) (inv : Invocation) : Execution Config.Settings := do
  if inv.databaseUrl.isNone then request "read environment" ["HOME"]
  appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)

def databaseEvidence (host : CommonHost) (path : String) : Execution DatabaseEvidence := do
  let absolute := host.resolvePath path
  let some observed := host.database.find? (·.path == absolute) |
    throw (Failure.missingEvidence s!"database {absolute}")
  pure observed

private def databaseContext (inv : Invocation) : String :=
  match inv.command with
  | .memberPress => match inv.integer "<MEMBER_ID>" with
    | some id => s!"keys were not dispatched to member {id}.\n"
    | none => ""
  | .permissionInspect | .permissionRespond =>
    Context.line { runId := inv.integer "--expected-run-id"
                   interactionId := inv.integer "<INTERACTION_ID>" }
  | _ => ""

def openInvocation (host : CommonHost) (inv : Invocation) (selected : Config.Settings) :
    Execution Unit := do
  try
    let path ← appResult (Config.databasePath selected.databaseURL)
    request "inspect database" [host.resolvePath path]
    let observed ← databaseEvidence host path
    let preflight ← appResult (← preflightDatabase path host.release.version observed)
    appResult (requireCurrentDatabase path preflight)
    request "open database" [host.resolvePath (Config.sqliteFilename path)]
    let live ← appResult (← classifyLiveDatabase path host.release.version .readWrite true observed)
    appResult (requireCurrentDatabase path live)
  catch failure =>
    throw { failure with diagnostics := failure.diagnostics ++ databaseContext inv }

private def guardedSubject (inv : Invocation) : Execution (Option (Int × Option Int)) := do
  let state ← get
  match inv.command with
  | .memberPrompt | .memberExec | .memberPress =>
    let id ← inv.requiredInteger "<MEMBER_ID>"
    let member := state.storage.members.find? (fun row => row.id == id && row.status == "active")
    return some (id, member.map (·.fleet))
  | .inputReconcile =>
    let id ← inv.requiredInteger "<INPUT_ID>"
    let run := state.runtime.find? fun run =>
      run.inputs.any fun row =>
        Int.ofNat row.receipt.id == id && row.receipt.runId == run.run.owner.runId
    return some (id, run.map (fun data => Int.ofNat data.run.fleetId))
  | .permissionRespond =>
    let id ← inv.requiredInteger "<INTERACTION_ID>"
    let run := state.runtime.find? fun run =>
      run.interactions.any fun row =>
        Int.ofNat row.id == id && row.runId == run.run.owner.runId
    return some (id, run.map (fun data => Int.ofNat data.run.fleetId))
  | _ => return none

def requireDirector (inv : Invocation) : Execution Unit := do
  let some (subject, fleet) ← guardedSubject inv | return ()
  let director ← inv.requiredInteger "--from-member-id"
  let command := String.intercalate " " inv.command.path
  request "resolve Director-only subject" [command, toString subject]
  let some fleet := fleet | return ()
  request "check root Director" [toString fleet, toString director]
  let rows := (← get).storage
  unless rows.fleets.any (fun row =>
    row.id == fleet && row.deletedAt.isNone && row.director == some director) do
    throw (Failure.app
      s!"'cafleet {command}' is a Director-only command and member {director} is not the root Director of fleet {fleet}; send the request to your Director.")

inductive PreparedInvocation where
  | launch (inv : Invocation)
  | press (inv : Invocation) (keys : List Multiplexer.Key)
  | database (inv : Invocation) (selected : Config.Settings)

def prepareDispatch (host : CommonHost) (inv : Invocation) : Execution PreparedInvocation := do
  if inv.command == .launch then
    if (← inv.requiredText "<COMMAND>").isEmpty then
      throw (Failure.usage "cafleet launch requires a command after --")
    return .launch inv
  let selected ← settings host inv
  let pressKeys ← if inv.command == .memberPress then
    some <$> liftExcept ((Multiplexer.parseKeys (inv.texts "<KEY>")).mapError Failure.usage)
    else pure none
  if inv.command == .doctor || inv.command == .setup || inv.command == .memberRun then
    return .database inv selected
  openInvocation host inv selected
  requireDirector inv
  if let some keys := pressKeys then return .press inv keys
  if inv.command == .memberExec then
    let body ← resolveExec host inv
    let args := inv.arguments.filter fun (name, _) => name != "--file" && name != "<COMMAND>"
    return .database { inv with arguments := args ++ [("<COMMAND>", .text body)] } selected
  return .database inv selected

inductive MessageStatementFailure where
  | rolledBack (cause : Broker.Error)
  | active (cause : Broker.Error) (cleanup : Except Broker.Error Unit)

structure MessageEvidence where
  beginWrite : Option (Except Broker.Error Unit) := none
  commit : Option Broker.CommitObservation := none
  statement : Option (Except MessageStatementFailure Unit) := none

private def messageRow (row : Storage.Message) : Formatting.Message :=
  ⟨row.id, row.sender, row.recipient, row.createdAt, row.status.asText, row.statusTimestamp, row.text⟩

private def requireMessageStatement (evidence : MessageEvidence) : Execution Unit := do
  let some statement := evidence.statement |
    throw (Failure.missingEvidence "message write statement result")
  match statement with
  | .ok () => pure ()
  | .error (.rolledBack cause) => throw (brokerFailure cause)
  | .error (.active cause cleanup) =>
    request "roll back SQLite transaction" []
    match cleanup with
    | .ok () => throw (brokerFailure cause)
    | .error cleanupCause =>
      modify fun state => { state with messageRollbackUnconfirmed := true }
      throw (Failure.app s!"{brokerDetail cause}\nfailed to roll back message transaction: {brokerDetail cleanupCause}")

def readPublicMessageSelected (host : CommonHost) (selected : Config.Settings)
    (rows : Storage.Rows) (id : Int) : Execution Storage.Message := do
  let path ← appResult (Config.databasePath selected.databaseURL)
  let database ← databaseEvidence host path
  match database.messageReads.filter (fun entry => entry.1 == id) with
  | [] => brokerResult (Broker.showMessage rows id)
  | [(_, result)] =>
    let some columns ← storageResult result | throw (Failure.app s!"Message {id} not found")
    storageResult (Storage.decodeMessageRead id columns)
  | _ => throw (Failure.missingEvidence s!"ambiguous database read for message {id}")

@[spec_entry] def readPublicMessage (host : CommonHost) (inv : Invocation)
    (rows : Storage.Rows) (id : Int) : Execution Storage.Message := do
  let selected ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
  readPublicMessageSelected host selected rows id

def openedDatabaseIdentity (host : CommonHost) (selected : Config.Settings) :
    Execution Lifecycle.DatabaseIdentity := do
  let path ← appResult (Config.databasePath selected.databaseURL)
  let database ← databaseEvidence host path
  let some identity := database.identity
    | throw (Failure.missingEvidence "opened database identity")
  pure identity

private def eventOwnership (rows : Storage.Rows) (run : Events.Run) :
    Execution Events.HistoricalOwnership := do
  let readMember (id : Nat) : Execution Storage.MemberRow :=
    match rows.members.find? (fun row => row.id == Int.ofNat id) with
    | some member => pure member
    | none => throw (Failure.app "database error: Query returned no rows")
  let member ← readMember run.memberId
  let director ← readMember run.directorId
  let some fleetRow := rows.fleets.find? (·.id == Int.ofNat run.fleetId)
    | throw (Failure.app (Events.invalid "member_runs.fleet_id" "fleet missing"))
  let fleet ← storageResult (Storage.decodeFleet fleetRow)
  let memberStatus ← storageResult (Storage.memberStatus member.status)
  let directorStatus ← storageResult (Storage.memberStatus director.status)
  return ⟨member.fleet.toNat, director.fleet.toNat, fleet.director.toNat, memberStatus == .active,
    fleet.deletedAt.isNone, directorStatus == .active⟩

def eventReadContext (host : CommonHost) (selected : Config.Settings) (rows : Storage.Rows)
    (state : Events.State) : Execution Events.ReadContext := do
  let database ← openedDatabaseIdentity host selected
  let history ← eventOwnership rows state.run
  return ⟨database, history, state.inputs.map (·.receipt)⟩

def eventMessage (row : Storage.Message) : Except String Events.Message := do
  Events.require (0 < row.id && 0 < row.sender && 0 < row.recipient)
    "message_id" "positive event envelope identifiers required"
  return ⟨row.id.toNat, row.sender.toNat, row.recipient.toNat, row.text⟩

def eventLinks (runtime : List Events.State) (id : Nat) : List (Events.State × Events.Row) :=
  runtime.flatMap fun state =>
    (state.events.filter (·.notification == .inbox id)).map (state, ·)

private def verifiedMessageEvent (host : CommonHost) (selected : Config.Settings)
    (rows : Storage.Rows) (runtime : List Events.State) (message : Storage.Message) :
    Execution (Option Nat) := do
  match eventLinks runtime message.id.toNat with
  | [] => pure none
  | [(state, row)] =>
    let context ← eventReadContext host selected rows state
    let original ← appResult (eventMessage message)
    let event ← appResult (Events.validateMessageRead state context row original)
    return some event.id
  | _ => throw (Failure.app (Events.invalid "message_id" "event/message association is ambiguous"))

private def messageCommandWithRead (host : CommonHost) (evidence : MessageEvidence) (inv : Invocation)
    (selected : Config.Settings) :
    Execution Nat := do
  let db := (← get).storage
  let json := inv.flag "--json"
  match inv.command with
  | .messageShow =>
    let id ← inv.requiredInteger "<MESSAGE_ID>"
    request "read message" [toString id]
    let row ← readPublicMessageSelected host selected db id
    let event ← verifiedMessageEvent host selected db (← get).runtime row
    emit host (Formatting.message (messageRow row) event json)
    return 0
  | .messageSend =>
    let sender ← inv.requiredInteger "--from-member-id"
    let recipient ← inv.requiredInteger "--to-member-id"
    let body ← resolveBody host inv "<TEXT>"
    request "begin SQLite transaction" ["IMMEDIATE"]
    let some beginResult := evidence.beginWrite |
      throw (Failure.missingEvidence "message write transaction begin")
    let stamp := host.wallTime.stamp
    let result ← match beginResult with
    | .error cause => pure (Broker.finish db (.error cause) .confirmed)
    | .ok () => do
      request "validate and insert message" [toString sender, toString recipient, body]
      requireMessageStatement evidence
      let candidate := Broker.send db sender recipient body stamp
      match candidate with
      | .error cause =>
        request "roll back SQLite transaction" []
        pure (Broker.finish db (.error cause) .confirmed)
      | .ok update =>
        request "commit SQLite transaction" []
        let some commit := evidence.commit |
          throw (Failure.missingEvidence "message write transaction commit")
        match commit with
        | .confirmed | .lost .destination _ => record (.commit "message send")
        | _ => pure ()
        pure (Broker.finish db (.ok update) commit)
    modify fun state => { state with storage := result.rows }
    let row ← brokerResult result.reply
    emit host (Formatting.sentMessage row.id sender recipient stamp json)
    return 0
  | _ => throw (Failure.missingEvidence "message command routing")

def messageCommand (host : CommonHost) (evidence : MessageEvidence) (inv : Invocation) :
    Execution Nat := do
  let selected ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
  messageCommandWithRead host evidence inv selected

def messageCommandSelected (host : CommonHost) (evidence : MessageEvidence) (inv : Invocation)
    (selected : Config.Settings) : Execution Nat :=
  messageCommandWithRead host evidence inv selected

structure SetupEvidence where
  fault : Option Release.SetupFault := none
  initialTargets : List Release.SetupTarget := []

private def setupBackend (value : String) : Execution Config.Backend :=
  match Backend.resolve value with
  | some .claude => pure .claude
  | some .codex => pure .codex
  | some .opencode => pure .opencode
  | none => throw (Failure.missingEvidence "validated setup backend")

@[spec_entry] def initializeSetup (absolute path version : String) (observed : DatabaseEvidence) :
    Execution Bool := do
  let init := observed.initialization.getD
    { locked := observed.opened, applySchema := observed.applySchema }
  let phase := fun outcome => appResult (outcome.mapError fun cause : String =>
    s!"database initialization failed: {cause}")
  request "begin setup transaction" [absolute, "IMMEDIATE"]
  match init.beginImmediate with
  | .error (.incompatible _) => throw (storageFailure (.incompatible path))
  | .error (.sqlite cause) => phase (.error cause)
  | .error cause => throw (storageFailure cause)
  | .ok () => pure ()
  let applied ← try
    request "classify locked setup database" [absolute]
    match ← storageResult (Storage.classify version init.locked) with
    | .current => pure false
    | .absent => throw (storageFailure .missingDatabase)
    | .incompatible => throw (storageFailure (.incompatible path))
    | .empty => do
      request "initialize database schema" [absolute]
      phase init.applySchema
      request "insert database version" [absolute, "1", version]
      phase init.insertVersion
      request "validate setup candidate" [absolute]
      storageResult (Storage.requireCurrent path version observed.initialized)
      request "commit setup transaction" [absolute]
      phase init.commit
      pure true
    catch failure =>
      request "roll back setup transaction" [absolute]
      throw failure
  if applied then
    record (.commit "setup schema")
    modify fun state => { state with initializedDatabase := some (absolute, observed.initialized) }
  else
    request "roll back setup transaction" [absolute]
  return applied

private def setupParent (path : String) : Option String := do
  let reversed := (path.splitOn "/").reverse.dropWhile (fun part => part.isEmpty || part == ".")
  let _ :: rest := reversed | none
  let remaining := rest.dropWhile String.isEmpty
  let parent := String.intercalate "/" remaining.reverse
  if parent.isEmpty then
    if path.startsWith "/" then some "/" else none
  else
    some parent

def setupCommandSelected (host : CommonHost) (evidence : SetupEvidence) (inv : Invocation)
    (database : Config.Settings) :
    Execution Nat := do
  let version := host.release.version
  let _ ← appResult (Config.home host.environment)
  let path ← appResult (Config.databasePath database.databaseURL)
  let observed ← databaseEvidence host path
  let absolute := host.resolvePath path
  if let some parent := setupParent path then
    request "create database directories" [host.resolvePath parent]
    appResult (observed.createParent.mapError fun cause => s!"cannot create {parent}: {cause}")
  request "inspect database" [absolute]
  let preflight ← appResult (← preflightDatabase path version observed)
  if preflight == .incompatible then throw (storageFailure (.incompatible path))
  request "open database for setup" [host.resolvePath (Config.sqliteFilename path)]
  let schemaStatus ← appResult (← classifyLiveDatabase path version .create false observed)
  let initialized ← match schemaStatus with
    | .current => pure false
    | .empty => initializeSetup absolute path version observed
    | .absent => throw (storageFailure .missingDatabase)
    | .incompatible => throw (storageFailure (.incompatible path))
  request "revalidate database schema" [absolute]
  let some live := observed.liveRead |
    throw (Failure.missingEvidence "setup database live read")
  storageResult (Storage.requireCurrent path version live)
  let embedded ← appResult (Release.embed host.release)
  let selected ← (inv.texts "--coding-agent").mapM setupBackend
  if let some fault := evidence.fault then
    if let .stdout _ := fault.effect then
      throw (Failure.missingEvidence "setup stdout outcome in CommonHost.stdoutWrites")
  let executable := match host.executableResolutionError with
    | none => .ok host.canonicalExecutable
    | some cause => .error cause
  let plan := Release.setupPlanWithSelection host.release embedded
    ⟨host.environment, inv.databaseUrl, selected, executable⟩ (.ok database) initialized
    evidence.fault evidence.initialTargets
  if evidence.fault.isSome && !plan.faultApplied then
    throw (Failure.missingEvidence "valid setup fault at the requested filesystem operation")
  for effect in plan.effects do
    match effect with
    | .stdout text => emitBytes host text.toUTF8
    | action => record (.setup action)
  if let some cause := plan.error then throw (Failure.app cause)
  return 0

def setupCommand (host : CommonHost) (evidence : SetupEvidence) (inv : Invocation) :
    Execution Nat := do
  let database ← appResult (Config.selectDatabase host.environment host.release.version inv.databaseUrl)
  setupCommandSelected host evidence inv database

def rejectSyntax (host : CommonHost) (diagnostic : Diagnostic) : Execution Nat := do
  match diagnostic with
  | .version =>
    emitBytes host (Release.versionLine host.release.version).toUTF8
    return 0
  | .help path true =>
    emitBytes host (help path).toUTF8
    return 0
  | .help path false =>
    emitStderr (help path).toUTF8
    return 2
  | diagnostic =>
    if let some headline := diagnostic.headline then
      emitStderr (Formatting.parseError headline).toUTF8
    return 2

attribute [spec_entry] settings openInvocation requireDirector prepareDispatch messageCommand
  setupCommand rejectSyntax

end Cli

attribute [guide_entry] Cli.settings Cli.rejectSyntax Cli.requireDirector Cli.prepareDispatch
  Cli.setupCommand Cli.openInvocation Cli.initializeSetup Cli.messageCommand Cli.readPublicMessage
