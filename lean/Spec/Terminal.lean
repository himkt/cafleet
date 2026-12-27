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

private def zeroWidth : Array (Nat × Nat) := #[
  (0xAD, 0xAD), (0x300, 0x36F), (0x483, 0x489), (0x591, 0x5BD), (0x5BF, 0x5BF),
  (0x5C1, 0x5C2), (0x5C4, 0x5C5), (0x5C7, 0x5C9), (0x605, 0x605), (0x610, 0x61A),
  (0x61C, 0x61C), (0x64B, 0x65F), (0x670, 0x670), (0x6D6, 0x6DC), (0x6DF, 0x6E4),
  (0x6E7, 0x6E8), (0x6EA, 0x6ED), (0x70F, 0x70F), (0x711, 0x711), (0x730, 0x74A),
  (0x7A6, 0x7B0), (0x7EB, 0x7F3), (0x7FD, 0x7FD), (0x816, 0x819), (0x81B, 0x823),
  (0x825, 0x827), (0x829, 0x82D), (0x859, 0x85B), (0x890, 0x891), (0x897, 0x89F),
  (0x8CA, 0x902), (0x93A, 0x93A), (0x93C, 0x93C), (0x941, 0x948), (0x94D, 0x94D),
  (0x951, 0x957), (0x962, 0x963), (0x981, 0x981), (0x9BC, 0x9BC), (0x9BE, 0x9BE),
  (0x9C1, 0x9C4), (0x9CD, 0x9CD), (0x9D7, 0x9D7), (0x9E2, 0x9E3), (0x9FE, 0x9FE),
  (0xA01, 0xA02), (0xA3C, 0xA3C), (0xA41, 0xA42), (0xA47, 0xA48), (0xA4B, 0xA4D),
  (0xA51, 0xA51), (0xA70, 0xA71), (0xA75, 0xA75), (0xA81, 0xA82), (0xABC, 0xABC),
  (0xAC1, 0xAC5), (0xAC7, 0xAC8), (0xACD, 0xACD), (0xAE2, 0xAE3), (0xAFA, 0xAFF),
  (0xB01, 0xB01), (0xB3C, 0xB3C), (0xB3E, 0xB3F), (0xB41, 0xB44), (0xB4D, 0xB4D),
  (0xB53, 0xB57), (0xB62, 0xB63), (0xB82, 0xB82), (0xBBE, 0xBBE), (0xBC0, 0xBC0),
  (0xBCD, 0xBCD), (0xBD7, 0xBD7), (0xC00, 0xC00), (0xC04, 0xC04), (0xC3C, 0xC3C),
  (0xC3E, 0xC40), (0xC46, 0xC48), (0xC4A, 0xC4D), (0xC55, 0xC56), (0xC62, 0xC63),
  (0xC81, 0xC81), (0xCBC, 0xCBC), (0xCBF, 0xCC0), (0xCC2, 0xCC2), (0xCC6, 0xCC8),
  (0xCCA, 0xCCD), (0xCD5, 0xCD6), (0xCE2, 0xCE3), (0xD00, 0xD01), (0xD3B, 0xD3C),
  (0xD3E, 0xD3E), (0xD41, 0xD44), (0xD4D, 0xD4E), (0xD57, 0xD57), (0xD62, 0xD63),
  (0xD81, 0xD81), (0xDCA, 0xDCA), (0xDCF, 0xDCF), (0xDD2, 0xDD4), (0xDD6, 0xDD6),
  (0xDDF, 0xDDF), (0xE31, 0xE31), (0xE34, 0xE3A), (0xE47, 0xE4E), (0xEB1, 0xEB1),
  (0xEB4, 0xEBC), (0xEC8, 0xECE), (0xF18, 0xF19), (0xF35, 0xF35), (0xF37, 0xF37),
  (0xF39, 0xF39), (0xF71, 0xF7E), (0xF80, 0xF84), (0xF86, 0xF87), (0xF8D, 0xF97),
  (0xF99, 0xFBC), (0xFC6, 0xFC6), (0x102D, 0x1030), (0x1032, 0x1037), (0x1039, 0x103A),
  (0x103D, 0x103E), (0x1058, 0x1059), (0x105E, 0x1060), (0x1071, 0x1074), (0x1082, 0x1082),
  (0x1085, 0x1086), (0x108D, 0x108D), (0x109D, 0x109D), (0x1160, 0x11FF), (0x135D, 0x135F),
  (0x1712, 0x1715), (0x1732, 0x1734), (0x1752, 0x1753), (0x1772, 0x1773), (0x17B4, 0x17B5),
  (0x17B7, 0x17BD), (0x17C6, 0x17C6), (0x17C9, 0x17D3), (0x17DD, 0x17DD), (0x180B, 0x180F),
  (0x1885, 0x1886), (0x18A9, 0x18A9), (0x1920, 0x1922), (0x1927, 0x1928), (0x1932, 0x1932),
  (0x1939, 0x193B), (0x1A17, 0x1A18), (0x1A1B, 0x1A1B), (0x1A56, 0x1A56), (0x1A58, 0x1A5E),
  (0x1A60, 0x1A60), (0x1A62, 0x1A62), (0x1A65, 0x1A6C), (0x1A73, 0x1A7C), (0x1A7F, 0x1A7F),
  (0x1AB0, 0x1AF0), (0x1B00, 0x1B03), (0x1B34, 0x1B3D), (0x1B42, 0x1B44), (0x1B6B, 0x1B73),
  (0x1B80, 0x1B81), (0x1BA2, 0x1BA5), (0x1BA8, 0x1BAD), (0x1BE6, 0x1BE6), (0x1BE8, 0x1BE9),
  (0x1BED, 0x1BED), (0x1BEF, 0x1BF3), (0x1C2C, 0x1C33), (0x1C36, 0x1C37), (0x1CD0, 0x1CD2),
  (0x1CD4, 0x1CE0), (0x1CE2, 0x1CE8), (0x1CED, 0x1CED), (0x1CF4, 0x1CF4), (0x1CF8, 0x1CF9),
  (0x1DC0, 0x1DFF), (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x206F), (0x20D0, 0x20F0),
  (0x2CEF, 0x2CF1), (0x2DE0, 0x2DFF), (0x302A, 0x302F), (0x3099, 0x309A), (0x3164, 0x3164),
  (0xA66F, 0xA672), (0xA674, 0xA67D), (0xA69E, 0xA69F), (0xA6F0, 0xA6F1), (0xA802, 0xA802),
  (0xA806, 0xA806), (0xA80B, 0xA80B), (0xA825, 0xA826), (0xA82C, 0xA82C), (0xA8C4, 0xA8C5),
  (0xA8E0, 0xA8F1), (0xA8FA, 0xA8FA), (0xA8FF, 0xA8FF), (0xA926, 0xA92D), (0xA947, 0xA951),
  (0xA953, 0xA953), (0xA980, 0xA982), (0xA9B3, 0xA9B3), (0xA9B6, 0xA9B9), (0xA9BC, 0xA9BD),
  (0xA9C0, 0xA9C0), (0xA9E5, 0xA9E5), (0xAA29, 0xAA2E), (0xAA31, 0xAA32), (0xAA35, 0xAA36),
  (0xAA43, 0xAA43), (0xAA4C, 0xAA4C), (0xAA7C, 0xAA7C), (0xAAB0, 0xAAB0), (0xAAB2, 0xAAB4),
  (0xAAB7, 0xAAB8), (0xAABE, 0xAABF), (0xAAC1, 0xAAC1), (0xAAEC, 0xAAED), (0xAAF6, 0xAAF6),
  (0xABE5, 0xABE5), (0xABE8, 0xABE8), (0xABED, 0xABED), (0xD7B0, 0xD7C6), (0xD7CB, 0xD7FB),
  (0xFB1E, 0xFB1E), (0xFE00, 0xFE0F), (0xFE20, 0xFE2F), (0xFEFF, 0xFEFF), (0xFFA0, 0xFFA0),
  (0xFFF0, 0xFFF8), (0x101FD, 0x101FD), (0x102E0, 0x102E0), (0x10376, 0x1037A), (0x10A01, 0x10A03),
  (0x10A05, 0x10A06), (0x10A0C, 0x10A0F), (0x10A38, 0x10A3A), (0x10A3F, 0x10A3F), (0x10AE5, 0x10AE6),
  (0x10D24, 0x10D27), (0x10D69, 0x10D6D), (0x10EAB, 0x10EAC), (0x10ECB, 0x10ECF), (0x10EF0, 0x10EFF),
  (0x10F46, 0x10F50), (0x10F82, 0x10F85), (0x11001, 0x11001), (0x11038, 0x11046), (0x11070, 0x11070),
  (0x11073, 0x11074), (0x1107F, 0x11081), (0x110B3, 0x110B6), (0x110B9, 0x110BA), (0x110C2, 0x110C2),
  (0x11100, 0x11102), (0x11127, 0x1112B), (0x1112D, 0x11134), (0x11173, 0x11173), (0x11180, 0x11181),
  (0x111B6, 0x111BE), (0x111C0, 0x111C0), (0x111C2, 0x111C3), (0x111C9, 0x111CC), (0x111CF, 0x111CF),
  (0x1122F, 0x11231), (0x11234, 0x11237), (0x1123E, 0x1123E), (0x11241, 0x11241), (0x112DF, 0x112DF),
  (0x112E3, 0x112EA), (0x11300, 0x11301), (0x1133B, 0x1133C), (0x1133E, 0x1133E), (0x11340, 0x11340),
  (0x1134D, 0x1134D), (0x11357, 0x11357), (0x11366, 0x1136C), (0x11370, 0x11374), (0x113B8, 0x113B8),
  (0x113BB, 0x113C0), (0x113C2, 0x113C2), (0x113C5, 0x113C5), (0x113C7, 0x113C9), (0x113CE, 0x113D2),
  (0x113E1, 0x113E2), (0x11438, 0x1143F), (0x11442, 0x11444), (0x11446, 0x11446), (0x1145E, 0x1145E),
  (0x114B0, 0x114B0), (0x114B3, 0x114B8), (0x114BA, 0x114BA), (0x114BD, 0x114BD), (0x114BF, 0x114C0),
  (0x114C2, 0x114C3), (0x115AF, 0x115AF), (0x115B2, 0x115B5), (0x115BC, 0x115BD), (0x115BF, 0x115C0),
  (0x115DC, 0x115DD), (0x11633, 0x1163A), (0x1163D, 0x1163D), (0x1163F, 0x11640), (0x116AB, 0x116AB),
  (0x116AD, 0x116AD), (0x116B0, 0x116B7), (0x1171D, 0x1171D), (0x1171F, 0x1171F), (0x11722, 0x11725),
  (0x11727, 0x1172B), (0x1182F, 0x11837), (0x11839, 0x1183A), (0x11930, 0x11930), (0x1193B, 0x1193F),
  (0x11941, 0x11941), (0x11943, 0x11943), (0x119D4, 0x119D7), (0x119DA, 0x119DB), (0x119E0, 0x119E0),
  (0x11A01, 0x11A0A), (0x11A33, 0x11A38), (0x11A3B, 0x11A3E), (0x11A47, 0x11A47), (0x11A51, 0x11A56),
  (0x11A59, 0x11A5B), (0x11A84, 0x11A96), (0x11A98, 0x11A99), (0x11B60, 0x11B60), (0x11B62, 0x11B64),
  (0x11B66, 0x11B66), (0x11C30, 0x11C36), (0x11C38, 0x11C3D), (0x11C3F, 0x11C3F), (0x11C92, 0x11CA7),
  (0x11CAA, 0x11CB0), (0x11CB2, 0x11CB3), (0x11CB5, 0x11CB6), (0x11D31, 0x11D36), (0x11D3A, 0x11D3A),
  (0x11D3C, 0x11D3D), (0x11D3F, 0x11D47), (0x11D90, 0x11D91), (0x11D95, 0x11D95), (0x11D97, 0x11D97),
  (0x11DF0, 0x11DF0), (0x11EF3, 0x11EF4), (0x11F00, 0x11F02), (0x11F36, 0x11F3A), (0x11F40, 0x11F42),
  (0x11F5A, 0x11F5A), (0x13440, 0x13440), (0x13447, 0x13455), (0x1611E, 0x16129), (0x1612D, 0x1612F),
  (0x16AF0, 0x16AF4), (0x16B30, 0x16B36), (0x16F4F, 0x16F4F), (0x16F8F, 0x16F92), (0x16FE4, 0x16FE4),
  (0x16FF0, 0x16FF1), (0x1BC9D, 0x1BC9E), (0x1BCA0, 0x1BCA3), (0x1CF00, 0x1CF2D), (0x1CF30, 0x1CF46),
  (0x1D127, 0x1D128), (0x1D165, 0x1D169), (0x1D16D, 0x1D182), (0x1D185, 0x1D18B), (0x1D1AA, 0x1D1AD),
  (0x1D242, 0x1D244), (0x1D250, 0x1D252), (0x1D25B, 0x1D25C), (0x1D25F, 0x1D25F), (0x1D280, 0x1D281),
  (0x1DA00, 0x1DA36), (0x1DA3B, 0x1DA6C), (0x1DA75, 0x1DA75), (0x1DA84, 0x1DA84), (0x1DA9B, 0x1DA9F),
  (0x1DAA1, 0x1DAAF), (0x1E000, 0x1E006), (0x1E008, 0x1E018), (0x1E01B, 0x1E021), (0x1E023, 0x1E024),
  (0x1E026, 0x1E02A), (0x1E08F, 0x1E08F), (0x1E130, 0x1E136), (0x1E2AE, 0x1E2AE), (0x1E2EC, 0x1E2EF),
  (0x1E4EC, 0x1E4EF), (0x1E5EE, 0x1E5EF), (0x1E6E3, 0x1E6E3), (0x1E6E6, 0x1E6E6), (0x1E6EE, 0x1E6EF),
  (0x1E6F5, 0x1E6F5), (0x1E8D0, 0x1E8D6), (0x1E944, 0x1E94A), (0xE0000, 0xE0FFF)]

