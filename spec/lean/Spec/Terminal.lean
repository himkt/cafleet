import Spec.Guide

namespace Terminal

inductive Color where
  | default
  | indexed (value : UInt8)
  | rgb (red green blue : UInt8)
  deriving Inhabited, BEq, Repr

structure Attributes where
  fg : Color := .default
  bg : Color := .default
  bold : Bool := false
  faint : Bool := false
  italic : Bool := false
  underline : Bool := false
  inverse : Bool := false
  deriving Inhabited, BEq, Repr

structure Cell where
  contents : String := ""
  wide : Bool := false
  continuation : Bool := false
  attrs : Attributes := {}
  deriving Inhabited, BEq, Repr

structure Row where
  cells : Array Cell
  wrapped : Bool := false
  deriving Inhabited, BEq, Repr

structure Snapshot where
  rows : Nat
  cols : Nat
  grid : Array Row
  cursor : Nat × Nat
  alternateScreen : Bool
  bracketedPaste : Bool
  screenSeq : Nat
  cursorVisible : Bool := true
  deriving Inhabited, BEq, Repr

def validCell (rows cols row col : Nat) : Bool :=
  row < rows && col < cols

def cell (frame : Snapshot) (row col : Nat) : Option Cell := do
  if !validCell frame.rows frame.cols row col then return ← none
  let line ← frame.grid[row]?
  line.cells[col]?

theorem validCell_iff (rows cols row col : Nat) :
    validCell rows cols row col = true ↔ row < rows ∧ col < cols := by
  simp [validCell]

theorem cell_at_pending_wrap (frame : Snapshot) (row : Nat) :
    cell frame row frame.cols = none := by
  simp [cell, validCell]

def pendingWrap (cols col width : Nat) : Bool := col + width > cols

theorem pendingWrap_at_last_column (cols width : Nat) (positive : 0 < width) :
    pendingWrap cols cols width = true := by
  simp [pendingWrap]
  omega

theorem no_wrap_when_glyph_fits (cols col width : Nat) (fits : col + width ≤ cols) :
    pendingWrap cols col width = false := by
  simp [pendingWrap, Nat.not_lt.mpr fits]

private def visible (cell : Cell) : Bool := !cell.contents.isEmpty || cell.continuation

private def renderRow (row : Row) : String :=
  let last := row.cells.foldl (fun (index, last) cell =>
    (index + 1, if visible cell then index + 1 else last)) (0, 0)
  (row.cells.extract 0 last.2).foldl (fun text cell =>
    if cell.continuation then text
    else text ++ (if cell.contents.isEmpty then " " else cell.contents)) ""

def rowText (frame : Snapshot) (row : Nat) : Option String :=
  frame.grid[row]?.map renderRow

def rowWrapped (frame : Snapshot) (row : Nat) : Option Bool :=
  frame.grid[row]?.map (·.wrapped)

def logicalLines (frame : Snapshot) : List String :=
  let (lines, suffix) := frame.grid.foldl (fun (lines, accumulated) row =>
    let text := accumulated ++ renderRow row
    if row.wrapped then (lines, text) else (text :: lines, "")) ([], "")
  if suffix.isEmpty then lines.reverse else (suffix :: lines).reverse

private structure Cursor where
  row : Nat := 0
  col : Nat := 0
  origin : Bool := false
  deriving Inhabited

private structure Buffer where
  grid : Array Row
  cursor : Cursor := {}
  saved : Cursor := {}
  top : Nat := 0
  bottom : Nat
  deriving Inhabited

private inductive Parser where
  | ground
  | utf8 (value remaining low high : Nat)
  | escape (intermediate : Bool)
  | csi (marker : Nat) (params : Array (List Nat)) (parts : List Nat)
      (value : Nat) (count : Nat) (started invalid : Bool)
  | string (kind : Nat)
  deriving Inhabited

structure State where
  private mk ::
  private rows : Nat
  private cols : Nat
  private primary : Buffer
  private alternate : Buffer
  private usingAlternate : Bool := false
  private paste : Bool := false
  private attrs : Attributes := {}
  private savedAttrs : Attributes := {}
  private last : Option Char := none
  private scrolled : Nat := 0
  private parser : Parser := .ground
  private seq : Nat := 0
  private cursorVisible : Bool := true

