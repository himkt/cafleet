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
  | 3 => { state with scrolled := 0 }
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

-- Unicode 17.0.0 scalar widths and presentation sequences, in inclusive ranges.
private def zeroWidth : Array (Nat × Nat) := #[
  (0xad, 0xad), (0x300, 0x36f), (0x483, 0x489), (0x591, 0x5bd),
  (0x5bf, 0x5bf), (0x5c1, 0x5c2), (0x5c4, 0x5c5), (0x5c7, 0x5c7),
  (0x605, 0x605), (0x610, 0x61a), (0x61c, 0x61c), (0x64b, 0x65f),
  (0x670, 0x670), (0x6d6, 0x6dc), (0x6df, 0x6e4), (0x6e7, 0x6e8),
  (0x6ea, 0x6ed), (0x70f, 0x70f), (0x711, 0x711), (0x730, 0x74a),
  (0x7a6, 0x7b0), (0x7eb, 0x7f3), (0x7fd, 0x7fd), (0x816, 0x819),
  (0x81b, 0x823), (0x825, 0x827), (0x829, 0x82d), (0x859, 0x85b),
  (0x890, 0x891), (0x897, 0x89f), (0x8ca, 0x902), (0x93a, 0x93a),
  (0x93c, 0x93c), (0x941, 0x948), (0x94d, 0x94d), (0x951, 0x957),
  (0x962, 0x963), (0x981, 0x981), (0x9bc, 0x9bc), (0x9be, 0x9be),
  (0x9c1, 0x9c4), (0x9cd, 0x9cd), (0x9d7, 0x9d7), (0x9e2, 0x9e3),
  (0x9fe, 0x9fe), (0xa01, 0xa02), (0xa3c, 0xa3c), (0xa41, 0xa42),
  (0xa47, 0xa48), (0xa4b, 0xa4d), (0xa51, 0xa51), (0xa70, 0xa71),
  (0xa75, 0xa75), (0xa81, 0xa82), (0xabc, 0xabc), (0xac1, 0xac5),
  (0xac7, 0xac8), (0xacd, 0xacd), (0xae2, 0xae3), (0xafa, 0xaff),
  (0xb01, 0xb01), (0xb3c, 0xb3c), (0xb3e, 0xb3f), (0xb41, 0xb44),
  (0xb4d, 0xb4d), (0xb55, 0xb57), (0xb62, 0xb63), (0xb82, 0xb82),
  (0xbbe, 0xbbe), (0xbc0, 0xbc0), (0xbcd, 0xbcd), (0xbd7, 0xbd7),
  (0xc00, 0xc00), (0xc04, 0xc04), (0xc3c, 0xc3c), (0xc3e, 0xc40),
  (0xc46, 0xc48), (0xc4a, 0xc4d), (0xc55, 0xc56), (0xc62, 0xc63),
  (0xc81, 0xc81), (0xcbc, 0xcbc), (0xcbf, 0xcc0), (0xcc2, 0xcc2),
  (0xcc6, 0xcc8), (0xcca, 0xccd), (0xcd5, 0xcd6), (0xce2, 0xce3),
  (0xd00, 0xd01), (0xd3b, 0xd3c), (0xd3e, 0xd3e), (0xd41, 0xd44),
  (0xd4d, 0xd4e), (0xd57, 0xd57), (0xd62, 0xd63), (0xd81, 0xd81),
  (0xdca, 0xdca), (0xdcf, 0xdcf), (0xdd2, 0xdd4), (0xdd6, 0xdd6),
  (0xddf, 0xddf), (0xe31, 0xe31), (0xe34, 0xe3a), (0xe47, 0xe4e),
  (0xeb1, 0xeb1), (0xeb4, 0xebc), (0xec8, 0xece), (0xf18, 0xf19),
  (0xf35, 0xf35), (0xf37, 0xf37), (0xf39, 0xf39), (0xf71, 0xf7e),
  (0xf80, 0xf84), (0xf86, 0xf87), (0xf8d, 0xf97), (0xf99, 0xfbc),
  (0xfc6, 0xfc6), (0x102d, 0x1030), (0x1032, 0x1037), (0x1039, 0x103a),
  (0x103d, 0x103e), (0x1058, 0x1059), (0x105e, 0x1060), (0x1071, 0x1074),
  (0x1082, 0x1082), (0x1085, 0x1086), (0x108d, 0x108d), (0x109d, 0x109d),
  (0x1160, 0x11ff), (0x135d, 0x135f), (0x1712, 0x1715), (0x1732, 0x1734),
  (0x1752, 0x1753), (0x1772, 0x1773), (0x17b4, 0x17b5), (0x17b7, 0x17bd),
  (0x17c6, 0x17c6), (0x17c9, 0x17d3), (0x17dd, 0x17dd), (0x180b, 0x180f),
  (0x1885, 0x1886), (0x18a9, 0x18a9), (0x1920, 0x1922), (0x1927, 0x1928),
  (0x1932, 0x1932), (0x1939, 0x193b), (0x1a17, 0x1a18), (0x1a1b, 0x1a1b),
  (0x1a56, 0x1a56), (0x1a58, 0x1a5e), (0x1a60, 0x1a60), (0x1a62, 0x1a62),
  (0x1a65, 0x1a6c), (0x1a73, 0x1a7c), (0x1a7f, 0x1a7f), (0x1ab0, 0x1add),
  (0x1ae0, 0x1aeb), (0x1b00, 0x1b03), (0x1b34, 0x1b3d), (0x1b42, 0x1b44),
  (0x1b6b, 0x1b73), (0x1b80, 0x1b81), (0x1ba2, 0x1ba5), (0x1ba8, 0x1bad),
  (0x1be6, 0x1be6), (0x1be8, 0x1be9), (0x1bed, 0x1bed), (0x1bef, 0x1bf3),
  (0x1c2c, 0x1c33), (0x1c36, 0x1c37), (0x1cd0, 0x1cd2), (0x1cd4, 0x1ce0),
  (0x1ce2, 0x1ce8), (0x1ced, 0x1ced), (0x1cf4, 0x1cf4), (0x1cf8, 0x1cf9),
  (0x1dc0, 0x1dff), (0x200b, 0x200f), (0x202a, 0x202e), (0x2060, 0x206f),
  (0x20d0, 0x20f0), (0x2cef, 0x2cf1), (0x2de0, 0x2dff), (0x302a, 0x302f),
  (0x3099, 0x309a), (0x3164, 0x3164), (0xa66f, 0xa672), (0xa674, 0xa67d),
  (0xa69e, 0xa69f), (0xa6f0, 0xa6f1), (0xa802, 0xa802), (0xa806, 0xa806),
  (0xa80b, 0xa80b), (0xa825, 0xa826), (0xa82c, 0xa82c), (0xa8c4, 0xa8c5),
  (0xa8e0, 0xa8f1), (0xa8fa, 0xa8fa), (0xa8ff, 0xa8ff), (0xa926, 0xa92d),
  (0xa947, 0xa951), (0xa953, 0xa953), (0xa980, 0xa982), (0xa9b3, 0xa9b3),
  (0xa9b6, 0xa9b9), (0xa9bc, 0xa9bd), (0xa9c0, 0xa9c0), (0xa9e5, 0xa9e5),
  (0xaa29, 0xaa2e), (0xaa31, 0xaa32), (0xaa35, 0xaa36), (0xaa43, 0xaa43),
  (0xaa4c, 0xaa4c), (0xaa7c, 0xaa7c), (0xaab0, 0xaab0), (0xaab2, 0xaab4),
  (0xaab7, 0xaab8), (0xaabe, 0xaabf), (0xaac1, 0xaac1), (0xaaec, 0xaaed),
  (0xaaf6, 0xaaf6), (0xabe5, 0xabe5), (0xabe8, 0xabe8), (0xabed, 0xabed),
  (0xd7b0, 0xd7c6), (0xd7cb, 0xd7fb), (0xfb1e, 0xfb1e), (0xfe00, 0xfe0f),
  (0xfe20, 0xfe2f), (0xfeff, 0xfeff), (0xff9e, 0xffa0), (0xfff0, 0xfff8),
  (0x101fd, 0x101fd), (0x102e0, 0x102e0), (0x10376, 0x1037a), (0x10a01, 0x10a03),
  (0x10a05, 0x10a06), (0x10a0c, 0x10a0f), (0x10a38, 0x10a3a), (0x10a3f, 0x10a3f),
  (0x10ae5, 0x10ae6), (0x10d24, 0x10d27), (0x10d69, 0x10d6d), (0x10eab, 0x10eac),
  (0x10efa, 0x10eff), (0x10f46, 0x10f50), (0x10f82, 0x10f85), (0x11001, 0x11001),
  (0x11038, 0x11046), (0x11070, 0x11070), (0x11073, 0x11074), (0x1107f, 0x11081),
  (0x110b3, 0x110b6), (0x110b9, 0x110ba), (0x110c2, 0x110c2), (0x11100, 0x11102),
  (0x11127, 0x1112b), (0x1112d, 0x11134), (0x11173, 0x11173), (0x11180, 0x11181),
  (0x111b6, 0x111be), (0x111c0, 0x111c0), (0x111c2, 0x111c3), (0x111c9, 0x111cc),
  (0x111cf, 0x111cf), (0x1122f, 0x11231), (0x11234, 0x11237), (0x1123e, 0x1123e),
  (0x11241, 0x11241), (0x112df, 0x112df), (0x112e3, 0x112ea), (0x11300, 0x11301),
  (0x1133b, 0x1133c), (0x1133e, 0x1133e), (0x11340, 0x11340), (0x1134d, 0x1134d),
  (0x11357, 0x11357), (0x11366, 0x1136c), (0x11370, 0x11374), (0x113b8, 0x113b8),
  (0x113bb, 0x113c0), (0x113c2, 0x113c2), (0x113c5, 0x113c5), (0x113c7, 0x113c9),
  (0x113ce, 0x113d2), (0x113e1, 0x113e2), (0x11438, 0x1143f), (0x11442, 0x11444),
  (0x11446, 0x11446), (0x1145e, 0x1145e), (0x114b0, 0x114b0), (0x114b3, 0x114b8),
  (0x114ba, 0x114ba), (0x114bd, 0x114bd), (0x114bf, 0x114c0), (0x114c2, 0x114c3),
  (0x115af, 0x115af), (0x115b2, 0x115b5), (0x115bc, 0x115bd), (0x115bf, 0x115c0),
  (0x115dc, 0x115dd), (0x11633, 0x1163a), (0x1163d, 0x1163d), (0x1163f, 0x11640),
  (0x116ab, 0x116ab), (0x116ad, 0x116ad), (0x116b0, 0x116b7), (0x1171d, 0x1171d),
  (0x1171f, 0x1171f), (0x11722, 0x11725), (0x11727, 0x1172b), (0x1182f, 0x11837),
  (0x11839, 0x1183a), (0x11930, 0x11930), (0x1193b, 0x1193f), (0x11941, 0x11941),
  (0x11943, 0x11943), (0x119d4, 0x119d7), (0x119da, 0x119db), (0x119e0, 0x119e0),
  (0x11a01, 0x11a0a), (0x11a33, 0x11a38), (0x11a3b, 0x11a3e), (0x11a47, 0x11a47),
  (0x11a51, 0x11a56), (0x11a59, 0x11a5b), (0x11a84, 0x11a96), (0x11a98, 0x11a99),
  (0x11b60, 0x11b60), (0x11b62, 0x11b64), (0x11b66, 0x11b66), (0x11c30, 0x11c36),
  (0x11c38, 0x11c3d), (0x11c3f, 0x11c3f), (0x11c92, 0x11ca7), (0x11caa, 0x11cb0),
  (0x11cb2, 0x11cb3), (0x11cb5, 0x11cb6), (0x11d31, 0x11d36), (0x11d3a, 0x11d3a),
  (0x11d3c, 0x11d3d), (0x11d3f, 0x11d47), (0x11d90, 0x11d91), (0x11d95, 0x11d95),
  (0x11d97, 0x11d97), (0x11ef3, 0x11ef4), (0x11f00, 0x11f02), (0x11f36, 0x11f3a),
  (0x11f40, 0x11f42), (0x11f5a, 0x11f5a), (0x13440, 0x13440), (0x13447, 0x13455),
  (0x1611e, 0x16129), (0x1612d, 0x1612f), (0x16af0, 0x16af4), (0x16b30, 0x16b36),
  (0x16f4f, 0x16f4f), (0x16f8f, 0x16f92), (0x16fe4, 0x16fe4), (0x16ff0, 0x16ff1),
  (0x1bc9d, 0x1bc9e), (0x1bca0, 0x1bca3), (0x1cf00, 0x1cf2d), (0x1cf30, 0x1cf46),
  (0x1d165, 0x1d169), (0x1d16d, 0x1d182), (0x1d185, 0x1d18b), (0x1d1aa, 0x1d1ad),
  (0x1d242, 0x1d244), (0x1da00, 0x1da36), (0x1da3b, 0x1da6c), (0x1da75, 0x1da75),
  (0x1da84, 0x1da84), (0x1da9b, 0x1da9f), (0x1daa1, 0x1daaf), (0x1e000, 0x1e006),
  (0x1e008, 0x1e018), (0x1e01b, 0x1e021), (0x1e023, 0x1e024), (0x1e026, 0x1e02a),
  (0x1e08f, 0x1e08f), (0x1e130, 0x1e136), (0x1e2ae, 0x1e2ae), (0x1e2ec, 0x1e2ef),
  (0x1e4ec, 0x1e4ef), (0x1e5ee, 0x1e5ef), (0x1e6e3, 0x1e6e3), (0x1e6e6, 0x1e6e6),
  (0x1e6ee, 0x1e6ef), (0x1e6f5, 0x1e6f5), (0x1e8d0, 0x1e8d6), (0x1e944, 0x1e94a),
  (0xe0000, 0xe0fff),
]

