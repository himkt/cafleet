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

structure DatabaseEvidence where
  path : String
  preflight : Storage.FileObservation
  opened : Storage.FileObservation
  initialized : Storage.FileObservation
  createParent : Except String Unit := .ok ()
  applySchema : Except String Unit := .ok ()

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
  match writer with
  | .written =>
    modify fun state => { state with
      effects := state.effects ++ [.stdout bytes]
      stdout := state.stdout ++ bytes }
  | .brokenPipe => pure ()
  | .failed detail => throw (Failure.app ("failed to write output: " ++ detail))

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

def storageFailure (error : Storage.Error) : Failure :=
  Failure.app (match error with
    | .sqlite cause => s!"database error: {cause}"
    | .wrongType field => s!"invalid stored value for {field}: unexpected SQLite value"
    | .invalidUtf8 field => s!"invalid stored value for {field}: not valid UTF-8"
    | .invalidValue field value => s!"invalid stored value for {field}: {value}"
    | .arity projection => s!"invalid stored value for {projection}: unexpected column count"
    | .missingDatabase => "no cafleet database; run 'cafleet setup'"
    | .incompatible path =>
      s!"database format is incompatible at '{path}'; choose an empty database path and run 'cafleet setup'.")

def brokerFailure (error : Broker.Error) : Failure :=
  match error with
  | .application detail => Failure.app detail
  | .storage cause => storageFailure cause
  | .queue cause => Failure.app s!"queue operation failed: {reprStr cause}"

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