private def blankRow (cols : Nat) : Row := ⟨Array.replicate cols {}, false⟩

private def freshBuffer (rows cols : Nat) : Buffer :=
  { grid := Array.replicate rows (blankRow cols), bottom := rows - 1 }

private def fresh (rows cols : Nat) : State :=
  { rows, cols, primary := freshBuffer rows cols, alternate := freshBuffer rows cols }

private def validDimension (value : Nat) : Bool := value > 0 && value ≤ 65535

def initial (rows cols : Nat) : Except String State :=
  if validDimension rows && validDimension cols then .ok (fresh rows (max cols 2))
  else .error "terminal dimensions must be positive unsigned 16-bit integers"

private def active (state : State) : Buffer :=
  if state.usingAlternate then state.alternate else state.primary

private def withActive (state : State) (buffer : Buffer) : State :=
  if state.usingAlternate then { state with alternate := buffer }
  else { state with primary := buffer }

private def edit (state : State) (f : Buffer → Buffer) : State :=
  withActive state (f (active state))

private def move (state : State) (f : Cursor → Cursor) : State :=
  edit state fun buffer => { buffer with cursor := f buffer.cursor }

def snapshot (state : State) : Snapshot :=
  let buffer := active state
  { rows := state.rows, cols := state.cols, grid := buffer.grid
    cursor := (buffer.cursor.row, buffer.cursor.col), alternateScreen := state.usingAlternate
    bracketedPaste := state.paste, screenSeq := state.seq, cursorVisible := state.cursorVisible }

private def updateRow (state : State) (row : Nat) (f : Row → Row) : State :=
  edit state fun buffer => { buffer with grid := buffer.grid.modify row f }

private def rowAt (state : State) (row : Nat) : Row :=
  (active state).grid[row]!

private def shiftRows (state : State) (top bottom count : Nat) (up : Bool) : State :=
  let buffer := active state
  let n := min count (bottom + 1 - top)
  let blanks := Array.replicate n (blankRow state.cols)
  let middle := if up then buffer.grid.extract (top + n) (bottom + 1) ++ blanks
    else blanks ++ buffer.grid.extract top (bottom + 1 - n)
  let shifted := buffer.grid.extract 0 top ++ middle ++ buffer.grid.extract (bottom + 1) state.rows
  let grid := shifted.modify bottom fun row => { row with wrapped := false }
  withActive state { buffer with grid }

private def scroll (state : State) (count : Nat) (up : Bool) : State :=
  let buffer := active state
  let next := shiftRows state buffer.top buffer.bottom count up
  if up && buffer.top == 0 && !state.usingAlternate then
    { next with scrolled := state.scrolled + min count (buffer.bottom + 1) }
  else next

private def inside (buffer : Buffer) : Bool :=
  buffer.top ≤ buffer.cursor.row && buffer.cursor.row ≤ buffer.bottom

private def lineFeed (state : State) : State :=
  let buffer := active state
  if buffer.cursor.row == buffer.bottom then scroll state 1 true
  else move state fun cursor => { cursor with row := min (cursor.row + 1) (state.rows - 1) }

private def reverseIndex (state : State) : State :=
  let buffer := active state
  if buffer.cursor.row == buffer.top || buffer.cursor.row == 0 then
    scroll state 1 false
  else move state fun cursor => { cursor with row := cursor.row - 1 }

private def c0 (state : State) (byte : Nat) : State :=
  match byte with
  | 8 => move state fun c => { c with col := c.col - 1 }
  | 9 => move state fun c => { c with col := min ((c.col / 8 + 1) * 8) (state.cols - 1) }
  | 10 | 11 | 12 => lineFeed state
  | 13 => move state fun c => { c with col := 0 }
  | _ => state

private def save (state : State) : State :=
  edit { state with savedAttrs := state.attrs } fun b => { b with saved := b.cursor }

private def restore (state : State) : State :=
  edit { state with attrs := state.savedAttrs } fun b => { b with cursor := b.saved }

private def clearGlyph (cells : Array Cell) (col : Nat) : Array Cell :=
  cells.modify col fun cell => { attrs := cell.attrs }

