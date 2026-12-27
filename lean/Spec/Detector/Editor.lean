import Spec.Detector.Interactions

namespace Detector

open Lean

structure Editor where
  top : Nat
  bottom : Nat
  layout : String
  modePrefix : Option String := none
  clipped : Bool := false
  scrolled : Bool := false
  deriving BEq, Repr

def Editor.textRows (editor : Editor) : Nat := editor.bottom - editor.top

private def trimSpaces (s : String) : String :=
  String.ofList (s.toList.reverse.dropWhile (· == ' ')).reverse

private def rowText (screen : Screen) (row : Nat) : String := trimSpaces (screen.at row)

private def blank (screen : Screen) (row : Nat) : Bool := (rowText screen row).isEmpty

private def interval (top bottom : Nat) : List Nat := (List.range (bottom - top)).map (· + top)

private def eachColumn (start stop : Nat) (p : Nat → Bool) : Bool := (interval start stop).all p

private def blankOrContinuation (screen : Screen) (row : Nat) : Bool :=
  blank screen row || (screen.at row).startsWith "  "

private def allGlyph (text : String) (glyph : Char) : Bool :=
  !text.isEmpty && text.toList.all (· == glyph)

private def claudePrompt (s : String) : Bool := s.startsWith "❯\u00a0" || s.startsWith "!\u00a0"

private def claudeScroll (s : String) : Bool :=
  match s.splitOn " ↑ " with
  | [lead, rest] => allGlyph lead '─' && (match rest.splitOn " more " with
    | [count, tail] => count.toNat?.isSome && tail.startsWith "─"
    | _ => false)
  | _ => false

private def claudeModeLine (s : String) : Bool :=
  let mode := (s.splitOn " · ").head!
  let mode := if mode.endsWith " (shift+tab to cycle)" then
    (mode.dropEnd " (shift+tab to cycle)".length).toString else mode
  (mode.startsWith "  ⏵⏵ " || mode.startsWith "  ⏸ ") && mode.endsWith " mode on"

private def claudeDefaultBorderFooter (screen : Screen) (closure : Nat) : Bool :=
  let rows := interval (closure + 1) screen.rows
  let hints := rows.filter fun row =>
    let text := rowText screen row
    let modifier := stripStart text "  ⏵⏵ auto mode on (shift+tab to cycle)" <|>
      stripStart text "  ⏸ manual mode on"
    modifier.any fun tail =>
      let tail := (stripStart tail " · gh auth login for PR status").getD tail
      ["", " · ← for agents", " · esc to interrupt", " · esc to interrupt · ← for agents",
        " · ? for shortcuts", " · ? for shortcuts · ← for agents"].contains tail
  (unique? hints).any fun footer =>
    (interval (footer + 1) screen.rows).all fun row =>
      let text := (rowText screen row).trimAscii.toString
      ["", "Update available! Run: mise upgrade claude",
        "tmux focus-events off · add 'set -g focus-events on' to ~/.tmux.conf and reattach for focus tracking"].contains text

private def claudeBorder (screen : Screen) (row : Nat) (opening scroll : Bool) : Bool :=
  let text := rowText screen row
  let fg := screen.foreground row 0
  let width := displayWidth text
  let validWidth := width ≤ screen.painted && width + (if fg == .null then 0 else 2) ≥ screen.painted
  let named := if opening && text.endsWith " ─" then
    match ((text.dropEnd 2).toString.splitOn " ") with
    | lead :: rest => lead.length ≥ 2 && allGlyph lead '─' &&
        !rest.isEmpty && rest.all (!·.isEmpty) && !(String.intercalate " " rest).toList.all (· == '─')
    | [] => false
    else false
  validWidth && (if scroll then claudeScroll text else
    (allGlyph text '─' || named) && eachColumn 0 width (fun col => screen.foreground row col == fg))

private def claudeEditors (screen : Screen) : List Editor :=
  (List.range screen.rows).filterMap fun top => do
    let clipped := claudeBorder screen top false true
    guard (clipped || (top > 0 && claudePrompt (screen.at top) && claudeBorder screen (top - 1) true false))
    let bottom ← (interval (top + 1) (min screen.rows (top + 60))).find? (claudeBorder screen · false false)
    let opening := if clipped then top else top - 1
    let border := screen.foreground opening 0
    guard ((interval (top + 1) bottom).all (blankOrContinuation screen) &&
      border == screen.foreground bottom 0 && displayWidth (screen.at opening) == displayWidth (screen.at bottom) &&
      (border != .null || claudeDefaultBorderFooter screen bottom))
    let first := if clipped then top + 1 else top
    guard (first < bottom)
    return ⟨first, bottom, "claude_frame", if (screen.at first).startsWith "!" then some "!" else none,
      clipped, clipped⟩

