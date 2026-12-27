import Spec.Detector
import Spec.Runner.Timing

namespace Runner.Editor

open Detector (Backend Screen)

inductive Occupancy where
  | empty | suggestion | draft | unproven
  deriving BEq, Repr

structure Inspection where
  private mk ::
  backend : Backend
  role : Runner.Role
  frame : Terminal.Snapshot
  screen : Screen
  editor : Option Detector.Editor
  blocked : Bool
  queued : Bool
  occupancy : Occupancy
  structuralBare : Bool

private def detectorRole : Runner.Role → Detector.Role
  | .member => .member
  | .director => .director

private def operation : Input.Kind → Detector.Operation
  | .prompt => .prompt
  | .exec => .exec

def renderLiteral (backend : Backend) (role : Runner.Role) (kind : Input.Kind) (body : String) :
    String :=
  (Detector.submissionPlan backend (detectorRole role) (operation kind)).operationPrefix ++ body

private def complete (editor : Detector.Editor) : Bool :=
  !editor.clipped && !editor.scrolled

def inspect (backend : Backend) (role : Runner.Role) (snapshot : Terminal.Snapshot)
    (painted : Nat := snapshot.cols) : Inspection :=
  let screen := Screen.fromSnapshot snapshot painted (some snapshot.cursor) (some snapshot.alternateScreen)
  let blocked := painted == 0 || painted > snapshot.cols ||
    !(Detector.interactionMatches backend screen).isEmpty || Detector.nativeMenu backend screen
  let editor := Detector.inspectEditor backend screen
  let queued := backend == .codex && editor.any (Detector.codexQueued screen)
  let (occupancy, structuralBare) := match editor with
    | none => (.unproven, false)
    | some candidate =>
      let atPrompt := snapshot.cursor == (candidate.top, 2)
      let bare := Detector.bareEditor backend screen candidate
      let distinctSpaces := Detector.distinctTrailingSpaces backend screen candidate
      let blankChat := !blocked && complete candidate && candidate.modePrefix.isNone && atPrompt &&
        !distinctSpaces
      let bareClear := blankChat && bare &&
        (backend != .opencode || Detector.bareCertified backend screen candidate)
      let measuredBare := if backend == .codex then role == .member &&
          (Detector.rawEmptyMatches backend screen).any
            (fun entry => entry.top ≤ candidate.top && candidate.top < entry.bottom)
        else Detector.bareCertified backend screen candidate
      let suggestion := blankChat && Detector.editorSuggestion backend screen candidate
      let occupancy := if suggestion then .suggestion else if bareClear && measuredBare then .empty
        else if !bare || !atPrompt || distinctSpaces then .draft else .unproven
      (occupancy, bareClear)
  ⟨backend, role, snapshot, screen, editor, blocked, queued, occupancy, structuralBare⟩

def Inspection.withCurrentOutput (inspection : Inspection) (current : Bool) : Inspection :=
  { inspection with blocked := inspection.blocked || !current }

private def Inspection.chatSurface (inspection : Inspection) : Bool :=
  inspection.editor.any fun editor =>
    complete editor && editor.modePrefix.isNone &&
    editor.top ≤ inspection.frame.cursor.1 && inspection.frame.cursor.1 < editor.bottom &&
    inspection.frame.cursor.2 ≤ inspection.frame.cols

private def Inspection.notificationGeometry (inspection : Inspection) : Bool :=
  let geometry := Detector.geometry inspection.backend
  geometry.minRows ≤ inspection.frame.rows && geometry.minCols ≤ inspection.frame.cols

def Inspection.verifiedChat (inspection : Inspection) : Bool :=
  !inspection.blocked && inspection.notificationGeometry && inspection.chatSurface

def Inspection.cleared (inspection : Inspection) : Bool :=
  !inspection.blocked && inspection.chatSurface &&
    [Occupancy.empty, .suggestion].contains inspection.occupancy

def Inspection.notificationCleared (inspection : Inspection) : Bool :=
  inspection.notificationGeometry && inspection.cleared

def Inspection.emptyChat (inspection : Inspection) : Bool :=
  inspection.notificationCleared && !inspection.queued

