import Spec.Guide

namespace Multiplexer.Process

inductive Stream where
  | stdout | stderr
  deriving BEq, Repr

inductive Syscall where
  | ok | interrupted | failed (cause : String)
  deriving BEq, Repr

inductive Read where
  | bytes (bytes : ByteArray) | eof | interrupted | wouldBlock | failed (cause : String)

inductive ChildStatus where
  | running | exited (success : Bool) (description : String) | interrupted | failed (cause : String)

inductive Event where
  | configure (stream : Stream) (result : Syscall)
  | read (stream : Stream) (result : Read)
  | poll (result : Syscall)
  | status (result : ChildStatus)
  | clock

structure Sample where
  monotonicMs : Nat
  event : Event

inductive Request where
  | configure (stream : Stream)
  | read (stream : Stream)
  | poll (deadline : Option Nat)
  | status
  | kill (pid : Nat)
  | wait (pid : Nat)
  | closePipes
  deriving BEq, Repr

structure Cleanup where
  kill : List Syscall
  wait : List Syscall

inductive Outcome where
  | binaryNotFound (cause : String)
  | notStarted (cause : String)
  | timeout (childExited : Bool) (diagnostics : List String)
  | ioFailure (cause : String) (diagnostics : List String)
  | exited (success : Bool) (description : String) (stdout stderr : ByteArray)

inductive Evidence where
  | binaryNotFound (cause : String)
  | notStarted (cause : String)
  | started (pid : Nat) (samples : List Sample) (cleanup : Option Cleanup)

structure Progress where
  now : Nat
  stdoutReady : Bool
  stderrReady : Bool
  stdoutEnded : Bool := false
  stderrEnded : Bool := false
  stdout : ByteArray := ByteArray.empty
  stderr : ByteArray := ByteArray.empty
  exited : Option (Bool × String) := none
  reversedRequests : List Request := []

private def retryResult (operation : String) (attempts : List Syscall) :
    Except String (Nat × Option String) := do
  let interruptions := attempts.takeWhile (· == .interrupted)
  match attempts.drop interruptions.length with
  | [.ok] => return (interruptions.length + 1, none)
  | [.failed cause] => return (interruptions.length + 1, some cause)
  | _ => throw s!"missing final {operation} result"

def cleanup (pid : Nat) (childExited : Bool) (evidence : Cleanup) :
    Except String (List Request × List String) := do
  let (killCount, killError) ←
    if !childExited then retryResult "kill" evidence.kill
    else if evidence.kill.isEmpty then pure (0, none)
    else throw "already-exited child supplied an extra kill result"
  let (waitCount, waitError) ← retryResult "wait" evidence.wait
  let effects := [.closePipes] ++ List.replicate killCount (.kill pid) ++ List.replicate waitCount (.wait pid)
  let diagnostic := fun operation cause => s!"cleanup failed for child {pid} {operation}: {cause}"
  return (effects, (killError.map (diagnostic "kill")).toList ++ (waitError.map (diagnostic "wait")).toList)

private def keepBytes (cap : Option Nat) (saved bytes : ByteArray) : ByteArray :=
  match cap with
  | none => saved ++ bytes
  | some maximum => saved ++ bytes.extract 0 (min bytes.size (maximum - saved.size))

private def add (progress : Progress) (request : Request) : Progress :=
  { progress with reversedRequests := request :: progress.reversedRequests }

private def observe (progress : Progress) (deadline cap : Option Nat) (event : Event) :
    Except String (Progress × Option String) := do
  match event with
  | .clock => return (progress, none)
  | .configure stream result =>
    let ready := if stream == .stdout then progress.stdoutReady else progress.stderrReady
    if ready then throw "multiplexer pipe already configured"
    let progress := add progress (.configure stream)
    match result with
    | .interrupted => return (progress, none)
    | .failed cause => return (progress, some cause)
    | .ok =>
      return (if stream == .stdout then { progress with stdoutReady := true }
        else { progress with stderrReady := true }, none)
  | .poll result =>
    unless progress.stdoutReady && progress.stderrReady do throw "poll before configuring both pipes"
    return (add progress (.poll deadline), match result with | .failed cause => some cause | _ => none)
  | .status status =>
    unless progress.stdoutReady && progress.stderrReady do throw "child status before configuring both pipes"
    if progress.exited.isSome then throw "duplicate child status"
    let progress := add progress .status
    match status with
    | .exited ok description => return ({ progress with exited := some (ok, description) }, none)
    | .failed cause => return (progress, some cause)
    | _ => return (progress, none)
  | .read stream result =>
    let isOut := stream == .stdout
    unless progress.stdoutReady && progress.stderrReady do throw "read before configuring both pipes"
    if (if isOut then progress.stdoutEnded else progress.stderrEnded) then throw "read after pipe EOF"
    let progress := add progress (.read stream)
    match result with
    | .failed cause => return (progress, some cause)
    | .eof =>
      return (if isOut then { progress with stdoutEnded := true }
        else { progress with stderrEnded := true }, none)
    | .bytes bytes =>
      if bytes.isEmpty then throw "zero-length pipe read must be represented as EOF"
      return (if isOut then { progress with stdout := keepBytes cap progress.stdout bytes }
        else { progress with stderr := keepBytes cap progress.stderr bytes }, none)
    | _ => return (progress, none)

private def finishFailure (pid : Nat) (state : Progress) (primary : Option String)
    (observed : Option Cleanup) : Except String (Outcome × List Request) := do
  let some observed := observed | throw "missing multiplexer child cleanup observations"
  let (effects, diagnostics) ← cleanup pid state.exited.isSome observed
  let outcome := match primary with
    | none => Outcome.timeout state.exited.isSome diagnostics
    | some cause => Outcome.ioFailure cause diagnostics
  return (outcome, state.reversedRequests.reverse ++ effects)

def evaluate (start : Nat) (deadline cap : Option Nat) (evidence : Evidence) :
    Except String (Outcome × List Request) := do
  if deadline.any (· ≤ start) then throw "multiplexer process observed after its launch deadline"
  match evidence with
  | .binaryNotFound cause => return (.binaryNotFound cause, [])
  | .notStarted cause => return (.notStarted cause, [])
  | .started pid samples observedCleanup =>
    let mut progress : Progress := ⟨start, deadline.isNone, deadline.isNone, false, false,
      ByteArray.empty, ByteArray.empty, none, []⟩
    for (sample, index) in samples.zipIdx do
      unless progress.now ≤ sample.monotonicMs do throw "multiplexer subprocess time decreased"
      if deadline.any (· ≤ sample.monotonicMs) then
        unless index + 1 == samples.length do throw "extra subprocess observations after timeout"
        return ← finishFailure pid progress none observedCleanup
      progress := { progress with now := sample.monotonicMs }
      let (updated, failure) ← observe progress deadline cap sample.event
      progress := updated
      if failure.isSome then
        unless index + 1 == samples.length do throw "extra subprocess observations after I/O failure"
        return ← finishFailure pid progress failure observedCleanup
      if progress.stdoutEnded && progress.stderrEnded then
        if let some (success, description) := progress.exited then
          unless index + 1 == samples.length && observedCleanup.isNone do
            throw "extra observations after subprocess completion"
          return (.exited success description progress.stdout progress.stderr, progress.reversedRequests.reverse)
    throw "missing terminal multiplexer subprocess observation"

attribute [spec_entry] cleanup evaluate

end Multiplexer.Process

attribute [guide_entry] Multiplexer.Process.cleanup Multiplexer.Process.evaluate
