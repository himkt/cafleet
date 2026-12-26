import Spec.Screens.Raw

open Lean

namespace Evidence.Screens

private def keyOrder (path : String) : List String :=
  if path == "expected_observation" then ["observe", "director", "composer_text", "answers"]
  else if path.endsWith ".observe" || path.endsWith ".director" then
    ["kind", "rule_id", "match_evidence", "operation", "choices", "verified_noninteraction",
     "continues_rule_id"]
  else []

private def compareAt (fuel : Nat) (path : String) (expected actual : Json) : Except String Unit :=
  match fuel with
  | 0 => throw s!"{path}: excessive observation nesting"
  | fuel + 1 => do
    if expected == actual then return
    match expected, actual with
    | .obj _, .obj _ =>
      let fields ← objectFields actual
      let known := keyOrder path
      let keys := known ++ (fields.map Prod.fst).filter (fun key => !known.contains key)
      for key in keys do
        let want ← (expected.getObjVal? key).mapError (fun _ => s!"{path}.{key}: missing key")
        let got ← (actual.getObjVal? key).mapError (fun _ => s!"{path}.{key}: unexpected key")
        compareAt fuel s!"{path}.{key}" want got
      for (key, _) in ← objectFields expected do
        unless keys.contains key do throw s!"{path}.{key}: unexpected key"
    | .arr wants, .arr results =>
      for index in [:min wants.size results.size] do
        let want ← orError wants[index]? s!"{path}[{index}]: missing expected item"
        let got ← orError results[index]? s!"{path}[{index}]: missing result item"
        compareAt fuel s!"{path}[{index}]" want got
      throw s!"{path}: expected length {wants.size}, got {results.size}"
    | _, _ => throw s!"{path}: expected {expected.compress}, got {actual.compress}"

@[spec_entry] def compareObservation (expected actual : Json) : Except String Unit :=
  compareAt 32 "expected_observation" expected actual

end Evidence.Screens

attribute [guide_entry] Evidence.Screens.compareObservation