private def Inspection.rowBudget (inspection : Inspection) (editor : Detector.Editor)
    (explicit : Bool) : Nat :=
  let geometry := Detector.geometry inspection.backend
  let rows := inspection.frame.rows
  let visible := geometry.visibleRows rows explicit
  match inspection.backend with
  | .claude =>
    let footer := (List.range rows).reverse.find? fun row =>
      row > editor.bottom && !(inspection.screen.at row).trimAscii.toString.isEmpty
    let endRow := if inspection.role == .director then rows
      else footer.map (· + 1) |>.getD (editor.bottom + 1)
    let measured := 1 + (endRow - editor.bottom)
    visible - (measured - geometry.reserved rows)
  | .codex => min visible (min rows (max 8 (rows * 2 / 3)) - 2)
  | .opencode => if explicit then visible else min visible (geometry.window rows - 1)

private def Inspection.columns (inspection : Inspection) : Nat :=
  inspection.frame.cols - (if inspection.backend == .claude then 1 else 0)

private def Inspection.fits (inspection : Inspection) (literal : String) (explicit : Bool) : Bool :=
  inspection.editor.any fun editor =>
    complete editor &&
      (Detector.requiredRows inspection.backend inspection.columns literal).any
        (· ≤ inspection.rowBudget editor explicit)

def Inspection.ordinaryEligible (inspection : Inspection) (_kind : Input.Kind) : Bool :=
  inspection.cleared && !inspection.queued

def Inspection.fitsOrdinary (inspection : Inspection) (kind : Input.Kind) (literal : String) : Bool :=
  let plan := Detector.submissionPlan inspection.backend (detectorRole inspection.role) (operation kind)
  let bracketed := plan.framing == .bracketedPaste && inspection.frame.bracketedPaste
  let allowed := bracketed || plan.limit.all fun
    | .bytes limit => literal.utf8ByteSize ≤ limit
    | .scalars limit => literal.length ≤ limit
  inspection.ordinaryEligible kind && allowed &&
    literal.utf8ByteSize + (if bracketed then 12 else 0) + plan.submit.length ≤ 65536 &&
    inspection.fits literal true

private def promptPrefix (backend : Backend) (first shell : Bool) : String :=
  match backend with
  | .claude => if first then if shell then "!\u00a0" else "❯\u00a0" else "  "
  | .codex => if first then if shell then "! " else "› " else "  "
  | .opencode => "┃ "

private structure DraftLine where
  text : String
  caret : Option Nat
  wrapped : Bool
  remaining : Nat
  firstWidth : Nat
  uncertainSuffix : Bool

