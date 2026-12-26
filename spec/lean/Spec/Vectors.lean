import Spec.Terminal
import Spec.Wire

namespace Evidence

open Lean (Json)

private def atField (path : String) (value : Except String α) : Except String α :=
  value.mapError fun reason => s!"{path}: {reason}"

private def keys (json : Json) (required optional : List String) : Except String Unit := do
  let object ← json.getObj?
  for field in required do
    if !object.contains field then throw s!"{field}: required"
  for (field, _) in object.toList do
    if !(required.contains field || optional.contains field) then throw s!"{field}: unknown field"

private def field (json : Json) (name : String) (decode : Json → Except String α) :
    Except String α :=
  atField name (json.getObjVal? name >>= decode)

private def optional (json : Json) (name : String) (decode : Json → Except String α) :
    Except String (Option α) := do
  match (← json.getObj?).get? name with
  | none => return none
  | some value => return some (← atField name (decode value))

private def uint (limit : Nat) (json : Json) : Except String Nat := do
  let n ← json.getNat?
  if n > limit then throw s!"expected an unsigned integer at most {limit}"
  return n

private def dimension (json : Json) : Except String Nat := do
  let n ← uint 65535 json
  if n == 0 then throw "expected a positive dimension"
  return n

private def pair (decode : Json → Except String α) (json : Json) : Except String (α × α) := do
  let #[first, second] ← json.getArr? | throw "expected a two-element array"
  return (← atField "[0]" (decode first), ← atField "[1]" (decode second))

private def array (decode : Json → Except String α) (json : Json) : Except String (Array α) := do
  let mut result := #[]
  for value in ← json.getArr? do
    result := result.push (← atField s!"[{result.size}]" (decode value))
  return result

private def lowerHex (ch : Char) : Except String Nat :=
  if '0' ≤ ch && ch ≤ '9' then .ok (ch.toNat - '0'.toNat)
  else if 'a' ≤ ch && ch ≤ 'f' then .ok (ch.toNat - 'a'.toNat + 10)
  else .error "expected lowercase hexadecimal"

private def hexBytes (json : Json) : Except String ByteArray := do
  let text ← json.getStr?
  let mut bytes := ByteArray.empty
  let mut high := none
  for ch in text do
    let digit ← atField s!"byte {bytes.size + 1}" (lowerHex ch)
    match high with
    | none => high := some digit
    | some upper =>
      bytes := bytes.push (upper * 16 + digit).toUInt8
      high := none
  if high.isSome then throw "expected an even number of hexadecimal digits"
  return bytes

private def color (json : Json) : Except String Terminal.Color := do
  match json with
  | .str "default" => return .default
  | _ =>
    let component := fun value => (uint 255 value).map Nat.toUInt8
    match ← field json "kind" Json.getStr? with
    | "indexed" =>
      keys json ["kind", "index"] []
      return .indexed (← field json "index" component)
    | "rgb" =>
      keys json ["kind", "r", "g", "b"] []
      return .rgb (← field json "r" component) (← field json "g" component)
        (← field json "b" component)
    | other => throw s!"kind: unknown color {repr other}"

private def matchValue [BEq α] [Repr α] (actual expected : α) : Except String Unit :=
  if actual == expected then pure () else throw s!"expected {repr expected}, observed {repr actual}"

private def assertOptional [BEq α] [Repr α] (json : Json) (name : String)
    (decode : Json → Except String α) (actual : α) : Except String Unit := do
  if let some expected ← optional json name decode then atField name (matchValue actual expected)

private def assertCell (frame : Terminal.Snapshot) (json : Json) : Except String Unit := do
  keys json ["row", "col"] ["contents", "wide", "continuation", "fg", "bg", "faint"]
  let row ← field json "row" (uint 65535)
  let col ← field json "col" (uint 65535)
  let some actual := Terminal.cell frame row col
    | throw s!"cell ({row},{col}): coordinates outside {frame.rows} × {frame.cols} grid"
  atField s!"cell ({row},{col})" do
    assertOptional json "contents" Json.getStr? actual.contents
    assertOptional json "wide" Json.getBool? actual.wide
    assertOptional json "continuation" Json.getBool? actual.continuation
    assertOptional json "fg" color actual.attrs.fg
    assertOptional json "bg" color actual.attrs.bg
    assertOptional json "faint" Json.getBool? actual.attrs.faint

