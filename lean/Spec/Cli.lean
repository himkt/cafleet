import Spec.Cli.Core
import Spec.Cli.Control
import Spec.Cli.Doctor
import Spec.Cli.Fleet
import Spec.Cli.Member

namespace Cli

structure HostEvidence where
  common : CommonHost
  setup : SetupEvidence
  messages : MessageEvidence
  control : Control.Evidence
  doctor : Doctor.Evidence
  fleet : Fleet.Evidence
  member : Member.Evidence

private def dispatchDatabase (host : HostEvidence) (inv : Invocation) (selected : Config.Settings) :
    Execution Nat := do
  match inv.command with
  | .fleetCreate | .fleetList | .fleetShow | .fleetDelete =>
    Fleet.execute host.common host.fleet inv
  | .setup => setupCommandSelected host.common host.setup inv selected
  | .doctor => Doctor.executeSelected host.common host.doctor inv selected
  | .memberCreate | .memberDelete | .memberShow | .memberList =>
    Member.execute host.common host.member inv
  | .messageSend | .messageShow => messageCommandSelected host.common host.messages inv selected
  | .memberRun => Control.runMemberSelected host.common host.control inv selected
  | .memberPrompt | .memberExec | .memberCapture | .eventShow
  | .inputShow | .inputReconcile | .permissionInspect | .permissionRespond =>
    Control.execute host.common host.control inv
  | .launch | .memberPress => throw (Failure.missingEvidence "prepared database command")

private def dispatch (host : HostEvidence) (inv : Invocation) : Execution Nat := do
  match ← prepareDispatch host.common inv with
  | .launch inv => Fleet.execute host.common host.fleet inv
  | .press inv keys => Control.pressMemberPrepared host.common host.control inv keys
  | .database inv selected => dispatchDatabase host inv selected

private def execute (result : Except Diagnostic Invocation) (host : HostEvidence) : Execution Nat :=
  match result with
  | .ok inv => dispatch host inv
  | .error diagnostic => rejectSyntax host.common diagnostic

def run (argv : List String) (host : HostEvidence) : Transition :=
  runExecution host.common (execute (parse argv) host)

def runBytes (argv : List ByteArray) (host : HostEvidence) : Transition :=
  runExecution host.common (execute (parseBytes argv) host)

def admissible (argv : List String) (host : HostEvidence) : Bool :=
  (run argv host).completeEvidence

private def helpOutput (observed : Transition) (requested : Bool) : ByteArray :=
  if requested then
    (observed.effects.findSome? fun
      | .stdoutAttempt bytes => some bytes
      | _ => none).getD observed.stdout
  else observed.stderr

private def replayHelp (host : CommonHost) (observed : Transition)
    (path : List String) (requested : Bool) : Option Transition := do
  let bytes := helpOutput observed requested
  let text ← (Wire.decodeUtf8 bytes).toOption
  guard (validHelpRendering path text)
  return runExecution host do
    if requested then
      emitBytes host bytes
      return 0
    emitStderr bytes
    return 2

private def replayDiagnostic (host : CommonHost) (observed : Transition)
    (path : List String) (diagnostic : Diagnostic) : Option Transition := do
  let text ← (Wire.decodeUtf8 observed.stderr).toOption
  guard (diagnostic.acceptsRendering text && diagnostic.validUsage path text)
  return runExecution host do
    emitStderr observed.stderr
    return 2

private def replayRendered (argv : List ByteArray) (host : HostEvidence) (observed : Transition) :
    Option Transition := do
  match parseLocated argv with
  | .error (_, .help path requested) => replayHelp host.common observed path requested
  | .error (_, .version) => return runExecution host.common (rejectSyntax host.common .version)
  | .error (path, diagnostic) => replayDiagnostic host.common observed path diagnostic
  | .ok invocation => return runExecution host.common (dispatch host invocation)

private def checkProjection (actual observed : Transition) : Except String Unit := do
  if let some missing := actual.missingEvidence then
    throw ("missing CLI evidence: " ++ missing)
  unless actual.exitCode == observed.exitCode do throw "CLI exit code differs"
  unless actual.stdout.data == observed.stdout.data do throw "CLI stdout bytes differ"
  unless actual.stderr.data == observed.stderr.data do throw "CLI stderr bytes differ"

def compareOutput (argv : List ByteArray) (host : HostEvidence) (observed : Transition) :
    Except String Transition := do
  if let some missing := observed.missingEvidence then
    throw ("missing CLI evidence: " ++ missing)
  let some actual := replayRendered argv host observed
    | throw "CLI parser rendering differs"
  checkProjection actual observed
  return actual

def replayBytes (argv : List ByteArray) (host : HostEvidence) (observed : Transition) :
    Option Transition :=
  (compareOutput argv host observed).toOption

def acceptsBytes (argv : List ByteArray) (host : HostEvidence) (observed : Transition) : Prop :=
  replayBytes argv host observed = some observed

def checkDispatch (argv : List ByteArray) (host : HostEvidence) (observed : Transition) :
    Except String { checked : Transition // acceptsBytes argv host checked } := do
  match parsed : parseLocated argv with
  | .error (_, diagnostic) => throw s!"dispatch requires a parsed invocation: {repr diagnostic}"
  | .ok invocation =>
    let actual := runExecution host.common (dispatch host invocation)
    match complete : actual.missingEvidence with
    | some missing => throw ("missing CLI evidence: " ++ missing)
    | none =>
      if let some missing := observed.missingEvidence then
        throw ("missing CLI evidence: " ++ missing)
      checkProjection actual observed
      return ⟨actual, by
        simp [acceptsBytes, replayBytes, compareOutput, replayRendered, checkProjection, parsed,
          actual, show (runExecution host.common (dispatch host invocation)).missingEvidence = none from complete] <;>
          rfl⟩

attribute [spec_entry] run runBytes admissible acceptsBytes

end Cli

attribute [guide_entry] Cli.acceptsBytes Cli.run Cli.runBytes Cli.admissible
