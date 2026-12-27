import Spec.Cli.Parse
import Spec.Formatting
import Spec.Broker
import Spec.Release
import Spec.Events
import Spec.Multiplexer.Lock

namespace Cli

inductive FileRead where
  | bytes (value : ByteArray)
  | notRegular (cause : String)
  | unreadable (cause : String)

structure DatabaseCopyEvidence where
  elapsedMs : Nat := 0
  mainBefore : String
  mainAfter : String
  walBefore : Option String
  walAfter : Option String
  copied : Except String Bool := .ok true
  sourceMoved : Bool := false
  schema : Option Storage.FileObservation := none

structure DatabaseSnapshotEvidence where
  walBefore : Option String
  walAfterImmutable : Option String
  sharedIndex : Bool := false
  sharedRead : Except String (Option Storage.FileObservation) := .ok none
  sourceMoved : Bool := false
  lockElapsedMs : Nat := 0
  lockShared : Except String Unit := .ok ()
  privateDirectory : Except String Unit := .ok ()
  copies : List DatabaseCopyEvidence := []

structure DatabaseInitializationEvidence where
  locked : Storage.FileObservation
  beginImmediate : Except Storage.Error Unit := .ok ()
  applySchema : Except String Unit := .ok ()
  insertVersion : Except String Unit := .ok ()
  commit : Except String Unit := .ok ()

structure DatabaseEvidence where
  path : String
  preflight : Storage.FileObservation
  opened : Storage.FileObservation
  initialized : Storage.FileObservation
  createParent : Except String Unit := .ok ()
  applySchema : Except String Unit := .ok ()
  snapshot : Option DatabaseSnapshotEvidence := none
  preflightInspect : Except String Unit := .ok ()
  preflightOpen : Except String Unit := .ok ()
  preflightPragmas : Except String Unit := .ok ()
  preflightElapsedMs : Nat := 0
  liveInspect : Except String Unit := .ok ()
  livePragmas : Except String Unit := .ok ()
  liveElapsedMs : Nat := 0
  liveRead : Option Storage.FileObservation := none
  initialization : Option DatabaseInitializationEvidence := none
  messageReads : List (Int × Except Storage.Error (Option (List Storage.Value))) := []
  identity : Option Lifecycle.DatabaseIdentity := none

structure CommonHost where
  release : Release.Inputs
  environment : Config.Environment := []
  cwd : String := "/"
  stdin : Except String ByteArray := .ok ByteArray.empty
  stdinTerminal : Bool := false
  stdoutTerminal : Bool := false
  files : List (String × FileRead) := []
  database : List DatabaseEvidence := []
  rows : Storage.Rows := {}
  runtime : List Events.State := []
  wallTime : Storage.WallTime
  canonicalExecutable : String
  stdoutWrites : List Formatting.WriteResult := []
  executableResolutionError : Option String := none

inductive Effect where
  | request (operation : String) (arguments : List String)
  | stdoutAttempt (bytes : ByteArray)
  | stdout (bytes : ByteArray)
  | stderr (bytes : ByteArray)
  | setup (effect : Release.SetupEffect)
  | commit (operation : String)

structure Transition where
  effects : List Effect := []
  storage : Storage.Rows := {}
  runtime : List Events.State := []
  stdout : ByteArray := ByteArray.empty
  stderr : ByteArray := ByteArray.empty
  exitCode : Nat := 0
  stdoutAttempts : Nat := 0
  missingEvidence : Option String := none
  initializedDatabase : Option (String × Storage.FileObservation) := none
  messageRollbackUnconfirmed : Bool := false

def Transition.completeEvidence (transition : Transition) : Bool :=
  transition.missingEvidence.isNone

structure Failure where
  exitCode : Nat
  diagnostics : String
  absentEvidence : Option String := none

def Failure.app (detail : String) (context : String := "") : Failure :=
  ⟨1, Formatting.applicationError detail ++ context, none⟩

def Failure.usage (detail : String) : Failure := ⟨2, Formatting.applicationError detail, none⟩

def Failure.missingEvidence (detail : String) : Failure :=
  ⟨0, "", some detail⟩

abbrev Execution := ExceptT Failure (StateM Transition)

def record (effect : Effect) : Execution Unit :=
  modify fun state => { state with effects := state.effects ++ [effect] }

def request (operation : String) (arguments : List String) : Execution Unit :=
  record (.request operation arguments)

def emitStderr (bytes : ByteArray) : Execution Unit :=
  modify fun state => { state with
    effects := state.effects ++ [.stderr bytes]
    stderr := state.stderr ++ bytes }