private def wideWidth : Array (Nat × Nat) := #[
  (0x1100, 0x115f), (0x17a4, 0x17a4), (0x231a, 0x231b), (0x2329, 0x232a),
  (0x23e9, 0x23ec), (0x23f0, 0x23f0), (0x23f3, 0x23f3), (0x25fd, 0x25fe),
  (0x2614, 0x2615), (0x2630, 0x2637), (0x2648, 0x2653), (0x267f, 0x267f),
  (0x268a, 0x268f), (0x2693, 0x2693), (0x26a1, 0x26a1), (0x26aa, 0x26ab),
  (0x26bd, 0x26be), (0x26c4, 0x26c5), (0x26ce, 0x26ce), (0x26d4, 0x26d4),
  (0x26ea, 0x26ea), (0x26f2, 0x26f3), (0x26f5, 0x26f5), (0x26fa, 0x26fa),
  (0x26fd, 0x26fd), (0x2705, 0x2705), (0x270a, 0x270b), (0x2728, 0x2728),
  (0x274c, 0x274c), (0x274e, 0x274e), (0x2753, 0x2755), (0x2757, 0x2757),
  (0x2795, 0x2797), (0x27b0, 0x27b0), (0x27bf, 0x27bf), (0x2b1b, 0x2b1c),
  (0x2b50, 0x2b50), (0x2b55, 0x2b55), (0x2e80, 0x2e99), (0x2e9b, 0x2ef3),
  (0x2f00, 0x2fd5), (0x2ff0, 0x3029), (0x3030, 0x303e), (0x3041, 0x3096),
  (0x309b, 0x30ff), (0x3105, 0x312f), (0x3131, 0x3163), (0x3165, 0x318e),
  (0x3190, 0x31e5), (0x31ef, 0x321e), (0x3220, 0x3247), (0x3250, 0xa48c),
  (0xa490, 0xa4c6), (0xa960, 0xa97c), (0xac00, 0xd7a3), (0xf900, 0xfaff),
  (0xfe10, 0xfe19), (0xfe30, 0xfe52), (0xfe54, 0xfe66), (0xfe68, 0xfe6b),
  (0xff01, 0xff60), (0xffe0, 0xffe6), (0x16fe0, 0x16fe3), (0x16ff2, 0x16ff6),
  (0x17000, 0x18cd5), (0x18cff, 0x18d1e), (0x18d80, 0x18df2), (0x1aff0, 0x1aff3),
  (0x1aff5, 0x1affb), (0x1affd, 0x1affe), (0x1b000, 0x1b122), (0x1b132, 0x1b132),
  (0x1b150, 0x1b152), (0x1b155, 0x1b155), (0x1b164, 0x1b167), (0x1b170, 0x1b2fb),
  (0x1d300, 0x1d356), (0x1d360, 0x1d376), (0x1f004, 0x1f004), (0x1f0cf, 0x1f0cf),
  (0x1f18e, 0x1f18e), (0x1f191, 0x1f19a), (0x1f200, 0x1f202), (0x1f210, 0x1f23b),
  (0x1f240, 0x1f248), (0x1f250, 0x1f251), (0x1f260, 0x1f265), (0x1f300, 0x1f320),
  (0x1f32d, 0x1f335), (0x1f337, 0x1f37c), (0x1f37e, 0x1f393), (0x1f3a0, 0x1f3ca),
  (0x1f3cf, 0x1f3d3), (0x1f3e0, 0x1f3f0), (0x1f3f4, 0x1f3f4), (0x1f3f8, 0x1f43e),
  (0x1f440, 0x1f440), (0x1f442, 0x1f4fc), (0x1f4ff, 0x1f53d), (0x1f54b, 0x1f54e),
  (0x1f550, 0x1f567), (0x1f57a, 0x1f57a), (0x1f595, 0x1f596), (0x1f5a4, 0x1f5a4),
  (0x1f5fb, 0x1f64f), (0x1f680, 0x1f6c5), (0x1f6cc, 0x1f6cc), (0x1f6d0, 0x1f6d2),
  (0x1f6d5, 0x1f6d8), (0x1f6dc, 0x1f6df), (0x1f6eb, 0x1f6ec), (0x1f6f4, 0x1f6fc),
  (0x1f7e0, 0x1f7eb), (0x1f7f0, 0x1f7f0), (0x1f90c, 0x1f93a), (0x1f93c, 0x1f945),
  (0x1f947, 0x1f9ff), (0x1fa70, 0x1fa7c), (0x1fa80, 0x1fa8a), (0x1fa8e, 0x1fac6),
  (0x1fac8, 0x1fac8), (0x1facd, 0x1fadc), (0x1fadf, 0x1faea), (0x1faef, 0x1faf8),
  (0x20000, 0x2fffd), (0x30000, 0x3fffd),
]

