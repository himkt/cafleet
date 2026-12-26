import Spec

open Lean

run_cmd Elab.Command.liftCoreM do
  let publicEntries ← labelled `guide_entry
  let entries ← (← labelled `spec_entry).toList.mapM fun name => do
    pure (← Spec.Guide.definingPath name, name.toString, publicEntries.contains name)
  let ordered := entries.mergeSort fun (leftPath, leftName, _) (rightPath, rightName, _) =>
    leftPath < rightPath || (leftPath == rightPath && leftName ≤ rightName)
  IO.println "# Checked specification declarations"
  for (path, name, isPublic) in ordered do
    let status := if isPublic then " (guide entry)" else ""
    IO.println s!"- [`{name}`]({path}){status}"