def emitBytes (host : CommonHost) (bytes : ByteArray) : Execution Unit := do
  let index := (← get).stdoutAttempts
  modify fun state => { state with stdoutAttempts := index + 1 }
  record (.stdoutAttempt bytes)
  let some writer := host.stdoutWrites[index]? |
    throw (Failure.missingEvidence s!"stdout write {index + 1}")
  if let some acceptedBytes ← liftExcept ((writer.prefix bytes).mapError Failure.missingEvidence) then
    modify fun state => {
      state with effects := state.effects ++ [.stdout acceptedBytes], stdout := state.stdout ++ acceptedBytes }
  match writer with
  | .written | .brokenPipe _ => pure ()
  | .failed detail _ => throw (Failure.app ("failed to write output: " ++ detail))

def emit (host : CommonHost) (result : Formatting.Result) : Execution Unit :=
  match Formatting.render result with
  | .ok bytes => emitBytes host bytes
  | .error cause => throw (Failure.app cause)

def Invocation.requiredText (inv : Invocation) (name : String) : Execution String :=
  match (inv.texts name).head? with
  | some value => pure value
  | none => throw (Failure.missingEvidence ("parsed " ++ name))

def Invocation.requiredInteger (inv : Invocation) (name : String) : Execution Int :=
  match inv.integer name with
  | some value => pure value
  | none => throw (Failure.missingEvidence ("parsed " ++ name))

def storageDetail (error : Storage.Error) : String :=
  match error with
    | .sqlite cause => s!"database error: {cause}"
    | .wrongType field => s!"invalid stored value for {field}: unexpected SQLite value"
    | .invalidUtf8 field => s!"invalid stored value for {field}: not valid UTF-8"
    | .invalidValue field value => s!"invalid stored value for {field}: {value}"
    | .arity projection => s!"invalid stored value for {projection}: unexpected column count"
    | .missingDatabase => "no cafleet database; run 'cafleet setup'"
    | .incompatible path =>
      s!"database format is incompatible at '{path}'; choose an empty database path and run 'cafleet setup'."

def storageFailure (error : Storage.Error) : Failure := Failure.app (storageDetail error)

inductive DatabaseOpenMode where
  | readOnly | readWrite | create

private def DatabaseOpenMode.label : DatabaseOpenMode → String
  | .readOnly => "read-only existing"
  | .readWrite => "read-write existing"
  | .create => "read-write create"

private def databaseBudgetMs : Nat := Storage.busyTimeoutMs none

private def databaseTimeout : String := "operation exceeded its deadline"

def requireCurrentDatabase (path : String) : Storage.Classification → Except String Unit
  | .current => .ok ()
  | .absent | .empty => .error (storageDetail .missingDatabase)
  | .incompatible => .error (storageDetail (.incompatible path))

private def classifyDatabase (version : String) (schema : Storage.FileObservation) :
    Except String Storage.Classification :=
  (Storage.classify version schema).mapError storageDetail

private def classifyWithin (path version : String) (elapsedMs : Nat)
    (schema : Storage.FileObservation) : Execution (Except String Storage.Classification) := do
  if elapsedMs ≥ databaseBudgetMs then return .error databaseTimeout
  request "bound database wait" [path, toString (databaseBudgetMs - elapsedMs)]
  let result := classifyDatabase version schema
  request "restore database busy timeout" [path, toString databaseBudgetMs]
  return result

private def copyDatabaseSchema (path version : String) (sourceMoved : Bool) (earliestMs : Nat) :
    List DatabaseCopyEvidence → Execution (Except String Storage.Classification)
  | [] => throw (Failure.missingEvidence s!"private database snapshot attempt for {path}")
  | attempt :: rest => do
    if attempt.elapsedMs < earliestMs then
      throw (Failure.missingEvidence s!"monotonic private database snapshot timing for {path}")
    if attempt.elapsedMs ≥ databaseBudgetMs then return .error databaseTimeout
    request "copy private database snapshot" [path, "main", "wal if present"]
    match attempt.copied with
    | .error cause => return .error s!"cannot inspect database at '{path}': {cause}"
    | .ok copied =>
      if sourceMoved || attempt.sourceMoved then
        return .error s!"database changed while inspecting '{path}'"
      if copied && attempt.mainBefore == attempt.mainAfter && attempt.walBefore == attempt.walAfter then
        let some schema := attempt.schema |
          throw (Failure.missingEvidence s!"private database snapshot schema for {path}")
        request "read private database snapshot" [path, "read-only"]
        classifyWithin path version attempt.elapsedMs schema
      else
        let waitMs := min 10 (databaseBudgetMs - attempt.elapsedMs)
        request "retry private database snapshot" [path, toString waitMs]
        let next := attempt.elapsedMs + waitMs
        if next ≥ databaseBudgetMs then return .error databaseTimeout
        copyDatabaseSchema path version sourceMoved next rest