private def wideWidth : Array (Nat × Nat) := #[
  (0x1100, 0x115F), (0x17A4, 0x17A4), (0x17D8, 0x17D8), (0x231A, 0x231B), (0x2329, 0x232A),
  (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3), (0x25FD, 0x25FE), (0x2614, 0x2615),
  (0x2630, 0x2637), (0x2648, 0x2653), (0x267F, 0x267F), (0x268A, 0x268F), (0x2693, 0x2693),
  (0x26A1, 0x26A1), (0x26AA, 0x26AB), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26CE, 0x26CE),
  (0x26D4, 0x26D4), (0x26EA, 0x26EA), (0x26F2, 0x26F3), (0x26F5, 0x26F5), (0x26FA, 0x26FA),
  (0x26FD, 0x26FD), (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C),
  (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27B0, 0x27B0),
  (0x27BF, 0x27BF), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x2E80, 0x2E99),
  (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x2FF0, 0x3029), (0x3030, 0x303E), (0x3041, 0x3096),
  (0x309B, 0x30FF), (0x3105, 0x312F), (0x3131, 0x3163), (0x3165, 0x318E), (0x3190, 0x31E5),
  (0x31EF, 0x321E), (0x3220, 0x3247), (0x3250, 0xA48C), (0xA490, 0xA4C6), (0xA960, 0xA97C),
  (0xAC00, 0xD7A3), (0xF900, 0xFAFF), (0xFE10, 0xFE19), (0xFE30, 0xFE52), (0xFE54, 0xFE66),
  (0xFE68, 0xFE6B), (0xFF01, 0xFF60), (0xFFE0, 0xFFE6), (0x16FE0, 0x16FE3), (0x16FF2, 0x16FF6),
  (0x17000, 0x18CDA), (0x18CFF, 0x18D20), (0x18D80, 0x18DF2), (0x18E00, 0x19191), (0x191A0, 0x191D2),
  (0x1AFF0, 0x1AFF3), (0x1AFF5, 0x1AFFB), (0x1AFFD, 0x1AFFE), (0x1B000, 0x1B128), (0x1B132, 0x1B132),
  (0x1B150, 0x1B152), (0x1B155, 0x1B155), (0x1B164, 0x1B168), (0x1B170, 0x1B2FB), (0x1D300, 0x1D356),
  (0x1D360, 0x1D376), (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A),
  (0x1F1AE, 0x1F1AE), (0x1F200, 0x1F202), (0x1F210, 0x1F23B), (0x1F240, 0x1F248), (0x1F250, 0x1F251),
  (0x1F260, 0x1F265), (0x1F300, 0x1F320), (0x1F32D, 0x1F335), (0x1F337, 0x1F37C), (0x1F37E, 0x1F393),
  (0x1F3A0, 0x1F3CA), (0x1F3CF, 0x1F3D3), (0x1F3E0, 0x1F3F0), (0x1F3F4, 0x1F3F4), (0x1F3F8, 0x1F43E),
  (0x1F440, 0x1F440), (0x1F442, 0x1F4FC), (0x1F4FF, 0x1F53D), (0x1F54B, 0x1F54E), (0x1F550, 0x1F567),
  (0x1F57A, 0x1F57A), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A4), (0x1F5FB, 0x1F64F), (0x1F680, 0x1F6C5),
  (0x1F6CC, 0x1F6CC), (0x1F6D0, 0x1F6D2), (0x1F6D5, 0x1F6D9), (0x1F6DC, 0x1F6DF), (0x1F6EB, 0x1F6EC),
  (0x1F6F4, 0x1F6FC), (0x1F7DA, 0x1F7DA), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F90C, 0x1F93A),
  (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FAC6), (0x1FAC8, 0x1FAC8),
  (0x1FACC, 0x1FADD), (0x1FADF, 0x1FAEB), (0x1FAEF, 0x1FAFA), (0x20000, 0x2FFFD), (0x30000, 0x3FFFD)]

