import Spec.Detector.Registry
import Spec.Detector.Screen

namespace Detector

structure RuleMatch where
  rule : Rule
  top : Nat
  bottom : Nat
  operation : Option String := none
  choices : List String := []
  focusedChoice : Option String := none

def whitespace (ch : Char) : Bool :=
  let n := ch.toNat
  (9 ≤ n && n ≤ 13) || [32, 0x85, 0xa0, 0x1680, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000].contains n ||
    (0x2000 ≤ n && n ≤ 0x200a)

def stripRight (str : String) : String :=
  String.ofList (str.toList.reverse.dropWhile whitespace).reverse

def stripStart (str leading : String) : Option String :=
  if str.startsWith leading then some (str.drop leading.length).toString else none

def unique? (items : List α) : Option α :=
  match items with
  | [item] => some item
  | _ => none

private def one (rows : List String) (predicate : String → Bool) : Bool :=
  (rows.filter predicate).length == 1

private def line (rows : List String) (value : String) : Bool := one rows (· == value)

private def digit (ch : Char) : Bool := '1' ≤ ch && ch ≤ '9'

private def choice (margin : String) (marker : Char) (text : String) : Option (Bool × Char × String) := do
  let after ← stripStart text margin
  let focused :: ' ' :: n :: '.' :: ' ' :: tail := after.toList | none
  guard ((focused == marker || focused == ' ') && digit n)
  return (focused == marker, n, String.ofList tail)

private def numbered (rows : List String) (margin : String) (marker : Char) :=
  rows.filterMap (choice margin marker)

private def optionIs (choices : List (Bool × Char × String)) (number : Char) (label : String) : Bool :=
  (choices.filter fun item => item.2.1 == number && item.2.2 == label).length == 1

private def optionHas (choices : List (Bool × Char × String)) (number : Char) (pattern : String → Bool) : Bool :=
  (choices.filter fun item => item.2.1 == number && pattern item.2.2).length == 1

private def regions (screen : Screen) (lines : Array LogicalLine) (start stop : String → Bool)
    (limit : Nat) (inside : Bool) : List (Nat × Nat) :=
  (List.range lines.size).flatMap fun first =>
    if start lines[first]!.text then
      ((List.range (min limit (lines.size - first))).map (· + first)).filterMap fun last =>
        let top := lines[first]!.top
        let bottom := lines[last]!.bottom
        if bottom - top ≤ limit && stop lines[last]!.text &&
          (!inside || screen.cursor.all (fun point => top ≤ point.1 && point.1 < bottom))
        then some (first, last + 1) else none
    else []

private def matchRegion (backend : Backend) (screen : Screen) (lines : Array LogicalLine)
    (id : String) (start stop : String → Bool) (limit : Nat) (inside : Bool)
    (test : Nat → List String → Option (Option String × List String × Option String)) : Option RuleMatch := do
  let rule ← (rules backend).find? (·.id == id)
  let candidates := regions screen lines start stop limit inside
  let probe := fun (first, last) => do
    let top := lines[first]!.top
    let bottom := lines[last - 1]!.bottom
    let (operation, choices, focus) ← test top ((lines.extract first last).map (·.text)).toList
    return ⟨rule, top, bottom, operation, choices, focus⟩
  if screen.cursor.isSome then unique? candidates >>= probe else unique? (candidates.filterMap probe)

private def boxed (rows : List String) : Option (String × List String) := do
  let border := fun (s : String) => s.length ≥ 3 && s.toList.all (· == '╌')
  let first :: after := rows.dropWhile (!border ·) | none
  guard (border first)
  let body := after.takeWhile (!border ·)
  let last :: rest := after.drop body.length | none
  guard (border last && !body.isEmpty && (rest.filter border).isEmpty)
  let values ← body.mapM (stripStart · " ")
  guard (values.any (!·.isEmpty))
  return (String.intercalate "\n" values, rest)

private def numberedHeading (base : String) (text : String) : Bool :=
  text == base || ((stripStart text (base ++ " ")).any fun tail =>
    match (String.ofList (tail.toList.dropWhile whitespace)).splitOn " of " with
    | [a, b] => a.toNat?.isSome && b.toNat?.isSome
    | _ => false)

private def claudeFooter (text : String) : Bool :=
  [" Esc to cancel · Tab to amend", " tab to amend · esc to cancel",
    " tab to amend · ctrl+x r to report unwanted prompt · esc to cancel"].contains text

private def focusedNumber (choices : List (Bool × Char × String)) : Bool :=
  (choices.filter (·.1)).length == 1