private def configureDatabase (path : String) (mode : DatabaseOpenMode)
    (outcome : Except String Unit) : Execution (Except String Unit) := do
  request "configure database connection" [path, mode.label, "foreign_keys=ON",
    s!"busy_timeout={databaseBudgetMs}"]
  return outcome.mapError fun cause => s!"failed to apply connection PRAGMAs: {cause}"

@[spec_entry] def preflightDatabase (path version : String) (observed : DatabaseEvidence) :
    Execution (Except String Storage.Classification) := do
  if let .error cause := observed.preflightInspect then
    return .error s!"cannot inspect database at '{path}': {cause}"
  if let .absent := observed.preflight then return .ok .absent
  request "open database for read-only preflight" [Config.sqliteFilename path]
  if let .error cause := observed.preflightOpen then
    return .error s!"failed to open database at '{path}': {cause}"
  if let .error cause ← configureDatabase path .readOnly observed.preflightPragmas then
    return .error cause
  let some snapshot := observed.snapshot |
    classifyWithin path version observed.preflightElapsedMs observed.preflight
  if snapshot.lockElapsedMs ≥ databaseBudgetMs then return .error databaseTimeout
  request "lock database main file shared" [path, toString (databaseBudgetMs - snapshot.lockElapsedMs)]
  if let .error cause := snapshot.lockShared then return .error cause
  if snapshot.walBefore.isNone then
    request "read immutable database main file" [path, "immutable=1", "no checkpoint on close"]
    if snapshot.walAfterImmutable.isNone && !snapshot.sourceMoved then
      return ← classifyWithin path version snapshot.lockElapsedMs observed.preflight
  if snapshot.walAfterImmutable.isSome && snapshot.sharedIndex then
    request "read database through read-only WAL index" [path, "readonly_shm=1", "no checkpoint on close"]
    match snapshot.sharedRead with
    | .error cause => return .error cause
    | .ok (some schema) =>
      if !snapshot.sourceMoved then return ← classifyWithin path version snapshot.lockElapsedMs schema
    | .ok none => pure ()
  request "create private database snapshot directory" ["0700"]
  if let .error cause := snapshot.privateDirectory then
    return .error s!"cannot inspect database at '{path}': {cause}"
  try
    copyDatabaseSchema path version snapshot.sourceMoved snapshot.lockElapsedMs snapshot.copies
  finally
    request "remove private database snapshot directory" []

@[spec_entry] def classifyLiveDatabase (path version : String) (mode : DatabaseOpenMode)
    (bounded : Bool) (observed : DatabaseEvidence) :
    Execution (Except String Storage.Classification) := do
  match mode with
  | .create => pure ()
  | .readOnly | .readWrite =>
    if let .error cause := observed.liveInspect then
      return .error s!"cannot inspect database at '{path}': {cause}"
  match observed.opened with
  | .absent => return .ok .absent
  | .failure (.sqlite cause) => return .error s!"failed to open database at '{path}': {cause}"
  | _ => pure ()
  if let .error cause ← configureDatabase path mode observed.livePragmas then
    return .error cause
  if bounded then
    classifyWithin path version observed.liveElapsedMs observed.opened
  else
    return classifyDatabase version observed.opened

def brokerDetail (error : Broker.Error) : String :=
  match error with
  | .application detail => detail
  | .storage cause => storageDetail cause
  | .queue cause => s!"queue operation failed: {reprStr cause}"

def brokerFailure (error : Broker.Error) : Failure := Failure.app (brokerDetail error)

def appResult (result : Except String α) : Execution α :=
  liftExcept (result.mapError fun cause => Failure.app cause)

private def signalName : Multiplexer.Lock.Signal → String
  | .int => "SIGINT" | .term => "SIGTERM" | .hup => "SIGHUP" | .kill => "SIGKILL"

def signalExit (signal : Multiplexer.Lock.Signal) : Failure :=
  ⟨match signal with | .int => 130 | .term => 143 | .hup => 129 | .kill => 137, "", none⟩

def terminated (failure : Failure) : Bool :=
  [129, 130, 137, 143].contains failure.exitCode

def beginTerminationSpan (mask : Multiplexer.Lock.SignalMask) (setup : Except String Unit) :
    Execution Multiplexer.Lock.SignalMask := do
  request "defer termination signals" ["SIGINT", "SIGTERM", "SIGHUP"]
  appResult (Multiplexer.Lock.enterSpan mask setup)

