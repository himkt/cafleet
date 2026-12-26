import Lean.Data.Json
import Spec.Guide

open Lean

namespace Evidence.Screens

abbrev Fields := List (String × Json)

def orError (value : Option α) (reason : String) : Except String α :=
  match value with
  | some result => .ok result
  | none => .error reason

def objectFields (value : Json) : Except String Fields := do
  return (← value.getObj?).toList

def closed (value : Json) (required : List String) (optional : List String := []) :
    Except String Unit := do
  let fields ← objectFields value
  for key in required do
    unless fields.any (fun field => field.1 == key) do
      throw s!"missing {key}"
  for (key, _) in fields do
    unless required.contains key || optional.contains key do
      throw s!"unknown field {key}"

def atField (value : Json) (key : String) (decode : Json → Except String α) : Except String α :=
  (value.getObjVal? key >>= decode).mapError (fun reason => s!"{key}: {reason}")

def optionalField (value : Json) (key : String) (decode : Json → Except String α) :
    Except String (Option α) :=
  match value.getObjVal? key with
  | .ok field => some <$> (decode field).mapError (fun reason => s!"{key}: {reason}")
  | .error _ => pure none

def nullable (decode : Json → Except String α) : Json → Except String (Option α)
  | .null => pure none
  | value => some <$> decode value

def within (lower upper : Nat) (value : Json) : Except String Nat := do
  let n ← value.getNat?
  unless lower ≤ n && n ≤ upper do
    throw s!"expected integer in {lower}..={upper}, got {n}"
  return n

def distinct [BEq α] (values : List α) : Bool :=
  values.foldl (fun (seen, unique) value => (value :: seen, unique && !seen.contains value))
    ([], true) |>.2

def allowed (choices : List String) (value : Json) : Except String String := do
  let label ← value.getStr?
  unless choices.contains label do
    throw s!"unexpected value {repr label}"
  return label

def nonblank (value : Json) : Except String String := do
  let label ← value.getStr?
  if label.trimAscii.isEmpty then throw "expected nonblank string" else pure label

private def decimal (value : String) : Bool :=
  !value.isEmpty && value.toList.all Char.isDigit &&
    (value.length == 1 || !value.startsWith "0")

private def versionIdentifier (numericCanonical : Bool) (value : String) : Bool :=
  let chars := value.toList
  !value.isEmpty && chars.all (fun c => c.toNat < 128 && (c.isAlphanum || c == '-')) &&
    (!numericCanonical || !chars.all Char.isDigit || decimal value)

private def versionCore (value : String) : Bool :=
  let core := String.ofList (value.toList.takeWhile (· != '-'))
  let parts := core.splitOn "."
  let prerelease := String.ofList (value.toList.drop (core.length + 1))
  parts.length == 3 && parts.all (fun part => decimal part &&
    part.toNat?.any (· ≤ 18446744073709551615)) &&
    (core == value || (prerelease.splitOn ".").all (versionIdentifier true))

@[spec_entry] def canonicalVersion (value : String) : Bool :=
  match value.splitOn "+" with
  | [core] => versionCore core
  | [core, build] => versionCore core && (build.splitOn ".").all (versionIdentifier false)
  | _ => false

structure Run where
  row : Nat
  first : Nat
  stop : Nat
  sgr : List Nat
  deriving Inhabited

structure Recording where
  raw : Json
  rows : Nat
  cols : Nat
  painted : Nat
  sequence : Nat
  source : Option (Bool × Nat × Nat)
  lines : Array String
  masked : List Nat
  backgrounds : Array Run
  styles : Array Run
  expected : Json

private def colour (layer : Nat) (value : Json) : Except String (List Nat) := do
  let component key := atField value key (within 0 255)
  match ← atField value "kind" Json.getStr? with
  | "indexed" =>
    closed value ["kind", "index"]
    return [layer, 5, ← component "index"]
  | "rgb" =>
    closed value ["kind", "r", "g", "b"]
    return [layer, 2, ← component "r", ← component "g", ← component "b"]
  | kind => throw s!"unknown colour kind {kind}"

private def runStyle (run : Json) : Except String (List Nat) := do
  let bold := (← optionalField run "bold" Json.getBool?).getD false
  let faint ← atField run "faint" Json.getBool?
  let inverse := (← optionalField run "inverse" Json.getBool?).getD false
  let foreground ← atField run "foreground" (nullable (colour 38))
  let attributes := [(bold, 1), (faint, 2), (inverse, 7)].filterMap
    (fun (enabled, code) => if enabled then some code else none)
  let sgr := attributes ++ foreground.getD []
  if sgr.isEmpty then throw "style run must set a non-default attribute" else pure sgr

