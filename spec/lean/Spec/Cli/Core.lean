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
    let path ← appResult (Storage.databasePath selected.databaseURL)
    request "inspect database" [host.resolvePath path]
    let observed ← databaseEvidence host path
    storageResult (Storage.requireCurrent path host.release.version observed.preflight)
    request "open database" [host.resolvePath (Storage.plainFilename path)]
    storageResult (Storage.requireCurrent path host.release.version observed.opened)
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

def prepareInvocation (host : CommonHost) (inv : Invocation) : Execution Invocation := do
  if inv.command == .launch then
    if (← inv.requiredText "<COMMAND>").isEmpty then
      throw (Failure.usage "cafleet launch requires a command after --")
    return inv
  let selected ← settings host inv
  if inv.command == .memberPress then
    let _ ← liftExcept ((Multiplexer.parseKeys (inv.texts "<KEY>")).mapError Failure.usage)
  if inv.command == .doctor || inv.command == .setup || inv.command == .memberRun then return inv
  openInvocation host inv selected
  requireDirector inv
  if inv.command == .memberExec then
    let body ← resolveExec host inv
    let args := inv.arguments.filter fun (name, _) => name != "--file" && name != "<COMMAND>"
    return { inv with arguments := args ++ [("<COMMAND>", .text body)] }
  return inv

structure MessageEvidence where
  beginWrite : Option (Except Broker.Error Unit) := none
  commit : Option Broker.CommitObservation := none

private def messageRow (row : Storage.Message) : Formatting.Message :=
  ⟨row.id, row.sender, row.recipient, row.createdAt, row.status.asText, row.statusTimestamp, row.text⟩

def messageCommand (host : CommonHost) (evidence : MessageEvidence) (inv : Invocation) :
    Execution Nat := do
  let db := (← get).storage
  let json := inv.flag "--json"
  match inv.command with
  | .messageShow =>
    let id ← inv.requiredInteger "<MESSAGE_ID>"
    request "read message" [toString id]
    let row ← brokerResult (Broker.showMessage db id)
    emit host (Formatting.message (messageRow row) json)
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
    emit host (Formatting.sentMessage (messageRow row) json)
    return 0
  | _ => throw (Failure.missingEvidence "message command routing")

structure SetupEvidence where
  fault : Option Release.SetupFault := none

private def setupBackend (value : String) : Execution Config.Backend :=
  match Backend.resolve value with
  | some .claude => pure .claude
  | some .codex => pure .codex
  | some .opencode => pure .opencode
  | none => throw (Failure.missingEvidence "validated setup backend")

private def checkSetupPreflight (path version : String) (file : Storage.FileObservation) :
    Execution Unit := do
  if (← storageResult (Storage.classify version file)) == .incompatible then
    throw (storageFailure (.incompatible path))

private def setupParent (path : String) : Option String := do
  let reversed := (path.splitOn "/").reverse.dropWhile (fun part => part.isEmpty || part == ".")
  let _ :: rest := reversed | none
  let remaining := rest.dropWhile String.isEmpty
  let parent := String.intercalate "/" remaining.reverse
  if parent.isEmpty then
    if path.startsWith "/" then some "/" else none
  else
    some parent

def setupCommand (host : CommonHost) (evidence : SetupEvidence) (inv : Invocation) :
    Execution Nat := do
  let version := host.release.version
  let database ← appResult (Config.selectDatabase host.environment version inv.databaseUrl)
  let path ← appResult (Storage.databasePath database.databaseURL)
  let observed ← databaseEvidence host path
  let absolute := host.resolvePath path
  if let some parent := setupParent path then
    request "create database directories" [host.resolvePath parent]
    appResult (observed.createParent.mapError fun cause => s!"cannot create {parent}: {cause}")
  request "inspect database" [absolute]
  checkSetupPreflight path version observed.preflight
  request "open database for setup" [host.resolvePath (Storage.plainFilename path)]
  let schemaStatus ← storageResult (Storage.classify version observed.opened)
  let initialized ← match schemaStatus with
    | .current => pure false
    | .empty => do
      request "initialize database schema" [absolute]
      appResult (observed.applySchema.mapError fun cause => "database initialization failed: " ++ cause)
      record (.commit "setup schema")
      request "revalidate database schema" [absolute]
      storageResult (Storage.requireCurrent path version observed.initialized)
      pure true
    | .absent => throw (storageFailure .missingDatabase)
    | .incompatible => throw (storageFailure (.incompatible path))
  let embedded ← appResult (Release.embed host.release)
  let selected ← (inv.texts "--coding-agent").mapM setupBackend
  if let some ⟨_, .stdout _, _⟩ := evidence.fault then
    throw (Failure.missingEvidence "setup stdout outcome in CommonHost.stdoutWrites")
  let plan := Release.setupPlan host.release embedded
    ⟨host.environment, inv.databaseUrl, selected, host.canonicalExecutable⟩ initialized evidence.fault
  for effect in plan.effects do
    match effect with
    | .stdout text => emitBytes host text.toUTF8
    | action => record (.setup action)
  if let some cause := plan.error then throw (Failure.app cause)
  return 0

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

attribute [spec_entry] settings openInvocation requireDirector prepareInvocation messageCommand
  setupCommand rejectSyntax

end Cli