private def claudeAutoTip (operation : String) (tail : List String) : Bool := Id.run do
  let question :: yes :: memo :: afterMemo := tail.dropWhile (·.isEmpty) | return false
  if question != " Do you want to proceed?" then return false
  if !(choice " " '❯' yes).any (fun item => item.2 == ('1', "Yes")) then return false
  let some (_, '2', label) := choice " " '❯' memo | return false
  let (memoContinuation, afterMemo) := match afterMemo with
    | next :: rest =>
      match stripStart next "      " with
      | some payload => if !payload.isEmpty && !payload.toList.head?.any whitespace then (some payload, rest)
        else (none, afterMemo)
      | none => (none, afterMemo)
    | [] => (none, [])
  if let some exact := stripStart label "Yes, and don’t ask again for: " then
    if exact.isEmpty || exact.toList.head?.any whitespace then return false
    if exact.endsWith " *" then
      if memoContinuation.isSome then return false
    else if operation != exact ++ (memoContinuation.map (" " ++ ·)).getD "" then return false
  else if memoContinuation.isSome || !label.startsWith "Yes, and always allow access to " ||
      !label.endsWith " from this project" then return false
  let switchRow :: afterSwitch := afterMemo | return false
  let some (_, '3', switchText) := choice " " '❯' switchRow | return false
  let switchExpected := "Yes, and switch to auto mode · auto mode handles these prompts for you"
  let afterSwitch := if switchText == switchExpected then some afterSwitch else
    match afterSwitch with
    | next :: rest =>
      if (stripStart next "      ").any (fun suffix => switchText ++ " " ++ suffix == switchExpected)
      then some rest else none
    | [] => none
  let some (no :: rest) := afterSwitch | return false
  return focusedNumber (numbered [yes, memo, switchRow, no] " " '❯') &&
    (choice " " '❯' no).any (fun item => item.2 == ('4', "No")) &&
    (match rest.dropWhile (·.isEmpty) with | [last] => claudeFooter last | _ => false)

private def claudePermission (screen : Screen) (lines : Array LogicalLine) (id heading : String)
    (test : List String → Option (Option String × List String × Option String)) : Option RuleMatch :=
  matchRegion .claude screen lines ("claude-" ++ id) (numberedHeading heading) claudeFooter 24 true
    (fun _ rows => test rows)

private def claudeBash (screen : Screen) (lines : Array LogicalLine) : List RuleMatch :=
  let permission := fun id => claudePermission screen lines id " Bash command"
  let remember := fun (label : String) =>
    (label.startsWith "Yes, and always allow access to " && label.endsWith " from this project") ||
      (stripStart label "Yes, and don’t ask again for: ").any (!·.isEmpty)
  let nativeChoices := fun rows => numbered rows " " '❯'
  let question := " Do you want to proceed?"
  let labels := ["Yes", "No"]
  [permission "bash-permission" (fun rows => do
     let (operation, _) ← boxed rows
     let choices := nativeChoices rows
     guard (line rows question && line rows " This command requires approval" &&
       focusedNumber choices && optionIs choices '1' "Yes" && optionIs choices '4' "No")
     return (some operation, labels, none)),
   permission "bash-permission-no-tip" (fun rows => do
     let (operation, _) ← boxed rows
     let choices := nativeChoices rows
     guard (line rows question && focusedNumber choices && optionIs choices '1' "Yes" &&
       optionHas choices '2' remember && optionIs choices '3' "No")
     return (some operation, labels, none)),
   permission "bash-permission-auto-tip" (fun rows => do
     let (operation, tail) ← boxed rows
     let choices := nativeChoices rows
     guard (focusedNumber choices && optionIs choices '1' "Yes" && optionIs choices '4' "No" &&
       claudeAutoTip operation tail)
     return (some operation, labels, none)),
   permission "auto-ask-permission" (fun rows => do
     let (operation, tail) ← boxed rows
     let choices := nativeChoices rows
     let auto := " /permissions to let auto mode decide"
     let afterPattern (text : String) := do
       let pattern :: [suffix] := text.splitOn ")" | none
       guard (pattern.toList.head?.any (!whitespace ·) && !pattern.contains '(')
       some suffix
     let paired := match tail.dropWhile (·.isEmpty) with
       | explanation :: control :: _ =>
         let userRule := (stripStart explanation " Rule Bash(").bind afterPattern <|>
           (stripStart explanation " Rule Bash" >>= fun suffix =>
             if suffix.startsWith " " then some suffix else none)
         (userRule == some " from user settings says to ask." && control == " /permissions to update rules") ||
         (control == auto && (userRule == some " from user settings overrides auto mode." ||
           (stripStart explanation " Ask rule Bash(" >>= afterPattern) ==
             some " overrides auto mode for this command."))
       | _ => false
     let gutter := one rows (fun row => (stripStart row " │ Ask rule ").any fun s =>
       s.toList.head?.any (!whitespace ·)) && line tail auto
     guard ((paired || gutter) && line tail question && focusedNumber choices)
     guard (optionIs choices '1' "Yes" && optionIs choices '2' "No")
     return (some operation, labels, none)),
   permission "auto-check-permission" (fun rows => do
     let (operation, tail) ← boxed rows
     let unnumbered := (tail.filter (!·.isEmpty)).drop 2
     let noRow :: yesRow :: [_] := unnumbered | none
     guard (line tail question && line tail
       " Auto mode can't check actions in this session, so this one needs your approval" &&
       [" ❯ No", "   No"].contains noRow && [" ❯ Yes", "   Yes"].contains yesRow &&
       one tail (·.startsWith " ❯ "))
     return (some operation, ["Yes", "No"], some (if noRow.startsWith " ❯" then "deny-once" else "allow-once")))]
    |>.filterMap id

