import Lean

private def mutate (source needle replacement expected : String) : IO Unit := do
  let original ← IO.FS.readFile source
  let [before, after] := original.splitOn needle
    | throw <| IO.userError s!"Expected exactly one mutation site in {source}: {needle}"
  try
    IO.FS.writeFile source (before ++ replacement ++ after)
    if source != "../SPEC.md" then
      discard <| IO.Process.run { cmd := "lake", args := #["build", "Spec"] }
    let result ← IO.Process.output {
      cmd := "lake", args := #["env", "lean", "-DwarningAsError=true", "Verify.lean"] }
    let output := result.stdout ++ result.stderr
    let rejected := (output.splitOn "\n").any fun line =>
      line.contains "error:" && line.contains expected
    unless result.exitCode != 0 && rejected do
      throw <| IO.userError s!"Expected {expected} from Verify.lean\n{output}"
    IO.println s!"Rejected mutation: {expected}"
  finally
    IO.FS.writeFile source original

def main : IO Unit := do
  mutate "../SPEC.md" "[`Runtime.initial`](lean/Spec/Runtime.lean)"
    "[`Runtime.initial`](lean/Spec/Events.lean)"
    "Runtime.initial is defined in lean/Spec/Runtime.lean, linked to lean/Spec/Events.lean"
  mutate "Spec.lean" "import Spec.Runner.Interrupted" ""
    "Spec.lean does not import Spec/Runner/Interrupted.lean"
  mutate "Spec/Runtime.lean" "theorem rejectsChangedEffects (accepted"
    "theorem rejectsChangedEffects (_mutation : False) (accepted"
    "Runtime.rejectsChangedEffects has a different type"
  mutate "Spec/Runtime.lean" "  rejectsChangedEffects noTurnsAfterCompletion"
    "  noTurnsAfterCompletion"
    "Runtime.rejectsChangedEffects is missing the spec_entry label"
  mutate "Spec/Runner/Planning.lean" "@[spec_entry] theorem Trace.runner_trace"
    "theorem Trace.runner_trace"
    "Runner.Planning.Trace.runner_trace is missing the spec_entry label"
