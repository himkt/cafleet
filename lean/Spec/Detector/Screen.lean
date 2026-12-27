import Spec.Terminal
import Lean.Data.Json

namespace Detector

open Lean

structure Style where
  foreground : Json := .null
  background : Json := .null
  bold : Bool := false
  faint : Bool := false
  inverse : Bool := false
  deriving BEq, Inhabited

structure StyleRun where
  startCol : Nat
  endCol : Nat
  style : Style
  deriving Inhabited

structure CellText where
  col : Nat
  width : Nat
  contents : String
  deriving Inhabited

structure Screen where
  rows : Nat
  cols : Nat
  painted : Nat
  cursor : Option (Nat × Nat)
  alternate : Option Bool
  lines : Array String
  cells : Array (Array CellText)
  frame : Terminal.Snapshot
  deriving Inhabited

def scalarWidth := Terminal.scalarWidth

def displayWidth (text : String) : Nat := text.toList.foldl (fun width ch => width + scalarWidth ch) 0

private def optional (source : Json) (key : String) : Option Json :=
  (source.getObjVal? key).toOption

private def flag (source : Json) (key : String) : Except String Bool :=
  (optional source key).mapM Json.getBool? |>.map (·.getD false)

private def color (source : Json) : Except String Json := do
  if source == .null then return source
  let kind ← (← source.getObjVal? "kind").getStr?
  let fields ← match kind with
    | "indexed" => pure ["index"]
    | "rgb" => pure ["r", "g", "b"]
    | _ => throw "unknown color kind"
  for field in fields do
    let value ← (← source.getObjVal? field).getNat?
    if value > 255 then throw s!"color component {field} exceeds 255"
  return source

private def readRuns (source : Json) (key : String) (rows width : Nat) (background : Bool) :
    Except String (Array (Array StyleRun)) := do
  let inputs ← (optional source key).mapM Json.getArr?
  let mut result := Array.replicate rows #[]
  for input in inputs.getD #[] do
    let row ← (← input.getObjVal? "row").getNat?
    let startCol ← (← input.getObjVal? "start_col").getNat?
    let endCol ← (← input.getObjVal? "end_col").getNat?
    if row ≥ rows || startCol ≥ endCol || endCol > width then
      throw s!"{key}: run out of bounds"
    let mut style : Style := {}
    if background then
      style := { style with background := ← color (← input.getObjVal? "bg") }
    else
      let foreground ← color (← input.getObjVal? "foreground")
      let bold ← flag input "bold"
      let faint ← (← input.getObjVal? "faint").getBool?
      let inverse ← flag input "inverse"
      style := { style with foreground, bold, faint, inverse }
    if style == {} then throw s!"{key}: run needs a painted attribute"
    let runs := result[row]!
    if runs.any (fun run => run.startCol < endCol && startCol < run.endCol) then
      throw s!"{key}: overlapping runs at row {row}"
    result := result.set! row (runs.push ⟨startCol, endCol, style⟩)
  return result

private def ansi (text : String) : String := "\x1b[" ++ text

private def position (row col : Nat) : String := ansi s!"{row + 1};{col + 1}H"

private def colorParams (color : Json) (background : Bool) : List String :=
  let base := if background then "48" else "38"
  let component := fun field => (color.getObjVal? field >>= Json.getNat?).toOption.map toString
  match (color.getObjVal? "kind" >>= Json.getStr?).toOption with
  | some "indexed" => (component "index").toList.flatMap ([base, "5", ·])
  | some "rgb" => ((["r", "g", "b"].mapM component)).toList.flatMap (fun rgb => base :: "2" :: rgb)
  | _ => []

private def styleParameters (style : Style) : List String :=
  colorParams style.background true ++ (if style.bold then ["1"] else []) ++
    (if style.faint then ["2"] else []) ++ (if style.inverse then ["7"] else []) ++
    colorParams style.foreground false

private def runCells (runs : Array StyleRun) : List Nat :=
  runs.toList.flatMap fun run => (List.range (run.endCol - run.startCol)).map (· + run.startCol)

private def attributeFeed (frame : Terminal.Snapshot) (backgrounds styles : Array (Array StyleRun)) : String := Id.run do
  let mut feed := ""
  let mut previous : Option (Nat × Nat × List String) := none
  for row in List.range frame.rows do
    let columns := ((runCells backgrounds[row]! ++ runCells styles[row]!).mergeSort).eraseDups
    for col in columns do
      if let some cell := Terminal.cell frame row col then
        let covers := fun (run : StyleRun) => run.startCol ≤ col && col < run.endCol
        let style := (styles[row]!.find? covers).map (·.style) |>.getD {}
        let background := (backgrounds[row]!.find? covers).map (·.style.background) |>.getD .null
        let params := styleParameters { style with background }
        if !previous.any (fun (r, c, p) => r == row && c + 1 == col && p == params) then
          if previous.isSome then feed := feed ++ ansi "0m"
          feed := feed ++ position row col ++ ansi (String.intercalate ";" params ++ "m")
        if !cell.continuation then feed := feed ++ (if cell.contents.isEmpty then " " else cell.contents)
        previous := some (row, col, params)
  return if previous.isSome then feed ++ ansi "0m" else feed

def Screen.fromSnapshot (frame : Terminal.Snapshot) (painted : Nat)
    (cursor : Option (Nat × Nat)) (alternate : Option Bool) : Screen :=
  let lines := (List.range frame.rows).toArray.map (fun row => (Terminal.rowText frame row).getD "")
  let cells := frame.grid.map fun row =>
    row.cells.zipIdx.filterMap fun (cell, col) =>
      if cell.continuation || cell.contents.isEmpty then none else
        some ⟨col, if cell.wide then 2 else 1, cell.contents⟩
  ⟨frame.rows, frame.cols, painted, cursor, alternate, lines, cells, frame⟩