private def assertFinal (frame : Terminal.Snapshot) (json : Json) : Except String Unit := do
  keys json [] ["lines", "wrapped", "cursor", "alternate_screen", "bracketed_paste",
    "screen_seq", "cells"]
  if let some lines ← optional json "lines" (array Json.getStr?) then
    atField "lines" do
      matchValue frame.rows lines.size
      for row in [:frame.rows] do
        let some text := Terminal.rowText frame row | throw s!"row {row}: missing terminal row"
        atField s!"[{row}]" (matchValue text lines[row]!)
  if let some expected ← optional json "wrapped" (array (uint 65535)) then
    atField "wrapped" do
      let mut wrapped := #[]
      for row in [:frame.rows] do
        let some flag := Terminal.rowWrapped frame row | throw s!"row {row}: missing terminal row"
        if flag then wrapped := wrapped.push row
      matchValue wrapped expected
  assertOptional json "cursor" (pair (uint 65535)) frame.cursor
  assertOptional json "alternate_screen" Json.getBool? frame.alternateScreen
  assertOptional json "bracketed_paste" Json.getBool? frame.bracketedPaste
  assertOptional json "screen_seq" Json.getNat? frame.screenSeq
  if let some assertions ← optional json "cells" Json.getArr? then
    for index in [:assertions.size] do
      atField s!"cells[{index}]" (assertCell frame assertions[index]!)

private def step (state : Terminal.State) (json : Json) :
    Except String (Terminal.State × List Terminal.Snapshot) := do
  let object ← json.getObj?
  match object.toList with
  | [("feed_hex", raw)] =>
    return Terminal.feed state (← atField "feed_hex" (hexBytes raw))
  | [("resize", raw)] => atField "resize" do
    let (rows, cols) ← pair dimension raw
    return (← Terminal.resize state rows cols, [])
  | [(name, _)] => throw s!"{name}: expected feed_hex or resize"
  | _ => throw "expected exactly one action (feed_hex or resize)"

private def replayVector (json : Json) : Except String Unit := do
  keys json ["id", "rows", "cols", "steps", "expect"] ["observations"]
  let rows ← field json "rows" dimension
  let cols ← field json "cols" dimension
  let mut state ← Terminal.initial rows cols
  let steps ← field json "steps" Json.getArr?
  if steps.isEmpty then throw "steps: expected a nonempty array"
  let observations ← optional json "observations" (array Json.getNat?)
  let mut observed := 0
  for index in [:steps.size] do
    let context := s!"step {index + 1}"
    let (next, frames) ← atField context (step state steps[index]!)
    state := next
    if let some expected := observations then
      for frame in frames do
        let obsContext := s!"{context}, observations[{observed}]"
        let some wanted := expected[observed]?
          | throw s!"{obsContext}: unexpected observation {frame.screenSeq}"
        atField obsContext (matchValue frame.screenSeq wanted)
        observed := observed + 1
  if let some expected := observations then
    if let some missing := expected[observed]? then
      throw s!"after step {steps.size}, observations[{observed}]: missing observation {missing}"
  field json "expect" (assertFinal (Terminal.snapshot state))

def checkVectorIds (source : String) : Except String (List String) := do
  let vectors ← (← Wire.parse source).getArr?
  if vectors.isEmpty then throw "expected a nonempty vector array"
  let mut seen : Std.TreeSet String := {}
  let mut passed : Array String := #[]
  for index in [:vectors.size] do
    let vector := vectors[index]!
    let id ← atField s!"vector {index + 1}" (field vector "id" Json.getStr?)
    if seen.contains id then throw s!"vector {index + 1} ({id}): duplicate vector ID"
    atField s!"vector {index + 1} ({id})" (replayVector vector)
    seen := seen.insert id
    passed := passed.push id
  return passed.toList

def checkVectors (source : String) : Except String Nat :=
  (checkVectorIds source).map List.length

attribute [spec_entry] checkVectorIds checkVectors

end Evidence

attribute [guide_entry] Evidence.checkVectors
