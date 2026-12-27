import Spec

open Lean

run_cmd do
  let paths ← System.FilePath.walkDir "Spec"
  let expected := (paths.filter (·.extension == some "lean")).map (·.toString)
  let modules := (← getEnv).header.moduleNames.filter fun name =>
    (`Spec).isPrefixOf name && name != `Spec
  let loaded := modules.map fun name => String.intercalate "/" (name.toString.splitOn ".") ++ ".lean"
  for path in expected do
    unless loaded.contains path do
      throwError "Spec.lean does not import {path}"
  for path in loaded do
    unless expected.contains path do
      throwError "Spec.lean imports {path} without a corresponding source file"