def Screen.decode (source : Json) : Except String Screen := do
  let rows ← (← source.getObjVal? "rows").getNat?
  let cols ← (← source.getObjVal? "cols").getNat?
  let painted := (← (optional source "painted_cols").mapM Json.getNat?).getD cols
  if rows == 0 || rows > 65535 || cols == 0 || cols > 65535 || painted == 0 || painted > cols then
    throw "invalid viewport dimensions"
  let lines ← (← (← source.getObjVal? "lines").getArr?).mapM Json.getStr?
  if lines.size != rows then throw s!"expected {rows} physical rows"
  let mode ← source.getObjVal? "alternate_screen"
  let cursorRow ← source.getObjVal? "cursor_row"
  let cursorCol ← source.getObjVal? "cursor_col"
  let (alternate, cursor) ← if mode == .null && cursorRow == .null && cursorCol == .null then
      pure (none, none)
    else do
      let mode ← mode.getBool?
      let row ← cursorRow.getNat?
      let col ← cursorCol.getNat?
      if row ≥ rows || col > cols then throw "cursor outside viewport"
      pure (some mode, some (row, col))
  let backgrounds ← readRuns source "cell_backgrounds" rows painted true
  let styles ← readRuns source "cell_styles" rows painted false
  let state ← Terminal.initial rows cols
  let textFeed := (if alternate == some true then ansi "?1049h" else "") ++ ansi "2J" ++
    String.join ((lines.toList.zipIdx).filterMap fun (line, row) =>
      if line.isEmpty then none else some (position row 0 ++ line))
  let state := Terminal.feedFinal state textFeed.toUTF8
  let state := Terminal.feedFinal state (attributeFeed (Terminal.snapshot state) backgrounds styles).toUTF8
  let state := cursor.elim state fun (row, col) => Terminal.feedFinal state (position row col).toUTF8
  return Screen.fromSnapshot (Terminal.snapshot state) painted cursor alternate

def Screen.at (screen : Screen) (row : Nat) : String := screen.lines[row]?.getD ""

private def colorJson : Terminal.Color → Json
  | .default => .null
  | .indexed index => Json.mkObj [("kind", toJson "indexed"), ("index", toJson index.toNat)]
  | .rgb r g b => Json.mkObj [("kind", toJson "rgb"), ("r", toJson r.toNat),
      ("g", toJson g.toNat), ("b", toJson b.toNat)]

def Screen.style (screen : Screen) (row col : Nat) : Style :=
  let attrs := ((Terminal.cell screen.frame row col).getD {}).attrs
  ⟨colorJson attrs.fg, colorJson attrs.bg, attrs.bold, attrs.faint, attrs.inverse⟩

def Screen.foreground (screen : Screen) (row col : Nat) : Json := (screen.style row col).foreground

def Screen.background (screen : Screen) (row col : Nat) : Json := (screen.style row col).background

def Screen.span (screen : Screen) (row : Nat) (before text : String) (predicate : Style → Bool) : Bool :=
  let start := displayWidth before
  let width := displayWidth text
  (List.range width).all (fun col => predicate (screen.style row (start + col)))

def Screen.claudeBlockCursor (screen : Screen) (row : Nat) : Option Nat := do
  let (cursorRow, col) ← screen.cursor
  guard (!screen.frame.cursorVisible && cursorRow == row)
  let cell ← Terminal.cell screen.frame row col
  guard (cell.contents == " " && cell.attrs == { inverse := true })
  return col

def Screen.clippedLines (screen : Screen) : Array String := Id.run do
  let clips := (List.range screen.rows).filterMap fun row =>
    ((screen.cells[row]?.getD #[]).find? fun cell =>
      let col := cell.col
      cell.contents == "│" && 40 ≤ col && col + 1 < screen.cols &&
        screen.background row col != screen.background row (col - 1) &&
        screen.background row col == screen.background row (col + 1)).map fun cell => (row, cell.col)
  let (firstRow, column) :: rest := clips | return screen.lines
  unless rest.all (fun clip => clip.2 == column) do return screen.lines
  let mut lines := screen.lines
  for (row, col) in (firstRow, column) :: rest do
    let cells := (screen.frame.grid[row]?.map (·.cells)).getD #[] |>.extract 0 col
    let text := cells.foldl (fun s cell =>
      if cell.continuation then s else s ++ (if cell.contents.isEmpty then " " else cell.contents)) ""
    lines := lines.set! row text
  return lines

structure LogicalLine where
  text : String
  top : Nat
  bottom : Nat
  deriving Inhabited

def Screen.logicalLines (screen : Screen) (clip : Bool) : Array LogicalLine := Id.run do
  let physical := if clip then screen.clippedLines else screen.lines
  let mut lines := #[]
  let mut top := 0
  let mut text := ""
  for row in List.range screen.rows do
    let line := physical[row]!
    text := text ++ line
    let clipped := clip && line != screen.at row
    if clipped || !((Terminal.rowWrapped screen.frame row).getD false) || row + 1 == screen.rows then
      lines := lines.push ⟨text, top, row + 1⟩
      top := row + 1
      text := ""
  return lines

attribute [spec_entry] Screen.decode Screen.fromSnapshot Screen.clippedLines Screen.logicalLines
  Screen.claudeBlockCursor

end Detector

attribute [guide_entry] Detector.Screen.claudeBlockCursor Detector.Screen.decode
  Detector.Screen.clippedLines