private def parseRun (background : Bool) (rows painted : Nat) (masked : List Nat) (run : Json) :
    Except String Run := do
  let position := ["row", "start_col", "end_col"]
  if background then
    closed run (position ++ ["bg"])
  else
    closed run (position ++ ["faint", "foreground"]) ["bold", "inverse"]
  let row ← atField run "row" (within 0 (rows - 1))
  let start ← atField run "start_col" (within 0 (painted - 1))
  let stop ← atField run "end_col" (within (start + 1) painted)
  if masked.contains row then throw s!"run on masked row {row}"
  let sgr ← if background then atField run "bg" (colour 48) else runStyle run
  return ⟨row, start, stop, sgr⟩

private def parseRuns (value : Json) (key : String) (background : Bool) (rows painted : Nat)
    (masked : List Nat) : Except String (Array Run) := do
  let runs := (← optionalField value key Json.getArr?).getD #[]
  let mut checked := #[]
  for (item, index) in runs.toList.zipIdx do
    let run ← (parseRun background rows painted masked item).mapError
      (fun reason => s!"{key}[{index}]: {reason}")
    if checked.any (fun previous => previous.row == run.row &&
        previous.first < run.stop && run.first < previous.stop) then
      throw s!"{key}[{index}]: overlapping run"
    checked := checked.push run
  return checked

private def parseMask (lines : Array String) (value : Json) : Except String Nat := do
  closed value ["row", "reason"]
  let row ← atField value "row" (within 0 (lines.size - 1))
  let _ ← atField value "reason" (allowed ["reviewed_privacy"])
  unless lines[row]? == some "" do
    throw s!"masked row {row} must be empty"
  return row

private def cursorSource (value : Json) (rows cols : Nat) :
    Except String (Option (Bool × Nat × Nat)) := do
  let mode ← atField value "alternate_screen" (nullable Json.getBool?)
  let row ← atField value "cursor_row" (nullable (within 0 (rows - 1)))
  let col ← atField value "cursor_col" (nullable (within 0 cols))
  let mux ← optionalField value "multiplexer" (allowed ["herdr"])
  match mode, row, col, mux with
  | some alternate, some r, some c, none => pure (some (alternate, r, c))
  | none, none, none, some "herdr" => pure none
  | _, _, _, _ => throw "alternate_screen, cursor_row, cursor_col and multiplexer disagree"

@[spec_entry] def decodeRecording (value : Json) : Except String Recording := do
  closed value ["native_version", "rows", "cols", "screen_seq", "alternate_screen", "cursor_row",
    "cursor_col", "lines", "masked_rows", "expected_observation"]
    ["multiplexer", "painted_cols", "cell_backgrounds", "cell_styles", "composer_evidence",
     "notification_evidence"]
  let version ← atField value "native_version" Json.getStr?
  unless canonicalVersion version do
    throw "native_version: expected canonical SemVer"
  let rows ← atField value "rows" (within 1 65535)
  let cols ← atField value "cols" (within 1 65535)
  let painted := (← optionalField value "painted_cols" (within 1 cols)).getD cols
  let sequence ← atField value "screen_seq" (within 0 18446744073709551615)
  let source ← cursorSource value rows cols
  let lines ← atField value "lines" (fun json => json.getArr? >>= (·.mapM Json.getStr?))
  unless lines.size == rows do
    throw s!"lines: expected {rows} rows, got {lines.size}"
  let masked ← atField value "masked_rows" (fun json => do
    let items ← json.getArr?
    items.toList.mapM (parseMask lines))
  unless distinct masked do
    throw "masked_rows: repeated row"
  let backgrounds ← parseRuns value "cell_backgrounds" true rows painted masked
  let styles ← parseRuns value "cell_styles" false rows painted masked
  let expected ← value.getObjVal? "expected_observation"
  let raw := Json.mkObj ((← objectFields value).filter (fun (key, _) =>
    key != "expected_observation" && key != "composer_evidence" && key != "notification_evidence"))
  return ⟨raw, rows, cols, painted, sequence, source, lines, masked, backgrounds, styles, expected⟩

@[spec_entry] theorem pendingWrapCoordinate : within 0 cols (toJson cols) = .ok cols := by
  have parses : (toJson cols).getNat? = .ok cols := rfl
  simp [within, parses, pure, bind, Except.bind, Except.pure]

@[spec_entry] theorem pendingWrapNotCell (col cols : Nat) (equal : col = cols) : ¬ col < cols := by
  omega

end Evidence.Screens

attribute [guide_entry] Evidence.Screens.canonicalVersion Evidence.Screens.decodeRecording
  Evidence.Screens.pendingWrapCoordinate Evidence.Screens.pendingWrapNotCell