private def quotePresentation : Array (Nat × Nat) := #[
  (0x2018, 0x2019), (0x201c, 0x201d),
]

private def textPresentation : Array (Nat × Nat) := #[
  (0x231a, 0x231b), (0x23e9, 0x23ec), (0x23f0, 0x23f0), (0x23f3, 0x23f3),
  (0x25fd, 0x25fe), (0x2614, 0x2615), (0x2648, 0x2653), (0x267f, 0x267f),
  (0x2693, 0x2693), (0x26a1, 0x26a1), (0x26aa, 0x26ab), (0x26bd, 0x26be),
  (0x26c4, 0x26c5), (0x26ce, 0x26ce), (0x26d4, 0x26d4), (0x26ea, 0x26ea),
  (0x26f2, 0x26f3), (0x26f5, 0x26f5), (0x26fa, 0x26fa), (0x26fd, 0x26fd),
  (0x2705, 0x2705), (0x270a, 0x270b), (0x2728, 0x2728), (0x274c, 0x274c),
  (0x274e, 0x274e), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797),
  (0x27b0, 0x27b0), (0x27bf, 0x27bf), (0x2b1b, 0x2b1c), (0x2b50, 0x2b50),
  (0x2b55, 0x2b55), (0x1f004, 0x1f004), (0x1f30d, 0x1f30f), (0x1f315, 0x1f315),
  (0x1f31c, 0x1f31c), (0x1f378, 0x1f378), (0x1f393, 0x1f393), (0x1f3a7, 0x1f3a7),
  (0x1f3ac, 0x1f3ae), (0x1f3c2, 0x1f3c2), (0x1f3c4, 0x1f3c4), (0x1f3c6, 0x1f3c6),
  (0x1f3ca, 0x1f3ca), (0x1f3e0, 0x1f3e0), (0x1f3ed, 0x1f3ed), (0x1f408, 0x1f408),
  (0x1f415, 0x1f415), (0x1f41f, 0x1f41f), (0x1f426, 0x1f426), (0x1f442, 0x1f442),
  (0x1f446, 0x1f449), (0x1f44d, 0x1f44e), (0x1f453, 0x1f453), (0x1f46a, 0x1f46a),
  (0x1f47d, 0x1f47d), (0x1f4a3, 0x1f4a3), (0x1f4b0, 0x1f4b0), (0x1f4b3, 0x1f4b3),
  (0x1f4bb, 0x1f4bb), (0x1f4bf, 0x1f4bf), (0x1f4cb, 0x1f4cb), (0x1f4da, 0x1f4da),
  (0x1f4df, 0x1f4df), (0x1f4e4, 0x1f4e6), (0x1f4ea, 0x1f4ed), (0x1f4f7, 0x1f4f7),
  (0x1f4f9, 0x1f4fb), (0x1f508, 0x1f508), (0x1f50d, 0x1f50d), (0x1f512, 0x1f513),
  (0x1f550, 0x1f567), (0x1f610, 0x1f610), (0x1f687, 0x1f687), (0x1f68d, 0x1f68d),
  (0x1f691, 0x1f691), (0x1f694, 0x1f694), (0x1f698, 0x1f698), (0x1f6ad, 0x1f6ad),
  (0x1f6b2, 0x1f6b2), (0x1f6b9, 0x1f6ba), (0x1f6bc, 0x1f6bc),
]

