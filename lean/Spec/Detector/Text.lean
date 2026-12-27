import Spec.Detector.Editor

namespace Detector

open Lean

inductive TextItem where
  | text (value : String)
  | rowBreak
  deriving BEq, Repr

inductive Segment where
  | text (items : List TextItem)
  | scalars (count : Nat)
  | lines (count : Nat)
  deriving BEq, Repr

structure ComposerText where
  segments : List Segment
  modePrefix : Option String
  textRows : Nat
  clipped : Bool
  scrolled : Bool
  visibleItems : List TextItem := []
  shellMode : Bool := false
  deriving Repr

private def textItemJson : TextItem → Json
  | .text value => toJson value
  | .rowBreak => Json.mkObj [("break", toJson true)]

private def segmentJson : Segment → Json
  | .text items => Json.mkObj [("kind", toJson "text"), ("items", toJson (items.map textItemJson))]
  | .scalars count => Json.mkObj [("kind", toJson "scalars"), ("count", toJson count)]
  | .lines count => Json.mkObj [("kind", toJson "lines"), ("count", toJson count)]

def ComposerText.toJson (text : ComposerText) : Json :=
  Json.mkObj [("mode_prefix", Lean.toJson text.modePrefix), ("segments", Lean.toJson (text.segments.map segmentJson))]

private def stripAsciiPadding (text : String) : String :=
  String.ofList (text.toList.reverse.dropWhile (· == ' ')).reverse

private def readRow (backend : Backend) (screen : Screen) (row : Nat) (first : Bool) (scrolled raw : Bool) : Option String := do
  let text := if raw then stripRight (screen.at row) else screen.at row
  let marked := backend == .codex && ["↑", "↓"].any (text.endsWith ·) &&
    (screen.style row (screen.painted - 1)).faint
  let text := if marked then stripAsciiPadding (text.dropEnd 1).toString else text
  let regular := match backend with
    | .claude => if first then stripStart text "❯\u00a0" <|> stripStart text "!\u00a0" else stripStart text "  "
    | .codex => if first then stripStart text "› " <|> stripStart text "! " else stripStart text "  "
    | .opencode => stripStart text "┃ "
  regular <|> (if first && scrolled && backend != .opencode then stripStart text "  " else none)

private def livePadding (backend : Backend) (screen : Screen) (row : Nat) (payload : String) : String :=
  let visible := stripAsciiPadding payload
  let leading := 2
  let renderedEnd := leading + displayWidth visible
  let gutter := screen.painted - 1
  let lastCol := min screen.painted (leading + (geometry backend).textColumns screen.cols)
  let columns := (List.range (screen.painted - renderedEnd)).map (· + renderedEnd)
  let reference := (columns.reverse.find? fun col =>
    (Terminal.cell screen.frame row col).any fun cell => !cell.continuation &&
      (cell.contents.isEmpty || (col ≥ lastCol && cell.contents == " " && !cell.attrs.inverse)))
    |>.map (screen.style row)
  let cursor := if backend == .claude then screen.claudeBlockCursor row else none
  let paintedEnd := (columns.reverse.find? fun col =>
    col < lastCol && some col != cursor && (Terminal.cell screen.frame row col).any fun cell =>
      cell.contents == " " && (cell.attrs.inverse || reference.any (· != screen.style row col)))
    |>.map (· + 1) |>.getD renderedEnd
  let caret := (screen.cursor.filter fun (r, col) => r == row && renderedEnd ≤ col && col ≤ lastCol).map (·.2)
  let proofEnd := max paintedEnd (caret.getD renderedEnd)
  let endCol := if backend == .codex && (screen.style row gutter).faint &&
    ["↑", "↓"].any ((screen.at row).endsWith ·) then min proofEnd gutter else proofEnd
  visible ++ String.ofList (List.replicate (endCol - renderedEnd) ' ')

private def textSegment (items : List TextItem) : List Segment :=
  if items.isEmpty then [] else [.text items]