private def variationFE01 : Array (Nat × Nat) := #[
  (0x2018, 0x2019), (0x201C, 0x201D)]

private def variationFE0E : Array (Nat × Nat) := #[
  (0x231A, 0x231B), (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3), (0x25FD, 0x25FE),
  (0x2614, 0x2615), (0x2648, 0x2653), (0x267F, 0x267F), (0x2693, 0x2693), (0x26A1, 0x26A1),
  (0x26AA, 0x26AB), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26CE, 0x26CE), (0x26D4, 0x26D4),
  (0x26EA, 0x26EA), (0x26F2, 0x26F3), (0x26F5, 0x26F5), (0x26FA, 0x26FA), (0x26FD, 0x26FD),
  (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C), (0x274E, 0x274E),
  (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27B0, 0x27B0), (0x27BF, 0x27BF),
  (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x1F004, 0x1F004), (0x1F30D, 0x1F30F),
  (0x1F315, 0x1F315), (0x1F31C, 0x1F31C), (0x1F378, 0x1F378), (0x1F393, 0x1F393), (0x1F3A7, 0x1F3A7),
  (0x1F3AC, 0x1F3AE), (0x1F3C2, 0x1F3C2), (0x1F3C4, 0x1F3C4), (0x1F3C6, 0x1F3C6), (0x1F3CA, 0x1F3CA),
  (0x1F3E0, 0x1F3E0), (0x1F3ED, 0x1F3ED), (0x1F408, 0x1F408), (0x1F415, 0x1F415), (0x1F41F, 0x1F41F),
  (0x1F426, 0x1F426), (0x1F442, 0x1F442), (0x1F446, 0x1F449), (0x1F44D, 0x1F44E), (0x1F453, 0x1F453),
  (0x1F46A, 0x1F46A), (0x1F47D, 0x1F47D), (0x1F4A3, 0x1F4A3), (0x1F4B0, 0x1F4B0), (0x1F4B3, 0x1F4B3),
  (0x1F4BB, 0x1F4BB), (0x1F4BF, 0x1F4BF), (0x1F4CB, 0x1F4CB), (0x1F4DA, 0x1F4DA), (0x1F4DF, 0x1F4DF),
  (0x1F4E4, 0x1F4E6), (0x1F4EA, 0x1F4ED), (0x1F4F7, 0x1F4F7), (0x1F4F9, 0x1F4FB), (0x1F508, 0x1F508),
  (0x1F50D, 0x1F50D), (0x1F512, 0x1F513), (0x1F550, 0x1F567), (0x1F610, 0x1F610), (0x1F687, 0x1F687),
  (0x1F68D, 0x1F68D), (0x1F691, 0x1F691), (0x1F694, 0x1F694), (0x1F698, 0x1F698), (0x1F6AD, 0x1F6AD),
  (0x1F6B2, 0x1F6B2), (0x1F6B9, 0x1F6BA), (0x1F6BC, 0x1F6BC)]