private def emojiPresentation : Array (Nat × Nat) := #[
  (0x23, 0x23), (0x2a, 0x2a), (0x30, 0x39), (0xa9, 0xa9),
  (0xae, 0xae), (0x203c, 0x203c), (0x2049, 0x2049), (0x2122, 0x2122),
  (0x2139, 0x2139), (0x2194, 0x2199), (0x21a9, 0x21aa), (0x2328, 0x2328),
  (0x23cf, 0x23cf), (0x23ed, 0x23ef), (0x23f1, 0x23f2), (0x23f8, 0x23fa),
  (0x24c2, 0x24c2), (0x25aa, 0x25ab), (0x25b6, 0x25b6), (0x25c0, 0x25c0),
  (0x25fb, 0x25fc), (0x2600, 0x2604), (0x260e, 0x260e), (0x2611, 0x2611),
  (0x2618, 0x2618), (0x261d, 0x261d), (0x2620, 0x2620), (0x2622, 0x2623),
  (0x2626, 0x2626), (0x262a, 0x262a), (0x262e, 0x262f), (0x2638, 0x263a),
  (0x2640, 0x2640), (0x2642, 0x2642), (0x265f, 0x2660), (0x2663, 0x2663),
  (0x2665, 0x2666), (0x2668, 0x2668), (0x267b, 0x267b), (0x267e, 0x267e),
  (0x2692, 0x2692), (0x2694, 0x2697), (0x2699, 0x2699), (0x269b, 0x269c),
  (0x26a0, 0x26a0), (0x26a7, 0x26a7), (0x26b0, 0x26b1), (0x26c8, 0x26c8),
  (0x26cf, 0x26cf), (0x26d1, 0x26d1), (0x26d3, 0x26d3), (0x26e9, 0x26e9),
  (0x26f0, 0x26f1), (0x26f4, 0x26f4), (0x26f7, 0x26f9), (0x2702, 0x2702),
  (0x2708, 0x2709), (0x270c, 0x270d), (0x270f, 0x270f), (0x2712, 0x2712),
  (0x2714, 0x2714), (0x2716, 0x2716), (0x271d, 0x271d), (0x2721, 0x2721),
  (0x2733, 0x2734), (0x2744, 0x2744), (0x2747, 0x2747), (0x2763, 0x2764),
  (0x27a1, 0x27a1), (0x2934, 0x2935), (0x2b05, 0x2b07), (0x1f170, 0x1f171),
  (0x1f17e, 0x1f17f), (0x1f321, 0x1f321), (0x1f324, 0x1f32c), (0x1f336, 0x1f336),
  (0x1f37d, 0x1f37d), (0x1f396, 0x1f397), (0x1f399, 0x1f39b), (0x1f39e, 0x1f39f),
  (0x1f3cb, 0x1f3ce), (0x1f3d4, 0x1f3df), (0x1f3f3, 0x1f3f3), (0x1f3f5, 0x1f3f5),
  (0x1f3f7, 0x1f3f7), (0x1f43f, 0x1f43f), (0x1f441, 0x1f441), (0x1f4fd, 0x1f4fd),
  (0x1f549, 0x1f54a), (0x1f56f, 0x1f570), (0x1f573, 0x1f579), (0x1f587, 0x1f587),
  (0x1f58a, 0x1f58d), (0x1f590, 0x1f590), (0x1f5a5, 0x1f5a5), (0x1f5a8, 0x1f5a8),
  (0x1f5b1, 0x1f5b2), (0x1f5bc, 0x1f5bc), (0x1f5c2, 0x1f5c4), (0x1f5d1, 0x1f5d3),
  (0x1f5dc, 0x1f5de), (0x1f5e1, 0x1f5e1), (0x1f5e3, 0x1f5e3), (0x1f5e8, 0x1f5e8),
  (0x1f5ef, 0x1f5ef), (0x1f5f3, 0x1f5f3), (0x1f5fa, 0x1f5fa), (0x1f6cb, 0x1f6cb),
  (0x1f6cd, 0x1f6cf), (0x1f6e0, 0x1f6e5), (0x1f6e9, 0x1f6e9), (0x1f6f0, 0x1f6f0),
  (0x1f6f3, 0x1f6f3),
]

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
  let code := base.toNat
  match variation.toNat with
  | 0xfe01 => wide || inRanges quotePresentation code
  | 0xfe0e => wide && !inRanges textPresentation code
  | 0xfe0f => wide || inRanges emojiPresentation code
  | _ => wide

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
      let wide := if glyph.toNat == 0xfe0f then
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
      else if code ≤ 159 || code == 0xfffd then reset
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