private def eraseCell (cells : Array Cell) (col : Nat) (attrs : Attributes) : Array Cell :=
  let current := cells[col]!
  let cleaned := if current.wide then clearGlyph cells (col + 1)
    else if current.continuation then clearGlyph cells (col - 1)
    else cells
  cleaned.set! col { attrs }

private def eraseRange (row : Row) (start stop : Nat) (attrs : Attributes) : Row :=
  let endOfGlyph := row.cells.size - (if row.cells[row.cells.size - 1]!.continuation then 2 else 1)
  { cells := (List.range' start (stop - start)).foldl (fun cells col => eraseCell cells col attrs)
      row.cells
    wrapped := row.wrapped && !(start ≤ endOfGlyph && endOfGlyph < stop) &&
      !(start ≤ row.cells.size - 1 && row.cells.size - 1 < stop) }

private def eraseLine (state : State) (mode : Nat) : State :=
  let cursor := (active state).cursor
  match mode with
  | 0 => updateRow state cursor.row fun row => eraseRange row cursor.col state.cols state.attrs
  | 1 => updateRow state cursor.row fun row => eraseRange row 0 (min (cursor.col + 1) state.cols) state.attrs
  | 2 => updateRow state cursor.row fun row => eraseRange row 0 state.cols state.attrs
  | _ => state

private def eraseDisplay (state : State) (mode : Nat) : State :=
  let cursor := (active state).cursor
  let clear := fun s r => updateRow s r fun row => eraseRange row 0 state.cols state.attrs
  match mode with
  | 0 => eraseLine ((List.range' (cursor.row + 1) (state.rows - cursor.row - 1)).foldl clear state) 0
  | 1 => eraseLine ((List.range cursor.row).foldl clear state) 1
  | 2 => (List.range state.rows).foldl clear state
  | 3 => if state.usingAlternate then state else { state with scrolled := 0 }
  | _ => state

private def shiftCells (state : State) (count : Nat) (insert : Bool) : State :=
  let cursor := (active state).cursor
  let col := cursor.col
  let n := min count (state.cols - col)
  if n == 0 then updateRow state cursor.row fun row => { row with wrapped := false }
  else updateRow state cursor.row fun row =>
    let pre := row.cells.extract 0 col
    let pre := if row.cells[col]!.continuation then clearGlyph pre (col - 1) else pre
    let blank := Array.replicate n ({} : Cell)
    let tailStart := if insert then col else col + n
    let tailStop := if insert then state.cols - n else state.cols
    let tail := row.cells.extract tailStart tailStop
    let tail := if tail[0]?.any (·.continuation) then clearGlyph tail 0 else tail
    let tail := if tail[tail.size - 1]?.any (·.wide) then clearGlyph tail (tail.size - 1) else tail
    { cells := if insert then pre ++ blank ++ tail else pre ++ tail ++ blank }

private def vertical (state : State) (n : Nat) (up : Bool) : State :=
  let buffer := active state
  let (top, bottom) := if inside buffer then (buffer.top, buffer.bottom) else (0, state.rows - 1)
  move state fun c => { c with row := if up then max top (c.row - n) else min bottom (c.row + n) }

private def dimensions (buffer : Buffer) (oldRows rows cols scrolled : Nat) (primary : Bool) :
    Buffer × Nat :=
  let removed := oldRows - rows
  let topDropped := removed - (oldRows - 1 - buffer.cursor.row)
  let added := rows - oldRows
  let topAdded := if primary then min scrolled added else 0
  let blanks := fun count => Array.replicate count (blankRow cols)
  let grid := blanks topAdded ++ buffer.grid.extract topDropped (min oldRows (rows + topDropped))
    ++ blanks (added - topAdded)
  let grid := grid.mapIdx fun index row =>
    if row.cells.size == cols then { row with wrapped := row.wrapped && index + 1 < rows }
    else
      let resized := row.cells.extract 0 cols ++ Array.replicate (cols - row.cells.size) {}
      let resized := if resized[cols - 1]!.wide then clearGlyph resized (cols - 1) else resized
      { cells := resized }
  let position := fun (c : Cursor) =>
    { c with row := min (c.row - topDropped + topAdded) (rows - 1), col := min c.col (cols - 1) }
  ({ grid, cursor := position buffer.cursor, saved := position buffer.saved, bottom := rows - 1 },
    scrolled + (if primary then topDropped else 0) - topAdded)

def resize (state : State) (rows cols : Nat) : Except String State := do
  if !(validDimension rows && validDimension cols) then
    throw "terminal dimensions must be positive unsigned 16-bit integers"
  let cols := max 2 cols
  let next := { state with seq := state.seq + 1 }
  if rows == state.rows && cols == state.cols then return next
  let (primary, scrolled) := dimensions state.primary state.rows rows cols state.scrolled true
  let (alternate, _) := dimensions state.alternate state.rows rows cols 0 false
  return { next with rows, cols, primary, alternate, scrolled }

private structure WidthData where
  replacementCharacter : Nat
  emojiSelector : Nat
  zeroWidth : Array (Nat × Nat)
  wideWidth : Array (Nat × Nat)
  variations : Array (Nat × Array (Nat × Nat))
  deriving Lean.FromJson, Lean.ToExpr

private def widths : WidthData := by_elab
  let some raw ← IO.getEnv "CAFLEET_PROOF_WIDTHS"
    | throwError "Run the proof task to supply the terminal width library"
  match Lean.Json.parse raw >>= Lean.fromJson? (α := WidthData) with
  | .ok data => return Lean.toExpr data
  | .error reason => throwError "Invalid terminal width data: {reason}"

private def inRanges (ranges : Array (Nat × Nat)) (value : Nat) : Bool :=
  ranges.any fun (low, high) => low ≤ value && value ≤ high

def scalarWidth (glyph : Char) : Nat :=
  let code := glyph.toNat
  if code < 128 then 1
  else if inRanges widths.zeroWidth code then 0
  else if inRanges widths.wideWidth code then 2
  else 1

private def presentationWide (base variation : Char) : Bool :=
  let wide := scalarWidth base == 2
  let changes := widths.variations.any fun (selector, ranges) =>
    variation.toNat == selector && inRanges ranges base.toNat
  wide != changes

private def nextPrintRow (state : State) (wrapped : Bool) : State :=
  let buffer := active state
  let next := lineFeed (move state fun c => { c with col := 0 })
  let scrolled := buffer.cursor.row == buffer.bottom
  if scrolled && buffer.cursor.row == 0 then next
  else
    let prior := buffer.cursor.row - (if scrolled then 1 else 0)
    let newRow := (active next).cursor.row
    updateRow next prior fun row => { row with wrapped := wrapped && prior + 1 == newRow }

private def writeGlyph (row : Row) (col : Nat) (glyph : Cell) (attrs : Attributes) : Row :=
  let previous := row.cells[col]!
  let cells := if previous.continuation then clearGlyph row.cells (col - 1) else row.cells
  let cells := cells.set! col glyph
  if glyph.wide then
    let nextWide := cells[col + 1]!.wide
    let cells := cells.set! (col + 1) { continuation := true }
    let cells := if nextWide then cells.set! (col + 2) { attrs } else cells
    { cells, wrapped := row.wrapped && !(nextWide && col + 3 == cells.size) }
  else if previous.wide then
    { row with cells := cells.set! (col + 1) { contents := " ", attrs } }
  else { row with cells }

private def printBase (state : State) (glyph : Char) (width : Nat) : State :=
  let cursor := (active state).cursor
  let next := if pendingWrap state.cols cursor.col width then
      nextPrintRow state (visible (rowAt state cursor.row).cells[state.cols - 1]!)
    else state
  let cursor := (active next).cursor
  let next := updateRow next cursor.row fun row =>
    writeGlyph row cursor.col { contents := String.singleton glyph, wide := width == 2, attrs := state.attrs } state.attrs
  move { next with last := some glyph } fun c => { c with col := c.col + width }

private def appendMark (state : State) (glyph : Char) : State :=
  let cursor := (active state).cursor
  if cursor.col == 0 then state
  else
    let cells := (rowAt state cursor.row).cells
    let col := cursor.col - (if cells[cursor.col - 1]!.continuation then 2 else 1)
    let original := cells[col]!
    if original.contents.utf8ByteSize ≥ 18 then state
    else
      let text := (if original.contents.isEmpty then " " else original.contents).push glyph
      let wide := if glyph.toNat == widths.emojiSelector then
          let chars := text.toList
          presentationWide chars[0]! chars[1]!
        else original.wide
      let painted := { original with contents := text, wide }
      if original.wide == wide then
        updateRow state cursor.row fun row => { row with cells := row.cells.set! col painted }
      else if !wide then updateRow state cursor.row fun row => writeGlyph row col painted state.attrs
      else if col + 1 == state.cols then
        let cleared := updateRow state cursor.row fun row => { row with cells := clearGlyph row.cells col }
        let next := nextPrintRow cleared false
        let next := updateRow next (active next).cursor.row fun row => writeGlyph row 0 painted state.attrs
        move next fun c => { c with col := 2 }
      else
        let next := updateRow state cursor.row fun row => writeGlyph row col painted state.attrs
        move next fun c => { c with col := c.col + 1 }

private def printGlyph (state : State) (glyph : Char) : State :=
  let width := scalarWidth glyph
  if width == 0 then appendMark state glyph else printBase state glyph width

private def setColor (attrs : Attributes) (key : Nat) (color : Color) : Attributes :=
  if key == 38 then { attrs with fg := color } else { attrs with bg := color }

private def colorComponents (selector : Nat) (values : List Nat) : Option Color :=
  match selector, values with
  | 5, [index] => if index ≤ 255 then some (.indexed index.toUInt8) else none
  | 2, [r, g, b] => if r ≤ 255 && g ≤ 255 && b ≤ 255 then some (.rgb r.toUInt8 g.toUInt8 b.toUInt8)
    else none
  | _, _ => none

private def style (attrs : Attributes) (key : Nat) : Attributes :=
  match key with
  | 0 => {}
  | 1 => { attrs with bold := true, faint := false }
  | 2 => { attrs with bold := false, faint := true }
  | 3 => { attrs with italic := true }
  | 4 => { attrs with underline := true }
  | 7 => { attrs with inverse := true }
  | 22 => { attrs with bold := false, faint := false }
  | 23 => { attrs with italic := false }
  | 24 => { attrs with underline := false }
  | 27 => { attrs with inverse := false }
  | 39 => { attrs with fg := .default }
  | 49 => { attrs with bg := .default }
  | k =>
    if 30 ≤ k && k ≤ 37 then { attrs with fg := .indexed (k - 30).toUInt8 }
    else if 40 ≤ k && k ≤ 47 then { attrs with bg := .indexed (k - 40).toUInt8 }
    else if 90 ≤ k && k ≤ 97 then { attrs with fg := .indexed (k - 82).toUInt8 }
    else if 100 ≤ k && k ≤ 107 then { attrs with bg := .indexed (k - 92).toUInt8 }
    else attrs

private def sgr (attrs : Attributes) (params : List (List Nat)) : Attributes :=
  match params with
  | [] => attrs
  | [38] :: [5] :: [index] :: rest =>
    match colorComponents 5 [index] with
    | some color => sgr (setColor attrs 38 color) rest
    | none => attrs
  | [48] :: [5] :: [index] :: rest =>
    match colorComponents 5 [index] with
    | some color => sgr (setColor attrs 48 color) rest
    | none => attrs
  | [38] :: [2] :: [r] :: [g] :: [b] :: rest =>
    match colorComponents 2 [r, g, b] with
    | some color => sgr (setColor attrs 38 color) rest
    | none => attrs
  | [48] :: [2] :: [r] :: [g] :: [b] :: rest =>
    match colorComponents 2 [r, g, b] with
    | some color => sgr (setColor attrs 48 color) rest
    | none => attrs
  | [38] :: _ | [48] :: _ => attrs
  | [key] :: rest => sgr (style attrs key) rest
  | (key :: selector :: values) :: rest =>
    if (key == 38 || key == 48) &&
        ((selector == 5 && values.length == 1) || (selector == 2 && values.length == 3)) then
      match colorComponents selector values with
      | some color => sgr (setColor attrs key color) rest
      | none => attrs
    else sgr attrs rest
  | _ :: rest => sgr attrs rest

private def decMode (state : State) (set : Bool) (mode : List Nat) : State :=
  match mode with
  | [6] =>
    let row := if set then (active state).top else 0
    move state fun _ => { row, origin := set }
  | [25] => { state with cursorVisible := set }
  | [47] => { state with usingAlternate := set }
  | [1049] =>
    if set then { save state with alternate := freshBuffer state.rows state.cols, usingAlternate := true }
    else restore { state with usingAlternate := false }
  | [2004] => { state with paste := set }
  | _ => state

private def csiDispatch (state : State) (marker final : Nat) (params : Array (List Nat)) : State :=
  let arg : Nat → Nat → Nat := fun i fallback =>
    match params[i]?.bind List.head? with
    | none | some 0 => fallback
    | some n => n
  let n : Nat := arg 0 1
  let buffer := active state
  let setCol := fun (s : State) col => move s fun cursor => { cursor with col }
  if marker == 63 then
    match final with
    | 104 | 108 => params.foldl (fun s p => decMode s (final == 104) p) state
    | 74 => eraseDisplay state (arg 0 0)
    | 75 => eraseLine state (arg 0 0)
    | _ => state
  else if marker != 0 then state
  else match final with
    | 65 => vertical state n true
    | 66 => vertical state n false
    | 67 => setCol state (min (buffer.cursor.col + n) (state.cols - 1))
    | 68 => setCol state (buffer.cursor.col - n)
    | 69 => vertical (setCol state 0) n false
    | 70 => vertical (setCol state 0) n true
    | 71 | 96 => setCol state (min (n - 1) (state.cols - 1))
    | 100 => move state fun c => { c with row := min (n - 1) (state.rows - 1) }
    | 72 | 102 =>
      let row := if buffer.cursor.origin then min (buffer.top + n - 1) buffer.bottom
        else min (n - 1) (state.rows - 1)
      move state fun c => { c with row, col := min (arg 1 1 - 1) (state.cols - 1) }
    | 74 => eraseDisplay state (arg 0 0)
    | 75 => eraseLine state (arg 0 0)
    | 88 => updateRow state buffer.cursor.row fun row =>
      eraseRange row buffer.cursor.col (min (buffer.cursor.col + n) state.cols) state.attrs
    | 64 | 80 => shiftCells state n (final == 64)
    | 76 | 77 =>
      if inside buffer then shiftRows state buffer.cursor.row buffer.bottom n (final == 77)
      else state
    | 83 | 84 => scroll state n (final == 83)
    | 114 =>
      let last : Nat := min (arg 1 state.rows) state.rows
      let bounds : Nat × Nat := if Nat.blt n last then (n - 1, last - 1) else (0, state.rows - 1)
      edit state fun b =>
        { b with top := bounds.1, bottom := bounds.2, cursor := { b.cursor with row := bounds.1, col := 0 } }
    | 98 =>
      match state.last with
      | none => state
      | some glyph => (List.range n).foldl (fun s _ => printGlyph s glyph) state
    | 109 => { state with attrs := sgr state.attrs params.toList }
    | _ => state

private def escaped (state : State) (byte : Nat) : State :=
  match byte with
  | 55 => save state
  | 56 => restore state
  | 77 => reverseIndex state
  | 99 => { fresh state.rows state.cols with seq := state.seq }
  | _ => state

private def ground (state : State) (byte : Nat) : State :=
  if byte == 27 then { state with parser := .escape false }
  else if byte < 32 then c0 state byte
  else if byte < 127 then printGlyph state (Char.ofNat byte)
  else if byte ≥ 194 && byte ≤ 223 then { state with parser := .utf8 (byte - 192) 1 128 191 }
  else if byte ≥ 224 && byte ≤ 239 then
    let low := if byte == 224 then 160 else 128
    let high := if byte == 237 then 159 else 191
    { state with parser := .utf8 (byte - 224) 2 low high }
  else if byte ≥ 240 && byte ≤ 244 then
    let low := if byte == 240 then 144 else 128
    let high := if byte == 244 then 143 else 191
    { state with parser := .utf8 (byte - 240) 3 low high }
  else state

private def consume (state : State) (raw : UInt8) : State :=
  let byte := raw.toNat
  let abort := byte == 24 || byte == 26
  let reset := { state with parser := .ground }
  match state.parser with
  | .ground => ground state byte
  | .utf8 value remaining low high =>
    if byte < low || byte > high then ground reset byte
    else
      let code := value * 64 + byte - 128
      if remaining > 1 then { state with parser := .utf8 code (remaining - 1) 128 191 }
      else if code ≤ 159 || code == widths.replacementCharacter then reset
      else printGlyph reset (Char.ofNat code)
  | .escape intermediate =>
    if abort then reset
    else if byte == 27 || byte == 127 then state
    else if byte < 32 then c0 state byte
    else if byte < 48 then { state with parser := .escape true }
    else if byte > 126 then state
    else if intermediate then reset
    else match byte with
      | 91 => { state with parser := .csi 0 #[] [] 0 0 false false }
      | 80 | 88 | 93 | 94 | 95 => { state with parser := .string byte }
      | _ => escaped reset byte
  | .csi marker params parts value count started invalid =>
    if abort then reset
    else if byte == 27 then { state with parser := .escape false }
    else if byte < 32 then c0 state byte
    else if byte == 127 || byte > 126 then state
    else if byte ≥ 64 then
      if invalid then reset
      else
        let groups := if count < 32 then params.push (value :: parts).reverse
          else if parts.isEmpty then params else params.push parts.reverse
        csiDispatch reset marker byte groups
    else if byte ≥ 60 then
      { state with parser := .csi (if started then marker else byte) params parts value count true (invalid || started) }
    else if byte < 48 then { state with parser := .csi marker params parts value count true true }
    else if byte == 58 || byte == 59 then
      if count ≥ 32 then state
      else if byte == 58 then
        { state with parser := .csi marker params (value :: parts) 0 (count + 1) true invalid }
      else { state with parser := .csi marker (params.push (value :: parts).reverse) [] 0 (count + 1) true invalid }
    else
      let nextValue := min 65535 (value * 10 + byte - 48)
      { state with parser := .csi marker params parts nextValue count true invalid }
  | .string kind =>
    if byte == 27 then { state with parser := .escape false }
    else if abort || (kind == 93 && byte == 7) || (kind == 80 && byte == 156) then reset
    else state

private def asciiControl (byte : UInt8) : Bool := byte < 32 || byte == 127

private def advanceByte (state : State) (byte : UInt8) : State :=
  consume { state with seq := state.seq + 1 } byte

private def observeByte (trace : State × List Snapshot × Bool) (byte : UInt8) :
    State × List Snapshot × Bool :=
  let emits := asciiControl byte
  let frames := if emits && trace.2.2 then snapshot trace.1 :: trace.2.1 else trace.2.1
  let next := advanceByte trace.1 byte
  let frames := if emits then snapshot next :: frames else frames
  (next, frames, !emits)

def feed (state : State) (bytes : ByteArray) : State × List Snapshot :=
  let trace := bytes.data.foldl observeByte (state, [], false)
  let frames := if trace.2.2 then snapshot trace.1 :: trace.2.1 else trace.2.1
  (trace.1, frames.reverse)

def feedFinal (state : State) (bytes : ByteArray) : State :=
  bytes.data.foldl advanceByte state

private theorem observeByte_fold_state (bytes : List UInt8)
    (trace : State × List Snapshot × Bool) :
    (bytes.foldl observeByte trace).1 = bytes.foldl advanceByte trace.1 := by
  induction bytes generalizing trace with
  | nil => rfl
  | cons byte remaining ih =>
    simp only [List.foldl_cons]
    rw [ih]
    rfl

theorem feedFinal_eq (state : State) (bytes : ByteArray) :
    feedFinal state bytes = (feed state bytes).1 := by
  unfold feedFinal feed
  simp only [← Array.foldl_toList]
  exact (observeByte_fold_state bytes.data.toList (state, [], false)).symm

attribute [spec_entry] validCell cell validCell_iff cell_at_pending_wrap pendingWrap
  pendingWrap_at_last_column no_wrap_when_glyph_fits initial snapshot rowText rowWrapped
  logicalLines scalarWidth resize feed feedFinal feedFinal_eq

end Terminal

attribute [guide_entry] Terminal.initial Terminal.feed Terminal.snapshot Terminal.validCell
  Terminal.cell Terminal.validCell_iff Terminal.feedFinal Terminal.feedFinal_eq Terminal.scalarWidth
  Terminal.pendingWrap Terminal.pendingWrap_at_last_column Terminal.resize Terminal.rowText
  Terminal.rowWrapped Terminal.logicalLines