private def draftLine (inspection : Inspection) (editor : Detector.Editor) (row : Nat) :
    Option DraftLine := do
  let first := row == editor.top
  let leading := promptPrefix inspection.backend first editor.modePrefix.isSome
  let painted := inspection.screen.at row
  let start := if !first && painted.isEmpty then 0 else leading.length
  guard (start == 0 || painted.startsWith leading)
  let cells ← inspection.frame.grid[row]?.map (·.cells)
  let (cursorRow, cursorCol) := inspection.frame.cursor
  let blockCursor := if inspection.backend == .claude then inspection.screen.claudeBlockCursor row else none
  let paintedEnd := min inspection.screen.painted cells.size
  let textEnd := start + (Detector.geometry inspection.backend).textColumns inspection.columns
  let editableEnd := min paintedEnd textEnd
  let mut renderedEnd := start
  for col in [start:paintedEnd] do
    let cell := cells[col]!
    if blockCursor != some col && (cell.continuation || (!cell.contents.isEmpty && cell.contents != " ")) then
      renderedEnd := col + 1
  let padding := ((List.range' renderedEnd (paintedEnd - renderedEnd)).reverse.find? fun col =>
    let cell := cells[col]!
    !cell.continuation && (cell.contents.isEmpty ||
      (editableEnd ≤ col && cell.contents == " " && !cell.attrs.inverse))).map (cells[·]!.attrs)
  let suffix := (List.range' renderedEnd (editableEnd - renderedEnd)).filter fun col =>
    blockCursor != some col && cells[col]!.contents == " "
  let styledEnd := ((suffix.reverse.find? fun col =>
    cells[col]!.attrs.inverse || padding.any (· != cells[col]!.attrs)).map (· + 1)).getD renderedEnd
  let extent := if row == cursorRow && renderedEnd ≤ cursorCol && cursorCol ≤ editableEnd then
      max styledEnd cursorCol else styledEnd
  let uncertain := padding.isNone && suffix.any (fun col => extent ≤ col && cells[col]!.attrs != {})
  let mut text := ""
  let mut caret := none
  for col in [start:extent] do
    let cell := cells[col]!
    if row == cursorRow && col == cursorCol && !cell.continuation then caret := some text.length
    if !cell.continuation then text := text ++ (if cell.contents.isEmpty then " " else cell.contents)
  if row == cursorRow && cursorCol == extent then caret := some text.length
  let wrapped ← Terminal.rowWrapped inspection.frame row
  let firstWidth := if cells[start]?.any (·.wide) then 2 else 1
  return ⟨text, caret, wrapped, textEnd - extent, firstWidth, uncertain⟩

private def lines (inspection : Inspection) (editor : Detector.Editor) : Option (List DraftLine) :=
  (List.range' editor.top editor.textRows).mapM (draftLine inspection editor)

private structure Draft where
  text : String
  caret : Option Nat

private def joined (inspection : Inspection) (rows : List DraftLine) (notification : Bool) :
    Option Draft := do
  let mut text := ""
  let mut caret := none
  let mut previous : Option DraftLine := none
  for row in rows do
    if let some left := previous then
      if !left.wrapped then
        if left.text.isEmpty || row.text.isEmpty then text := text.push '\n'
        else if row.firstWidth > left.remaining then
          if notification then return ← none
        else
          let word := (row.text.splitOn " ").head!
          if Detector.displayWidth word > left.remaining then
            if notification then return ← none
            let tight := inspection.backend == .codex &&
              (left.text.endsWith "-" || (left.text.endsWith ":" && row.text.startsWith "{"))
            unless tight do text := text.push ' '
          else text := text.push '\n'
    if let some offset := row.caret then caret := some (text.length + offset)
    text := text ++ row.text
    previous := some row
  if notification then
    let last ← previous
    guard (!last.wrapped && last.remaining > 0 && !rows.any (·.uncertainSuffix) &&
      (rows.length ≤ 1 || inspection.screen.painted == inspection.frame.cols) &&
      (text.splitOn "[Pasted Content ").length ≤ 1)
  return ⟨text, caret⟩

private def Inspection.notificationDraft (inspection : Inspection) : Option Draft := do
  guard (inspection.verifiedChat && !inspection.queued)
  if inspection.cleared then return ⟨"", some 0⟩
  guard (inspection.occupancy == .draft)
  let editor ← inspection.editor
  let rows ← lines inspection editor
  let draft ← joined inspection rows true
  let first := draft.text.toList.find? (!Detector.whitespace ·)
  guard (!draft.text.isEmpty && first != some '/' && first != some '!')
  return draft

private def Inspection.notificationFit (inspection : Inspection) (literal : String) : Bool :=
  let frame := inspection.frame
  let bracketed := inspection.backend == .codex && frame.bracketedPaste
  let plan := Detector.submissionPlan inspection.backend (detectorRole inspection.role) .prompt
  let allowed := bracketed || plan.limit.all fun
    | .bytes limit => literal.utf8ByteSize ≤ limit
    | .scalars limit => literal.length ≤ limit
  !literal.isEmpty && allowed && literal.length ≤ 512 &&
    literal.utf8ByteSize + (if bracketed then 12 else 0) + plan.submit.length ≤ 65536 &&
    inspection.fits literal false

def Inspection.notificationInsertion (inspection : Inspection) (literal : String) : Option String := do
  guard (inspection.emptyChat && inspection.notificationFit literal)
  return literal

def Inspection.projectedInsertion (inspection : Inspection) (literal : String) : Bool :=
  (inspection.notificationInsertion literal).isSome

def Inspection.continuationPrefix (initial current : Inspection) (insertion : String)
    (previous acceptedBytes : Nat) : Option Nat := do
  guard (initial.backend == current.backend && initial.role == current.role &&
    initial.frame.rows == current.frame.rows && initial.frame.cols == current.frame.cols &&
    initial.frame.alternateScreen == current.frame.alternateScreen &&
    initial.frame.bracketedPaste == current.frame.bracketedPaste)
  let initialEditor ← initial.editor
  let currentEditor ← current.editor
  guard (initialEditor.layout == currentEditor.layout &&
    initial.rowBudget initialEditor false == current.rowBudget currentEditor false)
  guard initial.emptyChat
  let current ← current.notificationDraft
  let scalarCount ← current.caret
  guard (scalarCount ≤ insertion.length)
  let echoed := (insertion.take scalarCount).toString
  guard (previous ≤ echoed.utf8ByteSize && echoed.utf8ByteSize ≤ acceptedBytes)
  guard (current.text == echoed)
  return echoed.utf8ByteSize

private def dropTrailingRows (text : String) : String :=
  String.ofList (text.toList.reverse.dropWhile (· == '\n')).reverse

def Inspection.compareWithVisibility (inspection : Inspection) (kind : Input.Kind)
    (literal : String) (requireVisible : Bool) : ComposerComparison := Id.run do
  if inspection.blocked then return .unreadable
  let some editor := inspection.editor | return .unreadable
  if inspection.cleared then return .bare
  let shell := editor.modePrefix.isSome
  if shell && (kind != .exec || inspection.role != .member || !literal.startsWith "!") then
    return .unreadable
  let expected := if shell then (literal.drop 1).toString else literal
  let comparison := Detector.extract inspection.backend inspection.screen editor |>.map
    (fun text => Detector.compareLiteral text [literal] requireVisible)
  if !complete editor then return if comparison == some .partial then .incomplete else .unreadable
  let some rows := lines inspection editor | return .unreadable
  let some draft := joined inspection rows false | return .unreadable
  if draft.text == expected then
    return if rows.any (·.uncertainSuffix) then .unreadable else .complete
  if draft.text.endsWith "\n" && dropTrailingRows draft.text == expected then return .retained
  let expectedWithoutSpaces := String.ofList (expected.toList.reverse.dropWhile (· == ' ')).reverse
  if expected != expectedWithoutSpaces && draft.text == expectedWithoutSpaces then return .unreadable
  if inspection.backend == .codex && (draft.text.splitOn "[Pasted Content ").length > 1 then
    match comparison with
    | some .complete => return .complete
    | some .unreadable | none => return .unreadable
    | _ => return .retained
  return if inspection.occupancy == .draft then .retained else .incomplete

def Inspection.compare (inspection : Inspection) (kind : Input.Kind) (literal : String) :
    ComposerComparison :=
  inspection.compareWithVisibility kind literal false

def Inspection.compareNotification (inspection : Inspection) (header literal : String) :
    ComposerComparison := Id.run do
  if !inspection.verifiedChat || !literal.startsWith header then return .unreadable
  if inspection.cleared then return .bare
  let some editor := inspection.editor | return .unreadable
  let some rows := lines inspection editor | return .unreadable
  if (rows.length > 1 && inspection.screen.painted < inspection.frame.cols) || rows.any (·.uncertainSuffix) then
    return .unreadable
  let some draft := joined inspection rows false | return .unreadable
  if draft.text == literal then return .complete
  if literal.startsWith draft.text then return .incomplete
  let some projected := Detector.extract inspection.backend inspection.screen editor | return .unreadable
  match Detector.compareLiteral projected [literal] false with
  | .complete => return if draft.text.startsWith header then .complete else .unreadable
  | .contradicting => return .retained
  | .partial => return .incomplete
  | .unreadable => return .unreadable

@[spec_entry] def Inspection.measuredReplacement (inspection : Inspection) (ruleId literal : String) : Bool :=
  let candidates := Detector.interactionMatches inspection.backend inspection.screen
  let selected := Detector.selectRaw inspection.screen candidates
  let regions := candidates.filter (·.rule.id == ruleId)
  inspection.blocked && selected.ruleId == ruleId && selected.evidence == "complete" &&
    [Detector.Kind.permission, .question, .unknownInteraction, .continuation].contains selected.kind &&
    !regions.isEmpty && inspection.editor.any fun editor =>
      complete editor && editor.modePrefix.isNone && !inspection.queued &&
      regions.all (fun region => region.bottom ≤ editor.top || editor.bottom ≤ region.top) &&
      !Detector.distinctTrailingSpaces inspection.backend inspection.screen editor &&
      (Detector.bareEditor inspection.backend inspection.screen editor ||
        (Detector.editorSuggestion inspection.backend inspection.screen editor &&
          (Detector.extract inspection.backend inspection.screen editor).any fun text =>
            Detector.compareLiteral text [literal] true == .contradicting))

attribute [spec_entry] renderLiteral inspect Inspection.verifiedChat Inspection.cleared
  Inspection.ordinaryEligible Inspection.fitsOrdinary Inspection.notificationInsertion
  Inspection.projectedInsertion Inspection.continuationPrefix
  Inspection.compareWithVisibility Inspection.compare

end Runner.Editor

attribute [guide_entry] Runner.Editor.inspect Runner.Editor.renderLiteral
  Runner.Editor.Inspection.compare Runner.Editor.Inspection.compareWithVisibility
  Runner.Editor.Inspection.notificationInsertion Runner.Editor.Inspection.cleared