def restoreTermination (span : Multiplexer.Lock.SignalMask)
    (signals : List Multiplexer.Lock.Signal) : Execution Multiplexer.Lock.SignalMask := do
  if signals.contains .kill then
    throw (Failure.missingEvidence "SIGKILL requires a specific interruption point")
  let pending := signals.foldl (fun current signal => (Multiplexer.Lock.deliverSignal current signal).1) span
  let (restored, delivered) ← appResult (Multiplexer.Lock.leaveSpan pending)
  request "restore termination signal mask" []
  for signal in delivered do request "deliver deferred signal" [signalName signal]
  if let some first := delivered.head? then throw (signalExit first)
  return restored

def withTerminationSpan (mask : Multiplexer.Lock.SignalMask) (setup : Except String Unit)
    (signals : List Multiplexer.Lock.Signal) (action : Execution α) :
    Execution (α × Multiplexer.Lock.SignalMask) := do
  let span ← beginTerminationSpan mask setup
  let result ← try action catch failure =>
    unless terminated failure do
      let _ ← restoreTermination span signals
    throw failure
  return (result, ← restoreTermination span signals)

def storageResult (result : Except Storage.Error α) : Execution α :=
  liftExcept (result.mapError storageFailure)

def brokerResult (result : Except Broker.Error α) : Execution α :=
  liftExcept (result.mapError brokerFailure)

def CommonHost.resolvePath (host : CommonHost) (path : String) : String :=
  if path.startsWith "/" then path else Config.joinPath host.cwd path

def readBody (host : CommonHost) (inv : Invocation) (positional : String) : Execution String := do
  match (inv.texts positional).head?, (inv.texts "--file").head? with
  | some text, none => pure text
  | none, some path =>
    let bytes ← if path == "-" then do
      request "read stdin" []
      appResult (host.stdin.mapError fun cause => "--file -: " ++ cause)
    else do
      let resolved := host.resolvePath path
      request "read file" [resolved]
      let some (_, observed) := host.files.find? (·.1 == resolved) |
        throw (Failure.missingEvidence s!"file {resolved}")
      match observed with
      | .bytes bytes => pure bytes
      | .notRegular cause =>
        throw (Failure.app s!"--file {path}: file does not exist or is not a regular file. ({cause})")
      | .unreadable cause => throw (Failure.app s!"--file {path}: file is not readable. ({cause})")
    appResult ((Wire.decodeUtf8 bytes).mapError fun _ => s!"--file {path}: file is not valid UTF-8.")
  | _, _ => throw (Failure.missingEvidence ("the parsed body source for " ++ positional))

def resolveBody (host : CommonHost) (inv : Invocation) (positional : String) : Execution String := do
  let text ← readBody host inv positional
  if !blank text then return text
  match (inv.texts "--file").head? with
  | none => throw (Failure.usage "text may not be empty.")
  | some "-" => throw (Failure.app "--file -: stdin is empty.")
  | some path => throw (Failure.app s!"--file {path}: file is empty.")

def validInputLine (text : String) : Bool :=
  !blank text && text.toList.all (fun c => 0x20 ≤ c.toNat && c.toNat != 0x7f)

def resolveExec (host : CommonHost) (inv : Invocation) : Execution String := do
  let text ← readBody host inv "<COMMAND>"
  let text := if (inv.texts "--file").isEmpty then text else
    match text.dropSuffix? "\r\n" with
    | some body => body.toString
    | none => (text.dropSuffix? "\n").map String.Slice.toString |>.getD text
  if validInputLine text then pure text else
    throw (Failure.usage "command must be one non-empty line without control characters.")

def runExecution (host : CommonHost) (action : Execution Nat) : Transition :=
  let (result, state) := action.run.run { storage := host.rows, runtime := host.runtime }
  match result with
  | .ok exitCode => { state with exitCode }
  | .error failure =>
    if terminated failure then { state with exitCode := failure.exitCode } else
    match failure.absentEvidence with
    | some detail => { state with missingEvidence := some detail }
    | none =>
      let bytes := failure.diagnostics.toUTF8
      { state with effects := state.effects ++ [.stderr bytes]
                   stderr := state.stderr ++ bytes, exitCode := failure.exitCode }

attribute [spec_entry] emit runExecution Transition.completeEvidence storageFailure readBody resolveBody
  resolveExec validInputLine withTerminationSpan restoreTermination

end Cli

attribute [guide_entry] Cli.Transition.completeEvidence Cli.runExecution Cli.emit Cli.readBody
  Cli.resolveBody Cli.resolveExec Cli.validInputLine Cli.preflightDatabase Cli.classifyLiveDatabase
  Cli.storageFailure Cli.withTerminationSpan Cli.restoreTermination