private def claudeFiles (screen : Screen) (lines : Array LogicalLine) : List RuleMatch :=
  let file := fun id heading question => claudePermission screen lines id heading (fun rows => do
    let _ :: path :: border :: _ := rows | none
    let operation ← stripStart path " "
    let choices := numbered rows " " '❯'
    guard (!operation.isEmpty && border.length ≥ 3 && border.toList.all (· == '╌') &&
      one rows (fun text => text.startsWith question && text.endsWith "?") &&
      focusedNumber choices && optionIs choices '1' "Yes" && optionIs choices '3' "No" &&
      optionHas choices '2' (·.startsWith "Yes, and switch to accept edits "))
    return (some operation, ["Yes", "No"], none))
  [file "edit-file-permission" " Edit file" " Do you want to make this edit to ",
   file "create-file-permission" " Create file" " Do you want to create ",
   claudePermission screen lines "read-file-permission" " Read file" (fun rows => do
     let (operation, _) ← boxed rows
     let choices := numbered rows " " '❯'
     guard (line rows " Do you want to proceed?" && focusedNumber choices &&
       optionIs choices '1' "Yes" && optionIs choices '3' "No" &&
       optionHas choices '2' (fun label => label.startsWith "Yes, allow reading from " ||
         (operation.startsWith "Read(" && operation.endsWith ")" && label ==
           "Yes, and switch to accept edits (auto-approve file edits and common file commands) for this session")))
     return (some operation, ["Yes", "No"], none)),
   claudePermission screen lines "read-outside-permission" " Read outside the working directories" (fun rows => do
     let (operation, _) ← boxed rows
     let choices := numbered rows " " '❯'
     let allow := "Yes, but ask again next time"
     let deny := "No, and ask again next time"
     guard (line rows " Allow this read outside the working directories?" && focusedNumber choices &&
       optionIs choices '1' "Yes, and keep allowing any reads outside the working directories" &&
       optionIs choices '2' "No, and block reads outside the working directories from now on" &&
       optionIs choices '3' deny && optionIs choices '4' allow)
     return (some operation, [allow, deny], none))] |>.filterMap id

