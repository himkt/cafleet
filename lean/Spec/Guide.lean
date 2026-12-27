import Lean

register_label_attr spec_entry
register_label_attr guide_entry

namespace Spec.Guide

open Lean

def definingPath (name : Name) : CoreM String := do
  let env ← getEnv
  let some moduleIndex := env.getModuleIdxFor? name
    | throwError "missing defining module for {name}"
  let moduleName := env.header.moduleNames[moduleIndex.toNat]!
  return "lean/" ++ String.intercalate "/" (moduleName.toString.splitOn ".") ++ ".lean"

end Spec.Guide