private def markerLength (text : String) : Option Nat := do
  let markerStart := "[Pasted Content "
  let field ← stripStart text markerStart
  let digits := String.ofList (field.toList.takeWhile Char.isDigit)
  let count ← digits.toNat?
  guard (count > 0)
  let suffix ← stripStart field digits
  let ending := " chars]"
  guard (suffix.startsWith ending)
  return markerStart.length + digits.length + ending.length

private def softTail : List TextItem → String
  | .rowBreak :: .text next :: rest => next ++ softTail rest
  | _ => ""

private def joinMarkerRows (needed : Nat) (text : String) :
    List TextItem → Option (String × List TextItem)
  | .rowBreak :: .text next :: rest =>
    if needed ≤ next.length then some (text ++ next, rest)
    else joinMarkerRows (needed - next.length) (text ++ next) rest
  | _ => none

private def joinWrappedMarkers (items : List TextItem) : Option (List TextItem) := do
  let mut remaining := items
  let mut joined := []
  for _ in [0:items.length] do
    let item :: rest := remaining | break
    remaining := rest
    if let .text text := item then
      if let some tail := (text.splitOn "[").getLast? then
        if tail.length < text.length then
          let fragment := "[" ++ tail
          if let some length := markerLength (fragment ++ softTail rest) then
            if fragment.length < length then
              let (text, rest) ← joinMarkerRows (length - fragment.length) text rest
              remaining := .text text :: rest
              continue
    joined := item :: joined
  return joined.reverse

private def codexSegments (items : List TextItem) : Option (List Segment) := do
  let items ← joinWrappedMarkers items
  let mut pending : List TextItem := []
  let mut segments := []
  for item in items do
    match item with
    | .rowBreak => pending := pending ++ [.rowBreak]
    | .text text =>
      let first :: parts := text.splitOn "[Pasted " | none
      if !first.isEmpty then pending := pending ++ [.text first]
      for part in parts do
        let content ← stripStart part "Content "
        let countField :: remainder := content.splitOn " chars]" | none
        guard (!remainder.isEmpty)
        let count ← countField.toNat?
        guard (count > 0)
        segments := segments ++ textSegment pending ++ [.scalars count]
        pending := []
        let tail := String.intercalate " chars]" remainder
        if !tail.isEmpty then pending := [.text tail]
  return segments ++ textSegment pending

def extract (backend : Backend) (screen : Screen) (editor : Editor) : Option ComposerText := do
  guard (editor.top < editor.bottom)
  let raw := editor.layout == "raw"
  let first ← readRow backend screen editor.top true editor.scrolled raw
  let range := (List.range (editor.bottom - editor.top - 1)).map (· + editor.top + 1)
  let normalize := fun row payload => if raw then payload else livePadding backend screen row payload
  let mut rows := [normalize editor.top first]
  for row in range do
    if let some payload := readRow backend screen row false editor.scrolled raw then
      rows := rows ++ [normalize row payload]
    else if editor.layout == "raw" then
      break
    else if (stripAsciiPadding (screen.at row)).isEmpty then
      rows := rows ++ [""]
    else
      return ← none
  let allItems := rows.zipIdx.flatMap fun (text, index) =>
    let previous := rows[index - 1]!
    let width := (geometry backend).textColumns screen.cols
    let word := ((text.toList.dropWhile (· == ' ')).takeWhile (· != ' '))
    let soft := raw || (!previous.isEmpty && !text.isEmpty &&
      ((Terminal.rowWrapped screen.frame (editor.top + index - 1)).getD false ||
        displayWidth previous + displayWidth (String.ofList word) + 1 > width))
    (if index == 0 then [] else if soft then [TextItem.rowBreak] else [.text "\n"]) ++
      (if text.isEmpty then [] else [.text text])
  let items := if raw then allItems.reverse.dropWhile (· == .rowBreak) |>.reverse else allItems
  let segments ← if backend == .codex then codexSegments items else some (textSegment items)
  let shellMode := if raw then
    (screen.at editor.top).startsWith "!" || (backend == .opencode &&
      ((screen.at (editor.bottom + 1)).splitOn "esc normal").length > 1)
    else editor.modePrefix.isSome
  return ⟨segments, if raw then some "!" else editor.modePrefix, rows.length, editor.clipped,
    editor.scrolled, items, shellMode⟩