private def claudeQuestions (screen : Screen) (lines : Array LogicalLine) : List RuleMatch :=
  let routine := fun id start stop maxRows inside =>
    matchRegion .claude screen lines ("claude-" ++ id) start stop maxRows inside
  let noTranscript := !lines.any (·.text.startsWith "  Showing detailed transcript · ctrl+o to toggle")
  let chat := lines.any (·.text.startsWith "❯\u00a0")
  let notice := "Claude has a question for you — it shows once you send or clear what you're typing."
  let ask := fun (s : String) => s.startsWith "  Ask  " && s.endsWith "  Submit"
  let askFooter := "  ↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel"
  let tab := fun (s : String) =>
    (s.startsWith " " || s.startsWith "← ") &&
      ((s.trimAscii.toString.dropWhile (· == '←')).toString.trimAscii.toString.toList.head?).any
        ([ '☐', '☒', '✔' ].contains ·)
  let empty := (none, [], none)
  [routine "auto-check-notice" (· == "  Auto mode can't check actions in this session")
      (· == "  enter to stay in auto mode · shift+tab to leave for accept edits mode and stop · esc to cancel")
      24 true (fun _ rows => do
        guard (line rows "  You can stay in auto mode and approve each action that needs the check yourself.")
        return empty),
   routine "auto-startup" (· == "  Teach auto mode about your environment?")
      (· == "  Enter to confirm · Esc to cancel") 24 true (fun _ rows => do
        let choices := numbered rows "  " '❯'
        guard (focusedNumber choices && optionIs choices '1' "Yes" && optionIs choices '2' "Not now" &&
          optionIs choices '3' "Don't show again")
        return (none, ["Not now", "Don't show again"], none)),
   routine "auto-env-setup-wizard" (· == "   Teach auto mode about your environment?")
      (· == "   ←/→ to change · Enter to continue · Esc to cancel") 24 true (fun _ rows => do
        guard (one rows (·.startsWith "   ❯ "))
        return empty),
   routine "auto-default-nudge" (· == " Make auto mode your default permission mode?")
      (fun s => s.startsWith "   ❯ No, keep " || s.startsWith "     No, keep ") 24 true (fun _ rows => do
        let yes := "Yes, set auto mode as my default permission mode"
        let choiceRows := rows.filterMap fun s =>
          if let some label := stripStart s "   ❯ " then some (true, label)
          else (stripStart s "     ").map (false, ·)
        let (yesFocus, _) ← unique? (choiceRows.filter (·.2 == yes))
        let (_, no) ← unique? (choiceRows.filter (·.2.startsWith "No, keep "))
        guard (!chat && (choiceRows.filter (·.1)).length == 1)
        return (none, [yes, no], some (if yesFocus then "accept" else "decline"))),
   routine "question-pending-notice" (· == notice) (· == notice) 1 false (fun _ _ => do
        guard (chat && noTranscript)
        return empty),
   routine "ask-user-question" ask (· == askFooter) 60 false (fun _ rows => do
        let choices := numbered rows "  " '❯'
        guard (!chat && noTranscript && focusedNumber choices &&
          (choices.filter (·.2.2 == "Type something else")).length == 1)
        return empty),
   routine "ask-user-question-review" ask (· == askFooter) 60 false (fun _ rows => do
        let choices := numbered rows "  " '❯'
        guard (!chat && noTranscript && focusedNumber choices && optionIs choices '1' "Submit answers" &&
          optionIs choices '2' "Cancel")
        return empty),
   routine "ask-user-question" tab (fun s => s.startsWith "Enter to select · " && s.endsWith " · Esc to cancel")
      60 false (fun _ rows => do
        guard (!chat && noTranscript && ((numbered rows "" '❯').filter (·.2.2 == "Chat about this")).length == 1)
        return empty),
   routine "ask-user-question-review" tab (fun s => (choice "" '❯' s).any (·.2.2 == "Cancel"))
      60 false (fun _ rows => do
        guard (!chat && noTranscript && line rows "Review your answers" &&
          ((numbered rows "" '❯').filter (·.2.2 == "Submit answers")).length == 1)
        return empty)] |>.filterMap id

private def codexInteraction (screen : Screen) (lines : Array LogicalLine) : Option RuleMatch := do
  guard (screen.alternate != some false)
  matchRegion .codex screen lines "codex-exec-approval" (· == "  Would you like to run the following command?")
    (· == "  Press enter to confirm or esc to cancel") 24 true (fun _ rows => do
      let choices := numbered rows "" '›'
      let yes := "Yes, proceed"
      let no := "No, and tell Codex what to do differently"
      guard (one rows (fun s => (stripStart s "  Environment: ").any fun env =>
        !env.isEmpty && !env.toList.any whitespace) &&
        one rows (fun s => (stripStart s "  Reason: ").any (!·.isEmpty)) &&
        one rows (·.startsWith "  $ ") && focusedNumber choices &&
        optionIs choices '1' (yes ++ " (y)") && optionIs choices '3' (no ++ " (esc)"))
      let command :: tail := rows.dropWhile (!·.startsWith "  $ ") | none
      let first ← stripStart command "  $ "
      let continuation := tail.takeWhile fun s => s.startsWith "  " && !s.isEmpty
      let "" :: "" :: choiceRow :: _ := tail.drop continuation.length | none
      guard (!first.isEmpty && (choice "" '›' choiceRow).any (·.2.1 == '1'))
      let rest ← continuation.mapM (stripStart · "  ")
      return (some (String.intercalate "\n" (first :: rest)), [yes, no], none))

private def removeBox (text : String) : Option String :=
  if text.endsWith "█" then some (stripRight (text.dropEnd 1).toString) else none