private def codexScroll (screen : Screen) (row : Nat) : Bool :=
  let last := screen.painted - 1
  ((screen.cells[row]?.getD #[]).find? (·.col == last)).any fun cell =>
    ["↑", "↓"].contains cell.contents && (screen.style row last).faint

private def codexPrompt (screen : Screen) (row : Nat) : Bool :=
  let text := screen.at row
  let glyph := (text.take 1).toString
  let style := screen.style row 0
  (["!", "›"].contains text || (text.startsWith "› " || text.startsWith "! ")) &&
    ["!", "›"].contains glyph && style.bold && !style.faint && !style.inverse

private def inlineBold (screen : Screen) (row : Nat) (key : String) : Bool :=
  match (screen.at row).splitOn key with
  | [before, _] => (screen.style row (displayWidth before)).bold
  | _ => false

private def contains (text token : String) : Bool := (text.splitOn token).length > 1

private def codexShortcuts (screen : Screen) (row : Nat) : Bool :=
  (screen.at row).startsWith "  ← for agents · ? for shortcuts" &&
    inlineBold screen row "←" && inlineBold screen row "?"

private def codexWarning (screen : Screen) (row : Nat) : Bool :=
  let text := screen.at row
  contains text "⚠ " && contains text " warning" && contains text "f2 to" && inlineBold screen row "f2"

private def digits (text : String) : Bool :=
  !text.isEmpty && text.toList.all Char.isDigit

private def counter (text : String) : Bool :=
  match text.toList.getLast? with
  | some suffix =>
    if ['K', 'M', 'B', 'T'].contains suffix then
      match (text.dropEnd 1).toString.splitOn "." with
      | [whole] => digits whole
      | [whole, fraction] => digits whole && digits fraction && fraction.length ≤ 2
      | _ => false
    else digits text
  | none => false

private def durationPart (text : String) (unit : Char) : Bool :=
  text.toList.getLast? == some unit && digits (text.dropEnd 1).toString

private def goalDuration (text : String) : Bool :=
  match text.splitOn " " with
  | [single] => ['s', 'm', 'h'].any (durationPart single)
  | [hours, minutes] => durationPart hours 'h' && durationPart minutes 'm'
  | [days, hours, minutes] =>
    durationPart days 'd' && durationPart hours 'h' && durationPart minutes 'm'
  | _ => false

private def goalLabel (label : String) (title : String) (units : String → Bool) : Bool :=
  label == title || ((stripStart label (title ++ " (")).any fun details =>
    details.endsWith ")" && (let body := (details.dropEnd 1).toString
      goalDuration body || units body))

private def goalCounter (label : String) : Bool :=
  goalLabel label "Pursuing goal" (fun body =>
    match body.splitOn " / " with
    | [used, total] => counter used && counter total
    | _ => false) ||
  goalLabel label "Goal achieved" (fun body =>
    body.endsWith " tokens" && counter (body.dropEnd " tokens".length).toString)

private def contextCounter (label : String) : Bool :=
  if label.endsWith "% context left" then
    let used := (label.dropEnd "% context left".length).toString
    used.toNat?.any (fun count => count ≤ 100 && toString count == used)
  else label.endsWith " used" && counter (label.dropEnd " used".length).toString

private def codexRightSlot (screen : Screen) (row : Nat) (text label : String) : Bool :=
  let width := displayWidth text
  let inset := screen.painted - width
  let contextInset := inset ≤ 1 || (screen.cursor.isNone && screen.alternate.isNone)
  let start := (text.dropEnd label.length).toString
  let secondary := screen.foreground row 5
  let styled := fun before field foreground =>
    screen.span row before field (fun style => style.foreground == foreground &&
      style.background == .null && !style.bold && !style.faint && !style.inverse)
  let styledGoal := fun goal =>
    goalCounter goal && styled start goal (screen.foreground row (displayWidth start))
  width ≤ screen.painted && inset ≤ 2 &&
    (if contextCounter label then contextInset && styled start label secondary
    else match label.splitOn " · " with
      | [goal, context] =>
        contextInset && contextCounter context && styledGoal goal &&
          styled (start ++ goal) (" · " ++ context) secondary
      | [goal] => inset ≤ 1 && styledGoal goal
      | _ => false)

private def codexQueue (screen : Screen) (row : Nat) : Option Bool := do
  let text := rowText screen row
  let token ← (text.trimAscii.toString.splitOn " ").head?
  guard (["t", "ta", "tab"].contains token)
  let tail := stripStart text "  tab to queue message" <|> stripStart text "  tab to queue"
  return tail.any fun suffix => eachColumn 2 5 (fun column =>
      let style := screen.style row column
      style.bold && !style.faint && !style.inverse) &&
    (suffix.isEmpty || (suffix.startsWith " " &&
      (let label := String.ofList (suffix.toList.dropWhile (· == ' '))
       (label.startsWith "⚠ " && codexWarning screen row) || codexRightSlot screen row text label)))

private def codexFooter (screen : Screen) (start : Nat) (shell : Bool) : Bool := Id.run do
  let mut items := false
  let mut anchored := false
  for row in interval start screen.rows do
    let text := rowText screen row
    let status := (stripStart text "  ").any (fun s => (s.splitOn " · ").any fun item =>
      ["GPT-", "gpt-", "Context ", "/", "~/"].any (item.startsWith ·) ||
      ["% context left", "% used", " tokens"].any (contains item ·)) || contains text "% context left"
    if text.trimAscii.toString == "Shell mode" then
      return shell && items && !anchored && row + 1 == screen.rows && displayWidth text + 1 == screen.painted
    if items && !anchored && row + 1 == screen.rows && text.isEmpty then break
    if let some verified := codexQueue screen row then
      if !verified then return false
      anchored := true
    else if codexShortcuts screen row || codexWarning screen row then
      anchored := true
    else if !anchored && status then
      items := true
    else if anchored || !items || row == start || !text.startsWith "  " then
      return false
  return !shell && (items || anchored)

private def codexBorder (screen : Screen) (row : Nat) : Bool :=
  let text := rowText screen row
  let style := screen.style row 0
  text.length == screen.painted && allGlyph text '─' &&
    eachColumn 0 screen.painted (fun col => screen.style row col == style)

private def codexEditors (screen : Screen) : List Editor :=
  if screen.alternate == some false then [] else
  let last := screen.rows - 1
  let closures := ((interval 1 last).filter fun row => blank screen row && codexFooter screen (row + 1) false).map
    (fun row => (row, false, false))
  let closures := if screen.rows ≥ 4 && codexShortcuts screen last &&
      blank screen (last - 2) && blank screen (last - 1) then closures ++ [(last - 2, false, true)] else closures
  let closures := if blank screen last then closures ++ [(last, true, false)] else closures
  (interval 1 screen.rows).flatMap fun top =>
    let prompt := codexPrompt screen top
    let openEditor := prompt || (codexScroll screen top &&
      (blankOrContinuation screen top || (screen.at top).startsWith "› "))
    let shell := (screen.at top).startsWith "!"
    let mode := if shell then some "!" else none
    let editor := fun bottom layout clipped =>
      ⟨top, bottom, layout, mode, clipped, (interval top bottom).any (codexScroll screen)⟩
    let inset := if blank screen (top - 1) && openEditor then closures.filterMap fun (bottom, atEdge, status) => do
      guard (top < bottom && bottom - top ≤ 40 && (interval (top + 1) bottom).all (blankOrContinuation screen))
      guard (!status || !codexScroll screen bottom)
      let placeholder := (stripStart (rowText screen top) "› ").any fun text =>
        screen.span top "› " text (·.faint)
      guard (status || bottom != top + 2 || bottom + 1 != last || !codexShortcuts screen last ||
        !blank screen (top + 1) || !placeholder || screen.cursor.any (fun pos => pos.1 == top && pos.2 > 2))
      guard (!atEdge || ((interval top bottom).any (codexScroll screen) &&
        bottom - top == min screen.rows (max 8 (screen.rows * 2 / 3)) - 2))
      return editor bottom "codex_blank_insets" (atEdge || !prompt)
    else []
    let horizontal : Option Editor := do
      guard (openEditor && codexBorder screen (top - 1))
      let bottom ← (interval (top + 1) (min screen.rows (top + 41))).find? (!blankOrContinuation screen ·)
      guard (codexBorder screen bottom && screen.foreground (top - 1) 0 == screen.foreground bottom 0 &&
        codexFooter screen (bottom + 1) shell)
      return editor bottom "codex_horizontal_rules" (!prompt)
    inset ++ horizontal.toList

private def openEdit (text : String) : Bool := text == "┃" || text.startsWith "┃ "

private def openFooterParts (text : String) : List String := text.splitOn " · "

private def openBusy (text : String) : Bool :=
  match text.toList with
  | glyph :: ' ' :: rest => !whitespace glyph && ["esc interrupt", "esc stop"].contains (String.ofList rest)
  | _ => false

private def openMode (text : String) : Option (String × String) := do
  let fields := openFooterParts text
  let first ← fields.head?
  let fields := if openBusy first then fields.drop 1 else fields
  let next ← fields.head?
  let fields := if next.startsWith "ctrl+x q " && next.endsWith " pending" then fields.drop 1 else fields
  let agent :: _ :: _ := fields | none
  guard (!agent.isEmpty && agent != "Shell" && agent != "esc normal" && agent.toList.head?.any Char.isAlphanum)
  return ((text.take (text.length - (String.intercalate " · " fields).length)).toString, agent)

private def openFoot (screen : Screen) (row : Nat) (gutter : Json) : Bool := Id.run do
  let text := rowText screen row
  let some (lead, agent) := openMode text | return false
  let first := (openFooterParts text).head!
  let secondary := screen.foreground row (displayWidth first)
  let agentEnd := lead ++ agent
  if secondary == gutter || !screen.span row lead agent (·.foreground == gutter) ||
      !screen.span row agentEnd " · " (·.foreground == secondary) then return false
  let validKey := fun key => match text.splitOn key with
    | [before, _] =>
      let color := screen.foreground row (displayWidth before)
      color != secondary && screen.span row before key (·.foreground == color)
    | _ => false
  if openBusy first && !(validKey "esc interrupt" || validKey "esc stop") then return false
  if lead.startsWith "ctrl+x q " && !validKey "ctrl+x q" then return false
  if text.endsWith " · ctrl+p menu" then
    return validKey "ctrl+p" && screen.span row (text.dropEnd 5).toString " menu" (·.foreground == secondary)
  if openBusy first then return true
  let fields := openFooterParts text
  let _ :: model :: usage :: provider :: rest := fields | return false
  let modelFg := screen.foreground row (displayWidth (first ++ " · "))
  let measured := match rest with
    | [] => screen.painted ≤ 57 && usage.endsWith "%)"
    | [cost] => screen.painted ≤ 61 && cost.startsWith "$" && (usage.endsWith "%)" || usage.toNat?.isSome)
    | _ => false
  return measured && !provider.isEmpty && !model.isEmpty && modelFg != secondary && modelFg != gutter &&
    screen.span row (first ++ " · ") model (·.foreground == modelFg)

private def opencodeEditors (screen : Screen) : List Editor :=
  if screen.alternate == some true then [] else
  (interval 1 (screen.rows - 2)).filterMap fun top => do
    guard (blank screen (top - 1) && openEdit (rowText screen top))
    let bottom ← (interval (top + 1) screen.rows).find? (fun row => !openEdit (rowText screen row))
    let footer := rowText screen (bottom + 1)
    let gutter := screen.foreground top 0
    guard (bottom - top ≤ 40 && bottom + 1 < screen.rows && blank screen bottom && gutter != .null &&
      (interval top bottom).all (fun row => screen.foreground row 0 == gutter))
    let shell := footer.startsWith "Shell · esc normal" || contains footer " esc interrupt · esc normal"
    guard (shell || openFoot screen (bottom + 1) gutter)
    return ⟨top, bottom, "opencode_mini", if shell then some "!" else none, false, false⟩

def nativeMenu (backend : Backend) (screen : Screen) : Bool :=
  let tail := screen.rows - 24
  let tail := if backend == .codex then screen.cursor.elim 0 (fun point => min tail (point.1 - 23)) else 0
  (interval tail screen.rows).any fun row =>
    let text := rowText screen row
    let trimmed := text.trimAscii.toString
    match backend with
    | .claude => text.startsWith "  ←/→ to adjust · " && text.endsWith "Enter to save · Esc to cancel"
    | .opencode => ["Commands", "Select model"].contains trimmed &&
        let style := screen.style row (displayWidth text - displayWidth trimmed)
        style.bold && style.background != .null
    | .codex =>
      let focus := screen.style row 0
      let partialApproval := ["› 1. Yes, proceed", "› 2. Yes, and don't ask again",
        "› 3. No, and tell Codex what to do differently"].any (text.startsWith ·) &&
        (focus.inverse || (focus.bold && !focus.faint)) &&
        ((interval (max tail (row - 23)) row).any (fun r =>
           rowText screen r == "  Would you like to run the following command?") ||
         (interval (row + 1) (min (row + 24) screen.rows)).any (fun r =>
           rowText screen r == "  Press enter to confirm or esc to cancel"))
      partialApproval ||
      ((trimmed == "Select Model and Effort" || trimmed.startsWith "Select Reasoning Effort") &&
        inlineBold screen row "Select") || (trimmed.startsWith "enter select · esc back" && inlineBold screen row "enter")

def inspectEditor (backend : Backend) (screen : Screen) : Option Editor := do
  guard (screen.painted ≥ 2)
  let candidates := match backend with
    | .claude => claudeEditors screen
    | .codex => codexEditors screen
    | .opencode => opencodeEditors screen
  let candidates := if !(interactionMatches backend screen).isEmpty || nativeMenu backend screen then candidates else
    candidates.filter fun e => screen.cursor.all fun pos =>
      e.top ≤ pos.1 && pos.1 < e.bottom && 2 ≤ pos.2 && pos.2 ≤ screen.cols
  let editor ← unique? candidates.eraseDups
  if backend == .claude then
    guard (!(List.range screen.rows).any fun row =>
      (row < editor.top - (if editor.clipped then 1 else 0) || row ≥ editor.bottom) &&
      (claudePrompt (screen.at row) || claudeScroll (screen.at row)))
  return editor

private def draftStart (backend : Backend) (text : String) : Bool :=
  match backend with
  | .claude => claudePrompt text || claudeScroll text
  | .codex => text.startsWith "› " || text.startsWith "! "
  | .opencode => !text.startsWith "┃"

private def draftEnd (backend : Backend) (text : String) : Bool :=
  match backend with
  | .claude => allGlyph text '─'
  | .codex => (trimSpaces text).isEmpty
  | .opencode => !text.startsWith "┃"

def rawTextEditor (backend : Backend) (screen : Screen) : Option Editor := do
  guard (!(backend == .codex && screen.alternate == some false) &&
    !(backend == .opencode && screen.alternate == some true))
  let cap := if backend == .claude then 60 else 40
  (List.range screen.rows).reverse.findSome? fun start => do
    guard (draftStart backend (screen.at start))
    let ending := (interval (start + 1) screen.rows).find? (fun row => draftEnd backend (rowText screen row))
    let bottom := ending.getD screen.rows
    guard ((ending.isNone && start + 1 == screen.rows) || bottom - start + (if ending.isSome then 1 else 0) ≤ cap)
    guard (screen.cursor.all fun pos => start ≤ pos.1 &&
      (pos.1 < bottom || (ending.isSome && pos.1 == bottom)))
    if backend == .opencode then
      guard (start + 1 < bottom && (screen.at (start + 1)).startsWith "┃ ")
    else
      let starts := (interval start (bottom + if ending.isSome then 1 else 0)).filter
        (fun row => draftStart backend (screen.at row))
      guard (starts.length == 1)
    let clippedStart := backend == .claude && claudeScroll (screen.at start)
    let top := start + if clippedStart || backend == .opencode then 1 else 0
    let scrolled := clippedStart || (backend == .codex && (interval top bottom).any (codexScroll screen)) ||
      (backend == .opencode && bottom - top ≥ (geometry backend).visibleRows screen.rows false)
    return ⟨top, bottom, "raw", none, ending.isNone, scrolled⟩

private def rawEmptyBounds (backend : Backend) (screen : Screen) (suggestion : Bool) : List (Nat × Nat) :=
  if (backend == .codex && screen.alternate == some false) ||
      (backend == .opencode && screen.alternate == some true) then [] else
  let prompt := match backend with
    | .claude => "❯\u00a0"
    | .codex => "› "
    | .opencode => "┃ "
  let candidates := (List.range screen.rows).filterMap fun row => do
    guard (screen.cursor.all (· == (row, 2)))
    let body ← stripStart (screen.at row) prompt
    let last := if backend == .opencode then row + 2 else row
    guard (last < screen.rows && (backend != .opencode || (openMode (screen.at last)).isSome))
    guard (if suggestion then
      screen.span row prompt (trimSpaces body) (fun style => if backend == .opencode then
        style.foreground == Json.mkObj [("kind", toJson "rgb"), ("r", toJson (128 : Nat)),
          ("g", toJson (128 : Nat)), ("b", toJson (128 : Nat))] else style.faint)
      else (trimSpaces body).isEmpty)
    return (row, last + 1)
  if screen.cursor.isSome then (unique? candidates).toList else candidates.getLast?.toList

def rawEmptyMatches (backend : Backend) (screen : Screen) : List RuleMatch :=
  ((rules backend).filter (·.kind == .empty)).flatMap fun rule =>
    (rawEmptyBounds backend screen (rule.id.endsWith "suggestion-composer")).map fun (top, bottom) =>
      { rule, top, bottom }

def rawMatchRegions (backend : Backend) (screen : Screen) : List RuleMatch :=
  interactionMatches backend screen ++ rawEmptyMatches backend screen ++
    (rawTextEditor backend screen).toList.flatMap fun editor =>
      ((rules backend).filter (·.kind == .text)).map fun rule =>
        { rule, top := editor.top, bottom := editor.bottom }

def bareEditor (backend : Backend) (screen : Screen) (editor : Editor) : Bool :=
  editor.textRows == 1 && rowText screen editor.top == (match backend with
    | .claude => "❯\u00a0" | .codex => "›" | .opencode => "┃")

def bareCertified (backend : Backend) (screen : Screen) (editor : Editor) : Bool :=
  let row := editor.top
  match backend with
  | .claude =>
    let color := screen.foreground row 0
    color == .null || ((interval (editor.bottom + 1) screen.rows).reverse.find?
      (fun footer => claudeModeLine (rowText screen footer))).any fun footer =>
        match (rowText screen footer).splitOn " · esc to interrupt" with
        | [before, after] => (after.isEmpty || after.startsWith " · ") &&
            screen.span footer before " · esc to interrupt" (·.foreground == color)
        | _ => false
  | .codex => false
  | .opencode =>
    let margin := screen.foreground row 1
    screen.painted > 2 && eachColumn 2 screen.painted (fun col => screen.foreground row col == margin)

def editorSuggestion (backend : Backend) (screen : Screen) (editor : Editor) : Bool := Id.run do
  if editor.textRows != 1 then return false
  let lead := match backend with | .claude => "❯\u00a0" | .codex => "› " | .opencode => "┃ "
  let some body := stripStart (rowText screen editor.top) lead | return false
  if body.isEmpty then return false
  if backend == .opencode then
    let footer := editor.bottom + 1
    let first := (openFooterParts (rowText screen footer)).head!
    let secondary := screen.foreground footer (displayWidth first)
    return screen.span editor.top lead body (·.foreground == secondary)
  return screen.span editor.top lead body (·.faint)

def distinctTrailingSpaces (backend : Backend) (screen : Screen) (editor : Editor) : Bool := Id.run do
  if editor.textRows != 1 then return false
  let row := editor.top
  let cells := (screen.cells[row]?.getD #[]).toList
  let start := cells.foldl (fun last cell => if cell.col ≥ 2 && cell.contents != " " then
    cell.col + cell.width else last) 2
  let paddingCol := if backend == .opencode && start == 2 then 1 else
    ((interval start screen.painted).reverse.find? fun col =>
      (Terminal.cell screen.frame row col).any (fun cell => cell.contents.isEmpty && !cell.continuation))
      |>.getD (screen.painted - 1)
  let padding := screen.style row paddingCol
  let blockCursor := if backend == .claude then screen.claudeBlockCursor row else none
  return cells.any fun cell => cell.col ≥ start && cell.col < screen.painted &&
    cell.contents == " " && some cell.col != blockCursor &&
    (let style := screen.style row cell.col; style.inverse || style != padding)

def codexQueued (screen : Screen) (editor : Editor) : Bool :=
  (interval (editor.bottom + 1) screen.rows).any fun row => codexQueue screen row == some true

attribute [spec_entry] inspectEditor rawTextEditor rawEmptyMatches rawMatchRegions bareCertified editorSuggestion
  distinctTrailingSpaces

end Detector

attribute [guide_entry] Detector.inspectEditor Detector.bareCertified Detector.editorSuggestion
  Detector.distinctTrailingSpaces Detector.rawTextEditor Detector.rawMatchRegions