private def variationFE0F : Array (Nat × Nat) := #[
  (0x23, 0x23), (0x2A, 0x2A), (0x30, 0x39), (0xA9, 0xA9), (0xAE, 0xAE),
  (0x203C, 0x203C), (0x2049, 0x2049), (0x2122, 0x2122), (0x2139, 0x2139), (0x2194, 0x2199),
  (0x21A9, 0x21AA), (0x2328, 0x2328), (0x23CF, 0x23CF), (0x23ED, 0x23EF), (0x23F1, 0x23F2),
  (0x23F8, 0x23FA), (0x24C2, 0x24C2), (0x25AA, 0x25AB), (0x25B6, 0x25B6), (0x25C0, 0x25C0),
  (0x25FB, 0x25FC), (0x2600, 0x2604), (0x260E, 0x260E), (0x2611, 0x2611), (0x2618, 0x2618),
  (0x261D, 0x261D), (0x2620, 0x2620), (0x2622, 0x2623), (0x2626, 0x2626), (0x262A, 0x262A),
  (0x262E, 0x262F), (0x2638, 0x263A), (0x2640, 0x2640), (0x2642, 0x2642), (0x265F, 0x2660),
  (0x2663, 0x2663), (0x2665, 0x2666), (0x2668, 0x2668), (0x267B, 0x267B), (0x267E, 0x267E),
  (0x2692, 0x2692), (0x2694, 0x2697), (0x2699, 0x2699), (0x269B, 0x269C), (0x26A0, 0x26A0),
  (0x26A7, 0x26A7), (0x26B0, 0x26B1), (0x26C8, 0x26C8), (0x26CF, 0x26CF), (0x26D1, 0x26D1),
  (0x26D3, 0x26D3), (0x26E9, 0x26E9), (0x26F0, 0x26F1), (0x26F4, 0x26F4), (0x26F7, 0x26F9),
  (0x2702, 0x2702), (0x2708, 0x2709), (0x270C, 0x270D), (0x270F, 0x270F), (0x2712, 0x2712),
  (0x2714, 0x2714), (0x2716, 0x2716), (0x271D, 0x271D), (0x2721, 0x2721), (0x2733, 0x2734),
  (0x2744, 0x2744), (0x2747, 0x2747), (0x2763, 0x2764), (0x27A1, 0x27A1), (0x2934, 0x2935),
  (0x2B05, 0x2B07), (0x1F170, 0x1F171), (0x1F17E, 0x1F17F), (0x1F321, 0x1F321), (0x1F324, 0x1F32C),
  (0x1F336, 0x1F336), (0x1F37D, 0x1F37D), (0x1F396, 0x1F397), (0x1F399, 0x1F39B), (0x1F39E, 0x1F39F),
  (0x1F3CB, 0x1F3CE), (0x1F3D4, 0x1F3DF), (0x1F3F3, 0x1F3F3), (0x1F3F5, 0x1F3F5), (0x1F3F7, 0x1F3F7),
  (0x1F43F, 0x1F43F), (0x1F441, 0x1F441), (0x1F4FD, 0x1F4FD), (0x1F549, 0x1F54A), (0x1F56F, 0x1F570),
  (0x1F573, 0x1F579), (0x1F587, 0x1F587), (0x1F58A, 0x1F58D), (0x1F590, 0x1F590), (0x1F5A5, 0x1F5A5),
  (0x1F5A8, 0x1F5A8), (0x1F5B1, 0x1F5B2), (0x1F5BC, 0x1F5BC), (0x1F5C2, 0x1F5C4), (0x1F5D1, 0x1F5D3),
  (0x1F5DC, 0x1F5DE), (0x1F5E1, 0x1F5E1), (0x1F5E3, 0x1F5E3), (0x1F5E8, 0x1F5E8), (0x1F5EF, 0x1F5EF),
  (0x1F5F3, 0x1F5F3), (0x1F5FA, 0x1F5FA), (0x1F6CB, 0x1F6CB), (0x1F6CD, 0x1F6CF), (0x1F6E0, 0x1F6E5),
  (0x1F6E9, 0x1F6E9), (0x1F6F0, 0x1F6F0), (0x1F6F3, 0x1F6F3)]

private def inRanges (ranges : Array (Nat × Nat)) (value : Nat) : Bool :=
  ranges.any fun (low, high) => low ≤ value && value ≤ high

def scalarWidth (glyph : Char) : Nat :=
  let code := glyph.toNat
  if code < 128 then 1
  else if inRanges zeroWidth code then 0
  else if inRanges wideWidth code then 2
  else 1

private def presentationWide (base variation : Char) : Bool :=
  let wide := scalarWidth base == 2
  let changes := match variation.toNat with
    | 0xFE01 => inRanges variationFE01 base.toNat
    | 0xFE0E => inRanges variationFE0E base.toNat
    | 0xFE0F => inRanges variationFE0F base.toNat
    | _ => false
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
      let wide := if glyph.toNat == 0xFE0F then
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
      else if code ≤ 159 || code == 0xFFFD then reset
      else printGlyph reset (Char.ofNat code)
  | .escape intermediate =>
    if abort then reset
    else if byte == 27 then { state with parser := .escape false }
    else if byte == 127 then state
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