inductive Comparison where
  | complete | «partial» | contradicting | unreadable
  deriving BEq, Repr

private def spaces (text : List Char) : List (List Char) :=
  match text with
  | ' ' :: rest => text :: spaces rest
  | _ => [text]

private def consumeText (states : List (List Char)) (item : TextItem) : List (List Char) :=
  match item with
  | .text value => states.filterMap fun rest =>
    let chars := value.toList
    if rest.take chars.length == chars then some (rest.drop chars.length) else none
  | .rowBreak => states.flatMap fun rest =>
    match rest with
    | '\n' :: tail => rest :: tail :: []
    | _ => spaces rest

private def compareText (text : ComposerText) (chunks : List String) (literal : String)
    (requireVisible : Bool) : Comparison := Id.run do
  let chars := literal.toList
  let hasPlaceholder := text.segments.any fun seg => match seg with | .text _ => false | _ => true
  if requireVisible && hasPlaceholder then return .unreadable
  let suffixes := if text.scrolled then (List.range (chars.length + 1)).map (chars.drop ·) else [chars]
  let remains := text.segments.foldl (fun states segment =>
    match segment with
    | .text items => items.foldl consumeText states
    | .scalars count => states.filterMap fun rest => if rest.length ≥ count then some (rest.drop count) else none
    | .lines count => states.flatMap fun rest => chunks.filterMap fun chunk =>
        let consumed := chunk.toList
        let next := rest.drop consumed.length
        if rest.take consumed.length == consumed && next.length + consumed.length == rest.length &&
            (chunk.splitOn "\n").length == count then some next else none) suffixes
  if text.scrolled || text.clipped then
    return if remains.isEmpty then .contradicting else .partial
  return if remains.contains [] then .complete else .contradicting

def compareLiteral (text : ComposerText) (chunks : List String) (requireVisible : Bool) : Comparison :=
  let literal := String.join chunks
  let visible := { text with segments := textSegment text.visibleItems }
  let shell := if text.shellMode then text.modePrefix >>= stripStart literal else none
  let exact := fun rendered => compareText visible chunks rendered true == .complete
  if !text.visibleItems.isEmpty && (exact literal || shell.any exact) then .complete else
  let full := compareText text chunks literal requireVisible
  if full == .contradicting then
    (shell.map fun rendered => compareText text chunks rendered requireVisible).getD full
  else full

private def fitLine (limit : Nat) (line : String) : Nat := Id.run do
  let mut rows := 1
  let mut used := 0
  let indentation := (line.toList.takeWhile (· == ' ')).length
  for _ in [:indentation] do
    if used == limit then
      rows := rows + 1
      used := 0
    used := used + 1
  let body := String.ofList (line.toList.drop indentation)
  for (word, index) in (body.splitOn " ").zipIdx do
    let cells := displayWidth word
    let separator := if index > 0 && used > 0 then 1 else 0
    if used > 0 && used + separator + cells ≤ limit then
      used := used + separator + cells
    else
      if used > 0 then
        rows := rows + 1
        used := 0
      if cells ≤ limit then
        used := cells
      else
        for ch in word.toList do
          let width := scalarWidth ch
          if used > 0 && used + width > limit then
            rows := rows + 1
            used := 0
          used := used + width
  return rows

def requiredRows (backend : Backend) (cols : Nat) (literal : String) : Option Nat := do
  let limit := (geometry backend).textColumns cols
  guard (limit > 0 && literal.toList.all (fun ch => scalarWidth ch ≤ limit))
  return ((literal.splitOn "\n").map (fitLine limit)).sum

attribute [spec_entry] extract compareLiteral requiredRows

end Detector

attribute [guide_entry] Detector.extract Detector.compareLiteral Detector.requiredRows