private def opencodeChoiceFocus (screen : Screen) (row : Nat) (text : String) : Option String := do
  let columns := List.range screen.cols
  let colors := columns.map (screen.background row)
  let majority ← colors.find? fun color => (colors.filter (· == color)).length * 2 > columns.length
  let choices := [("Allow once", "allow-once"), ("Reject", "deny-once")]
  let classified ← choices.mapM fun (label, id) =>
    match text.splitOn label with
    | [before, _] =>
      let column := displayWidth before
      let color := screen.background row column
      if screen.span row before label (·.background == color) then
        some (if color == majority then none else some id) else none
    | _ => none
  unique? (classified.filterMap id)

private def opencodePermission (screen : Screen) (lines : Array LogicalLine) (compact : Bool) : Option RuleMatch := do
  guard (screen.alternate != some true)
  guard (!compact || screen.painted ≥ 36)
  let margin := if compact then "" else "  "
  let controls := if compact then "pgup/pgdn scroll" else "⇆ select  enter confirm  esc reject"
  let id := if compact then "opencode-shell-permission-compact" else "opencode-shell-permission"
  matchRegion .opencode screen lines id (· == margin ++ "△ Permission required")
    (·.endsWith controls) 24 false (fun top rows => do
      let heading := margin ++ (if compact then "# Shell command" else " # Shell command")
      let boxStart :: boxedRows := rows.dropWhile (!·.startsWith heading) | none
      guard ((rows.filter (·.startsWith heading)).length == 1)
      guard ((removeBox boxStart).any (· == heading))
      let command :: after := boxedRows.dropWhile (fun text => text.trimAscii.toString == "█") | none
      let first ← stripStart command (margin ++ "$ ") >>= removeBox
      guard (!first.isEmpty && !first.toList.head?.any whitespace)
      let tail := after.takeWhile fun s =>
        s.endsWith "█" && (stripStart s margin).any (fun op => !op.isEmpty && op != "█" &&
          !op.toList.head?.any whitespace)
      let rest ← tail.mapM fun s => stripStart s margin >>= removeBox
      let padding := fun (s : String) => s.isEmpty || (s.trimAscii.toString == "█")
      let choiceRow :: endRows := (after.drop tail.length).dropWhile padding | none
      let basic := margin ++ " Allow once   "
      let controlTail ← stripStart choiceRow (basic ++ "Reject") <|>
        stripStart choiceRow (basic ++ "Always allow   Reject")
      if controlTail.isEmpty then
        guard ((endRows.dropWhile (·.isEmpty)) == [margin ++ controls])
      else
        guard (controlTail.startsWith " " && controlTail.trimAscii.toString == controls && endRows.isEmpty)
      let choiceIndex := ((lines.toList.filter fun line => top ≤ line.top && line.text == choiceRow).head?).map (·.top)
      return (some (String.intercalate "\n" (first :: rest)), ["Allow once", "Reject"],
        choiceIndex >>= (opencodeChoiceFocus screen · choiceRow)))

private def opencodeContinuation (screen : Screen) (lines : Array LogicalLine) (compact : Bool) : Option RuleMatch := do
  guard (screen.alternate != some true)
  guard (!compact || screen.painted ≥ 36)
  let margin := if compact then "" else "  "
  let heading := margin ++ "△ Reject permission"
  let prompt := margin ++ "Tell OpenCode what to do differently"
  let ending := if compact then "enter reject esc back" else "  enter confirm  esc cancel"
  let id := if compact then "opencode-reject-reason-compact" else "opencode-reject-reason"
  matchRegion .opencode screen lines id (· == heading) (·.endsWith ending) 24 false (fun _ rows => do
    let contents := rows.filter (!·.isEmpty)
    guard (if compact then contents == [heading, prompt, ending]
      else contents == [heading, prompt, prompt, ending] ||
        (match contents with
         | [a, b, c] => a == heading && b == prompt && c.endsWith ending &&
             (stripStart ((c.dropEnd ending.length).toString) prompt).any (fun gap => gap.toList.all (· == ' '))
         | _ => false))
    return (none, [], none))

def interactionMatches (backend : Backend) (screen : Screen) : List RuleMatch :=
  let lines := (screen.logicalLines (backend == .claude)).map fun line => { line with text := stripRight line.text }
  match backend with
  | .claude => claudeBash screen lines ++ claudeFiles screen lines ++ claudeQuestions screen lines
  | .codex => (codexInteraction screen lines).toList
  | .opencode => [opencodePermission screen lines false, opencodePermission screen lines true,
      opencodeContinuation screen lines false, opencodeContinuation screen lines true].filterMap id

attribute [spec_entry] interactionMatches

end Detector

attribute [guide_entry] Detector.interactionMatches
