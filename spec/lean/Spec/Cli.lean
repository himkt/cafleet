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

private def dispatch (host : HostEvidence) (inv : Invocation) : Execution Nat := do
  let inv ← prepareInvocation host.common inv
  match inv.command with
  | .launch | .fleetCreate | .fleetList | .fleetShow | .fleetDelete =>
    Fleet.execute host.common host.fleet inv
  | .setup => setupCommand host.common host.setup inv
  | .doctor => Doctor.execute host.common host.doctor inv
  | .memberCreate | .memberDelete | .memberShow | .memberList =>
    Member.execute host.common host.member inv
  | .messageSend | .messageShow => messageCommand host.common host.messages inv
  | .memberRun | .memberPrompt | .memberExec | .memberPress | .memberCapture | .eventShow
  | .inputShow | .inputReconcile | .permissionInspect | .permissionRespond =>
    Control.execute host.common host.control inv

private def execute (argv : List String) (host : HostEvidence) : Execution Nat :=
  match parse argv with
  | .ok inv => dispatch host inv
  | .error diagnostic => rejectSyntax host.common diagnostic

def run (argv : List String) (host : HostEvidence) : Transition :=
  runExecution host.common (execute argv host)

def runBytes (argv : List ByteArray) (host : HostEvidence) : Transition :=
  runExecution host.common do
    match argv.mapM Wire.decodeUtf8 with
    | .ok args => execute args host
    | .error _ =>
      emitStderr (Formatting.parseError "invalid UTF-8 in command-line argument").toUTF8
      return 2

def admissible (argv : List String) (host : HostEvidence) : Bool :=
  (run argv host).completeEvidence

private def helpOutput (observed : Transition) (requested : Bool) : Option ByteArray :=
  if requested then observed.effects.findSome? fun
    | .stdoutAttempt bytes => some bytes
    | _ => none
  else some observed.stderr

private def replayHelp (host : CommonHost) (observed : Transition)
    (path : List String) (requested : Bool) : Option Transition := do
  let bytes ← helpOutput observed requested
  let text ← (Wire.decodeUtf8 bytes).toOption
  guard (validHelpRendering path text)
  return runExecution host do
    if requested then
      emitBytes host bytes
      return 0
    emitStderr bytes
    return 2

private def replayDiagnostic (host : CommonHost) (observed : Transition)
    (diagnostic : Diagnostic) : Option Transition := do
  let text ← (Wire.decodeUtf8 observed.stderr).toOption
  guard (diagnostic.acceptsRendering text)
  return runExecution host do
    emitStderr observed.stderr
    return 2

def replayBytes (argv : List ByteArray) (host : HostEvidence) (observed : Transition) :
    Option Transition := do
  guard observed.completeEvidence
  match (argv.mapM Wire.decodeUtf8).toOption.map parse with
  | some (.error (.help path requested)) => replayHelp host.common observed path requested
  | some (.error .version) => return runBytes argv host
  | some (.error diagnostic) => replayDiagnostic host.common observed diagnostic
  | _ => return runBytes argv host

def acceptsBytes (argv : List ByteArray) (host : HostEvidence) (observed : Transition) : Prop :=
  replayBytes argv host observed = some observed

attribute [spec_entry] run runBytes admissible acceptsBytes

end Cli
