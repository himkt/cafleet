import Spec.Backend
import Spec.Formatting
import Spec.Layout
import Spec.Multiplexer.Lock
import Spec.Multiplexer.Process
import Spec.Multiplexer.Reply

namespace Multiplexer

open Backend (orError trim)

abbrev Kind := Layout.Multiplexer

def token : Kind → String
  | .tmux => "tmux"
  | .herdr => "herdr"

def recorded (name : String) : Except String Kind :=
  match name with
  | "tmux" => .ok .tmux
  | "herdr" => .ok .herdr
  | value => .error s!"unsupported recorded multiplexer backend '{value}'"

def detect (herdrEnv tmux : Option String) : Except String Kind :=
  match herdrEnv.any (!·.isEmpty), tmux.any (!·.isEmpty) with
  | true, true => .error "ambiguous multiplexer environment: both HERDR_ENV and TMUX are set; unset the one that does not belong to this session"
  | true, false => .ok .herdr
  | false, true => .ok .tmux
  | false, false => .error "no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session"

structure Server where
  kind : Kind
  selector : String
  deriving DecidableEq, Repr

def Server.argv (server : Server) (args : List String) : List String :=
  [token server.kind, (if server.kind == .tmux then "-S" else "--session"), server.selector] ++ args

structure Context where
  session : String
  window : String
  pane : String
  deriving DecidableEq, Repr

inductive HostResult where
  | binaryNotFound (cause : String)
  | notStarted (cause : String)
  | timedOut (cleanup : List String)
  | failed (stderr : ByteArray) (cleanup : List String)
  | succeeded (stdout : ByteArray)

inductive PaneCleanup where
  | unknown
  | closed
  | closeFailed (pane detail : String)
  | restorationFailed (pane detail : String)
  deriving BEq, Repr

structure Error where
  message : String
  started : Bool := false
  cleanup : Option PaneCleanup := none
  stderr : List String := []
  deriving BEq, Repr

def Error.render (error : Error) : String :=
  error.message ++ match error.cleanup with
    | none | some .closed => ""
    | some .unknown => "\npane ID unknown; pane cleanup unconfirmed"
    | some (.closeFailed pane detail) => s!"\ncleanup failed for pane {pane}: {detail}"
    | some (.restorationFailed pane detail) =>
      s!"\npane {pane} was closed; layout restoration failed: {detail}"

structure Request where
  argv : List String
  deadline : Option Nat
  nullStdin : Bool := true
  deriving BEq, Repr

def interpret (kind : Kind) (request : Request) (now : Nat) (outcome : HostResult) :
    Except Error String :=
  let name := token kind
  let words := String.intercalate " " request.argv
  if request.deadline.any (· ≤ now) then
    .error { message := s!"{name} command was not started: command deadline expired before launch: {words}" }
  else match outcome with
    | .binaryNotFound cause => .error { message := s!"{name} binary not found: {cause}" }
    | .notStarted cause => .error { message := s!"{name} command was not started: {cause}: {words}" }
    | .timedOut cleanup =>
      .error {
        message := s!"{name} command timed out at the pane input deadline: {words}"
        started := true
        stderr := cleanup }
    | .failed stderr cleanup =>
      let detail := String.intercalate "\n" (trim (String.fromUTF8Lossy stderr) :: cleanup)
      .error { message := s!"{name} command failed: {words}\nstderr: {detail}", started := true }
    | .succeeded stdout => .ok (String.fromUTF8Lossy stdout)

def physicalCwd (result : Except String (String × ByteArray)) : Except String String := do
  let (displayPath, bytes) ← result.mapError fun cause =>
    s!"cannot resolve the working directory for pane spawn: {cause}"
  orError (String.fromUTF8? bytes)
    s!"cannot resolve the working directory for pane spawn: {displayPath} is not valid UTF-8"

private def hex (n : Nat) : Char :=
  Char.ofNat (if n < 10 then 48 + n else 87 + n)

private def hexDigits : Nat → Nat → List Char
  | 0, _ => []
  | fuel + 1, n =>
    if n < 16 then [hex n] else hexDigits fuel (n / 16) ++ [hex (n % 16)]

def quoted (input : String) (escapeExtra : Char → Bool) : String :=
  "\"" ++ String.join (input.toList.map fun c =>
    match c with
    | '"' => "\\\""
    | '\\' => "\\\\"
    | '\t' => "\\t"
    | '\n' => "\\n"
    | '\r' => "\\r"
    | '\x00' => "\\0"
    | other =>
      let n := other.toNat
      if n < 32 || (127 ≤ n && n ≤ 159) ||
          (other != ' ' && Backend.whitespace other) || escapeExtra other
      then "\\u{" ++ String.ofList (hexDigits 6 n) ++ "}"
      else String.singleton other) ++ "\""

private def splitPrefix (value : String) (count : Nat) : List String :=
  let parts := value.splitOn "|"
  if parts.length ≤ count then [] else
    parts.take count ++ [String.intercalate "|" (parts.drop count)]

private def unexpectedTmux (operation raw : String) (extra : Char → Bool) : String :=
  s!"unexpected tmux {operation} output: {quoted raw extra}"

private def positiveInt (raw : String) : Option Nat := do
  let raw := if raw.startsWith "+" then (raw.drop 1).toString else raw
  let n ← raw.toNat?
  guard (n > 0 && n < 2 ^ 63)
  return n

def paneContextArgs (server : Server) (pane : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["display-message", "-p", "-t", pane, "#{session_name}|#{window_id}|#{pane_id}"]
    | .herdr => ["pane", "current", "--pane", pane])

def paneProcessArgs (server : Server) (pane : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["display-message", "-p", "-t", pane, "#{pane_id}|#{pane_pid}"]
    | .herdr => ["pane", "process-info", "--pane", pane])

def tmuxContext (pane raw : String) (extra : Char → Bool) : Except String (Option Context) :=
  match splitPrefix (trim raw) 2 with
  | [session, window, echoed] =>
    .ok (if session.isEmpty || window.isEmpty || echoed.isEmpty || echoed != pane then none
      else some ⟨session, window, echoed⟩)
  | _ => .error (unexpectedTmux "display-message" raw extra)

def tmuxPanePid (pane raw : String) (extra : Char → Bool) : Except String (Option Nat) :=
  match splitPrefix (trim raw) 1 with
  | [echoed, pid] =>
    if echoed.isEmpty || echoed != pane then .ok none
    else (orError (positiveInt pid) (unexpectedTmux "display-message" raw extra)).map some
  | _ => .error (unexpectedTmux "display-message" raw extra)

def windowNameArgs (server : Server) (window : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["display-message", "-p", "-t", window, "#{window_id}|#{window_name}"]
    | .herdr => ["tab", "get", window])

def tmuxWindowName (window raw : String) (extra : Char → Bool) : Except String String :=
  let error := unexpectedTmux "display-message" raw extra
  if raw.endsWith "\n" then
    match splitPrefix (raw.dropEnd 1).toString 1 with
    | [echoed, name] => if echoed == window then .ok name else .error error
    | _ => .error error
  else .error error

def tmuxSocketFromEnv (value : String) : Option String :=
  let fields := value.splitOn ","
  if value.isEmpty then none
  else some (String.intercalate "," (fields.take (max 1 (fields.length - 2))))

def tmuxDiscoveryArgv : List String := ["env", "-u", "TMUX", "tmux", "display-message", "-p", "#{socket_path}"]

def tmuxSocketReply (result : HostResult) : Except Error String :=
  let missing : Error := { message := "no tmux server found; start cafleet launch from the intended Director pane" }
  match result with
  | .failed _ _ => .error missing
  | other => do
    let raw ← interpret .tmux { argv := tmuxDiscoveryArgv, deadline := none } 0 other
    if (trim raw).isEmpty then throw missing else return trim raw

def shellQuote (word : String) : String :=
  if !word.isEmpty && word.toList.all (fun c =>
    ('0' ≤ c && c ≤ '9') || ('A' ≤ c && c ≤ 'Z') || ('a' ≤ c && c ≤ 'z') ||
    "_@%+=:,./-".contains c)
  then word else "'" ++ word.replace "'" "'\"'\"'" ++ "'"

def shellCommand (argv : List String) : String := String.intercalate " " (argv.map shellQuote)

def captureArgs (server : Server) (pane : String) (lines : Int) : Except String (List String) :=
  if lines ≤ 0 then .error s!"capture_pane: lines must be positive, got {lines}"
  else
    let depth := lines.toNat + 1000
    .ok (server.argv (match server.kind with
      | .tmux => ["capture-pane", "-p", "-e", "-t", pane, "-S", s!"-{depth}"]
      | .herdr => ["pane", "read", pane, "--format", "ansi", "--source", "recent-unwrapped",
          "--lines", toString depth]))

def captureWindow (raw : String) (lines : Nat) : String :=
  String.intercalate "\n" (((raw.splitOn "\n").reverse.dropWhile fun row =>
    (Formatting.stripCsi row).toList.all Backend.whitespace).take lines).reverse

inductive Key where
  | literal (char : Char)
  | named (tmux herdr : String)
  | fn (number : Nat)
  | ctrl (letter : Char)
  | shiftTab
  deriving BEq, Repr

private def keyNamed : List (String × String × String) :=
  [("space", "Space", "space"), ("escape", "Escape", "esc"), ("enter", "Enter", "enter"),
    ("tab", "Tab", "tab"), ("backspace", "BSpace", "backspace"), ("up", "Up", "up"),
    ("down", "Down", "down"), ("left", "Left", "left"), ("right", "Right", "right")]

def parseKey (value : String) : Option Key := do
  if let [c] := value.toList then
    if '!' ≤ c && c ≤ '~' then return .literal c
  let lower := value.toLower
  if let some (_, tmux, herdr) := keyNamed.find? (·.1 == lower) then return .named tmux herdr
  if lower == "shift+tab" then return .shiftTab
  if let ['c', 't', 'r', 'l', '+', c] := lower.toList then
    if 'a' ≤ c && c ≤ 'z' then return .ctrl c
  return .fn (← (List.range 12 |>.map (· + 1)).find? (fun n => lower == s!"f{n}"))

def parseKeys (values : List String) : Except String (List Key) := do
  unless 1 ≤ values.length && values.length ≤ 64 do
    throw "press requires between 1 and 64 keys"
  values.zipIdx.mapM fun (value, index) => do
    let pos := index + 1
    if value.utf8ByteSize > 32 then throw s!"press key at position {pos} exceeds 32 UTF-8 bytes"
    orError (parseKey value) s!"invalid press key at position {pos}: {Wire.quote value}"

def Key.arg (kind : Kind) : Key → String
  | .literal c =>
    if kind == .tmux then "0x" ++ String.ofList [hex (c.toNat / 16), hex (c.toNat % 16)]
    else match c with
      | '+' => "plus" | '-' => "minus" | ';' => "semicolon" | _ => String.singleton c
  | .named tmux herdr => if kind == .tmux then tmux else herdr
  | .fn n => if kind == .tmux then s!"F{n}" else s!"f{n}"
  | .ctrl c => if kind == .tmux then s!"C-{c}" else s!"ctrl+{c}"
  | .shiftTab => if kind == .tmux then "BTab" else "shift+tab"

def keyArgs (server : Server) (pane : String) (keys : List Key) : List String :=
  server.argv ((if server.kind == .tmux then ["send-keys", "-t", pane]
    else ["pane", "send-keys", pane]) ++ keys.map (Key.arg server.kind))

def keyTargetArgs (server : Server) (pane : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["display-message", "-p", "-t", pane, "#{pane_id}|#{window_id}|#{session_name}"]
    | .herdr => ["pane", "list"])

def checkTmuxKeyTarget (expected : Context) (raw : String) : Bool :=
  splitPrefix (trim raw) 2 == [expected.pane, expected.window, expected.session]

def checkKeyAck (kind : Kind) (stdout : String) : Except Error Unit :=
  if (trim stdout).isEmpty then .ok ()
  else .error { message := s!"{token kind} key acknowledgment was unreadable", started := true }

def closeArgs (server : Server) (pane : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["kill-pane", "-t", pane]
    | .herdr => ["pane", "close", pane])

def tmuxPaneGone (stderr : String) : Bool :=
  let folded := stderr.toLower
  (folded.splitOn "can't find pane").length > 1 || (folded.splitOn "no such pane").length > 1

structure Rect where
  x : Nat
  y : Nat
  width : Nat
  height : Nat
  deriving DecidableEq, Repr

structure LivePane where
  id : String
  rect : Rect
  deriving DecidableEq, Repr

structure LiveLayout where
  area : Rect
  panes : List LivePane
  residualRight : Bool := false
  deriving DecidableEq, Repr

structure ManagedWindow where
  session : String
  id : String
  name : String
  ordinal : Nat
  panes : List String
  director : Option String
  recovery : String
  deriving DecidableEq, Repr

inductive PaneTarget where
  | column (window : String) (anchor : String) (rightward : Bool)
  | newWindow (session name : String)
  deriving BEq, Repr

structure Resident where
  id : Int
  ordinal : Nat
  context : Context
  windowName : String
  deriving Repr

structure SlotPlacement where
  ordinal : Nat
  windowName : String
  target : PaneTarget
  advanceFrom : Option Nat
  managed : Option ManagedWindow
  side : Layout.Side
  deriving BEq, Repr

private def paneColumns (panes : List LivePane) : List (List LivePane) :=
  let keys := (panes.map fun pane => (pane.rect.x, pane.rect.width)).eraseDups
  (keys.mergeSort fun a b => a.1 ≤ b.1).map fun key =>
    (panes.filter fun pane => (pane.rect.x, pane.rect.width) == key).mergeSort
      fun a b => a.rect.y ≤ b.rect.y

private def positiveRect (rect : Rect) : Bool :=
  rect.width > 0 && rect.height > 0 && rect.x + rect.width < 2 ^ 63 && rect.y + rect.height < 2 ^ 63

private def stackFits (gap : Nat) (area : Rect) (panes : List LivePane) : Bool :=
  match panes with
  | [] => false
  | first :: _ =>
    first.rect.y == area.y && walk first.rect.y panes
where
  walk (top : Nat) : List LivePane → Bool
    | [] => false
    | [pane] => pane.rect.y == top && top + pane.rect.height == area.y + area.height
    | pane :: next :: rest =>
      pane.rect.y == top && walk (top + pane.rect.height + gap) (next :: rest)

def windowLayout (kind : Kind) (window : ManagedWindow) (layout : LiveLayout)
    (allowResidual : Bool := false) : Except String Layout.Window := do
  let ids := layout.panes.map (·.id)
  unless ids.eraseDups.length == ids.length && window.panes.eraseDups.length == window.panes.length &&
      window.panes.all ids.contains do
    throw "a registered pane is missing or duplicated in the live layout"
  let area := layout.area
  if ids.length != window.panes.length then
    return ⟨window.ordinal, window.id, window.name, area.height, [], [], true⟩
  unless positiveRect area && layout.panes.all (fun pane => positiveRect pane.rect) do
    throw "layout contains an empty area or pane"
  let gap := if kind == .tmux then 1 else 0
  let cols := paneColumns layout.panes
  unless cols.all (stackFits gap area) do
    throw "panes do not form full-height stacks"
  let (left, right) ← match cols with
    | (first :: rest) :: [] => do
      let full := first.rect.x == area.x && first.rect.width == area.width
      let residual := kind == .herdr && allowResidual && layout.residualRight &&
        rest.isEmpty && first.rect.x == area.x && first.rect.width < area.width
      unless (full && !layout.residualRight) || residual do
        throw "the sole stack does not fill the window"
      pure (first :: rest, [])
    | (first :: rest) :: (next :: others) :: [] => do
      unless !layout.residualRight && first.rect.x == area.x &&
          next.rect.x == first.rect.x + first.rect.width + gap &&
          next.rect.x + next.rect.width == area.x + area.width do
        throw "the two stacks do not fill the window"
      pure (first :: rest, next :: others)
    | _ => throw "layout must contain one or two stacks"
  let left := left.map (·.id)
  let right := right.map (·.id)
  if let some director := window.director then
    unless left == [director] do
      throw "the Director must occupy the sole pane in the left stack"
  return ⟨window.ordinal, window.id, window.name, area.height, left, right, false⟩

private def windowError (window : ManagedWindow) (cause : String) : String :=
  s!"window {window.name} (ordinal {window.ordinal}, ID {window.id}): {cause}. {window.recovery}"

private def checkContext (window : ManagedWindow) (pane : String) (actual : Option Context) :
    Except String Unit := do
  unless actual == some ⟨window.session, window.id, pane⟩ do
    throw s!"registered pane {pane} is missing or changed"

private def splitTarget (window : Layout.Window) (side : Layout.Side) : Except String PaneTarget := do
  if let some pane := (window.residents side).getLast? then
    return .column window.windowId pane false
  match side, window.left with
  | .right, [pane] => return .column window.windowId pane true
  | _, _ => throw "opening a right column requires a sole left pane"

def finishPlacement (fleet : Int) (server : Server) (director : Context)
    (lastOrdinal : Nat) (planning : List (ManagedWindow × Except String Layout.Window)) :
    Except String SlotPlacement := do
  match Layout.chooseSlot fleet lastOrdinal server.kind (planning.map Prod.snd) with
  | .error (.windowRead cause) => throw cause
  | .error .missingDirector => throw "fleet layout is missing its Director window"
  | .error (.invalidOrdinal _ n) => throw s!"fleet layout encountered an invalid window ordinal {n}"
  | .error (.staleLastOrdinal stored observed) =>
    throw s!"fleet layout observed window ordinal {observed} beyond stored ordinal {stored}"
  | .ok (.newWindow ordinal name _) =>
    return ⟨ordinal, name, .newWindow director.session name, some lastOrdinal, none, .left⟩
  | .ok (.existing window side) =>
    let managed ← orError (planning.find? (fun entry => entry.1.ordinal == window.ordinal))
      "selected window has no registered placement"
    return ⟨window.ordinal, window.windowName, ← splitTarget window side, none, some managed.1, side⟩

theorem finishPlacement_fresh
    (placed : finishPlacement fleet server director lastOrdinal planning = .ok placement)
    (advances : placement.advanceFrom.isSome = true) :
    placement.advanceFrom = some lastOrdinal ∧ placement.ordinal = lastOrdinal + 1 ∧
      ∀ window, Except.ok window ∈ planning.map Prod.snd → window.ordinal < placement.ordinal := by
  unfold finishPlacement at placed
  split at placed
  next cause readError => cases placed
  next missing => cases placed
  next expected observed invalid => cases placed
  next stored observed stale => cases placed
  next ordinal name side selected =>
    cases placed
    exact ⟨rfl, Layout.chooseSlot_fresh selected⟩
  next window side selected =>
    clear selected
    cases found : (orError (planning.find? fun entry => entry.1.ordinal == window.ordinal)
        "selected window has no registered placement") with
    | error cause =>
      rw [found] at placed
      cases placed
    | ok managed =>
      rw [found] at placed
      change (do
        let target ← splitTarget window side
        pure (SlotPlacement.mk window.ordinal window.windowName target none (some managed.1) side)) =
          .ok placement at placed
      cases target : splitTarget window side with
      | error cause =>
        rw [target] at placed
        cases placed
      | ok picked =>
        rw [target] at placed
        cases placed
        cases advances

def choosePlacement (fleet : Int) (server : Server) (director : Context) (directorName : String)
    (lastOrdinal : Nat) (residents : List Resident)
    (readLayout : String → List String → Except String LiveLayout)
    (readContext : String → Except String (Option Context)) (database : Option String := none) :
    Except String SlotPlacement := do
  let ordinals := (0 :: residents.map (·.ordinal)).mergeSort.eraseDups
  let planning ← ordinals.mapM fun n => do
    let occupants := residents.filter (·.ordinal == n)
    let anchor := if n == 0 then some (director, directorName)
      else occupants.head?.map fun resident => (resident.context, resident.windowName)
    let (expected, name) ← orError anchor s!"missing concrete placement for overflow ordinal {n}"
    let root := if n == 0 then some director.pane else none
    let ids := root.toList ++ occupants.map (·.context.pane)
    let affected := String.intercalate ", " (occupants.map (toString ∘ Resident.id))
    let command := "cafleet member delete MEMBER_ID" ++ Formatting.databaseOption database
    let recovery := if occupants.isEmpty then "Restore the registered Director pane and retry"
      else s!"Restore supported geometry or use '{command}' for missing members ({affected}), then retry"
    let window : ManagedWindow := ⟨director.session, expected.window, name, n, ids, root, recovery⟩
    let contents : Except String Layout.Window := do
      unless ids.eraseDups.length == ids.length &&
          occupants.all (fun member => member.context.session == window.session &&
            member.context.window == window.id) do
        throw "registered panes disagree on their window or session"
      for pane in ids do
        checkContext window pane (← readContext pane)
      windowLayout server.kind window (← readLayout window.id ids)
    return (window, contents.mapError (windowError window))
  finishPlacement fleet server director lastOrdinal planning

def tmuxCreateArgs (server : Server) (target : PaneTarget) (cwd : String)
    (command : List String) : Except String (List String) := do
  let args ← match target with
    | .column _ pane rightward =>
      if rightward then .ok ["split-window", "-h", "-f", "-l", "50%", "-d", "-t", pane]
      else .ok ["split-window", "-v", "-d", "-t", pane]
    | .newWindow session name =>
      .ok ["new-window", "-d", "-t", session ++ ":", "-n", name, "-c", cwd]
  let format := match target with
    | .column .. => "#{pane_id}" | .newWindow .. => "#{window_id}|#{pane_id}"
  return server.argv (args ++ ["-P", "-F", format] ++ command)

private def tmuxId (prefixChar : Char) (value : String) : Bool :=
  value.startsWith (String.singleton prefixChar) && ((value.drop 1).toString.toNat?).isSome

def tmuxCreated (target : PaneTarget) (raw : String) (extra : Char → Bool) :
    Except String (String × String) :=
  match target with
  | .column window .. =>
    let pane := trim raw
    if tmuxId '%' pane then .ok (pane, window) else .error (unexpectedTmux "split-window" raw extra)
  | .newWindow .. =>
    match splitPrefix (trim raw) 1 with
    | [window, pane] =>
      if tmuxId '@' window && tmuxId '%' pane then .ok (pane, window)
      else .error (unexpectedTmux "new-window" raw extra)
    | _ => .error (unexpectedTmux "new-window" raw extra)

def paneName (id : Int) (name : String) : String := s!"{id} - {name}"

def namePaneArgs (server : Server) (pane name : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["select-pane", "-t", pane, "-T", name]
    | .herdr => ["pane", "rename", pane, name])

def tmuxListPanes (server : Server) (window : String) : List String :=
  server.argv ["list-panes", "-t", window, "-F",
    "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}"]

private def stripLineEndings : List String → List String
  | [] => []
  | [last] => [last]
  | line :: rest =>
    (if line.endsWith "\r" then (line.dropEnd 1).toString else line) :: stripLineEndings rest

def tmuxLayout (raw : String) (extra : Char → Bool) : Except String LiveLayout := do
  let error := unexpectedTmux "list-panes" raw extra
  let lines := stripLineEndings (raw.splitOn "\n")
  let lines := if raw.endsWith "\n" then lines.dropLast else lines
  let rows ← lines.mapM fun line => do
    let [pane, x, y, width, height, windowHeight] := line.splitOn "|" | throw error
    unless tmuxId '%' pane do throw error
    let rect : Rect := ⟨← orError x.toNat? error, ← orError y.toNat? error,
      ← orError (positiveInt width) error, ← orError (positiveInt height) error⟩
    unless positiveRect rect do throw error
    let live : LivePane := ⟨pane, rect⟩
    return (live, ← orError (positiveInt windowHeight) error)
  let first ← orError rows.head? error
  unless rows.all (fun row => row.2 == first.2) do throw error
  let panes := rows.map Prod.fst
  let width := panes.foldl (fun bound p => max bound (p.rect.x + p.rect.width)) 0
  return ⟨⟨0, 0, width, first.2⟩, panes, false⟩

def tmuxEqualize (server : Server) (columns : List (List String)) : List (List String) :=
  columns.filterMap fun column =>
    match column with
    | pane :: _ :: _ => some (server.argv ["select-layout", "-E", "-t", pane])
    | _ => none

def creationError (error : Error) : Error :=
  if error.started then { error with cleanup := some .unknown } else error

def ownedRunError (pane : String) (original : Error)
    (closed : Except Error (Option Error)) : Error :=
  { original with cleanup := some (match closed with
    | .ok none => .closed
    | .ok (some cause) => .restorationFailed pane cause.render
    | .error cause => .closeFailed pane cause.render) }

attribute [spec_entry] recorded detect Server.argv Error.render interpret physicalCwd
  quoted paneContextArgs paneProcessArgs tmuxContext tmuxPanePid windowNameArgs
  tmuxWindowName tmuxSocketFromEnv
  tmuxDiscoveryArgv tmuxSocketReply shellCommand captureArgs captureWindow parseKeys keyArgs
  keyTargetArgs checkTmuxKeyTarget checkKeyAck closeArgs tmuxPaneGone windowLayout
  finishPlacement finishPlacement_fresh choosePlacement
  tmuxCreateArgs tmuxCreated paneName namePaneArgs tmuxListPanes tmuxLayout tmuxEqualize creationError ownedRunError

namespace Herdr

open Reply (Value)

def envelope (raw : String) (extra : Char → Bool) : Except String Value := do
  let value ← orError (Reply.parse raw) s!"herdr returned non-JSON output: {quoted raw extra}"
  match value.field "result" with
  | some (.object fields) => return .object fields
  | _ => throw s!"herdr output missing 'result' object: {quoted raw extra}"

def errorCode (raw : String) : Option String := do
  let root ← Reply.parse raw
  (← root.path ["error", "code"]).text

private def missing (context key : String) : String := s!"herdr {context} missing '{key}' field"

private def textAt (value : Value) (context : String) (path : List String) (key : String) :
    Except String String :=
  orError ((value.path (path ++ [key])).bind Value.text) (missing context key)

private def arrayAt (value : Value) (context : String) (path : List String) (key : String) :
    Except String (List Value) :=
  orError ((value.path (path ++ [key])).bind Value.items) (missing context key)

def paneContext (expected : String) (result : Value) : Except String Context := do
  let read := fun key => do
    let value ← textAt result "pane current" ["pane"] key
    if (trim value).isEmpty then throw s!"pane current returned blank {key}" else return value
  let pane ← read "pane_id"
  unless pane == expected do throw "pane current returned a different pane ID"
  return ⟨← read "workspace_id", ← read "tab_id", pane⟩

def panePid (result : Value) : Except String Int :=
  orError ((result.path ["process_info", "shell_pid"]).bind Value.int64)
    (missing "pane process-info" "shell_pid")

def windowName (expected : String) (result : Value) (extra : Char → Bool) : Except String String := do
  let actual ← textAt result "tab get" ["tab"] "tab_id"
  unless actual == expected do
    throw s!"herdr tab get returned tab {quoted actual extra}, expected {quoted expected extra}"
  textAt result "tab get" ["tab"] "label"

def keyTarget (expected : Context) (result : Value) : Except String Unit := do
  let panes ← arrayAt result "pane list" [] "panes"
  let mut count := 0
  for pane in panes do
    let id ← textAt pane "pane list" [] "pane_id"
    let workspace ← textAt pane "pane list" [] "workspace_id"
    let tab ← textAt pane "pane list" [] "tab_id"
    if id == expected.pane then
      unless workspace == expected.session && tab == expected.window do
        throw "press target context does not match the recorded placement"
      count := count + 1
  unless count == 1 do
    throw "press target context does not match the recorded placement"

def sessionName (explicit socket : Option String) (listReply : String) (extra : Char → Bool) :
    Except String String := do
  if let some name := explicit.filter (!·.isEmpty) then return name
  let some socket := socket.filter (!·.isEmpty) | return "default"
  let result ← orError (Reply.parse listReply) s!"herdr session list returned non-JSON output: {quoted listReply extra}"
  let sessions ← arrayAt result "session list" [] "sessions"
  let matched := sessions.find? fun session =>
    (session.field "socket_path").bind Value.text == some socket
  let some session := matched | return "default"
  match (session.field "name").bind Value.text with
  | some name =>
    if !(trim name).isEmpty then return name
    else throw "herdr session list returned an invalid session name"
  | none => throw "herdr session list returned an invalid session name"

def layoutArgs (server : Server) (anchor : String) : List String :=
  server.argv ["pane", "layout", "--pane", anchor]

def runArgs (server : Server) (pane : String) (native : List String) : List String :=
  server.argv ["pane", "run", pane, shellCommand native]

private def layoutArrays (result : Value) : Except String (List Value × List Value) := do
  let panes ← arrayAt result "pane layout" ["layout"] "panes"
  let splits ← arrayAt result "pane layout" ["layout"] "splits"
  return (panes, splits)

private def floatAt (value : Value) (path : List String) (key : String) : Except String Float :=
  orError ((value.path (path ++ [key])).bind Value.float) (missing "pane layout" key)

private def rectAt (value : Value) (path : List String) : Except String Rect := do
  let read := fun key => do
    let n ← orError ((value.path (path ++ [key])).bind Value.int64) (missing "pane layout" key)
    if n < 0 then throw s!"herdr pane layout returned a negative {key}"
    return n.toNat
  let rect : Rect := ⟨← read "x", ← read "y", ← read "width", ← read "height"⟩
  unless positiveRect rect do throw "herdr pane layout returned an empty rectangle"
  return rect

def layoutContext (window : ManagedWindow) (result : Value) : Except String Unit := do
  let workspace ← textAt result "pane layout" ["layout"] "workspace_id"
  let tab ← textAt result "pane layout" ["layout"] "tab_id"
  let zoomed := match result.path ["layout", "zoomed"] with
    | some (.bool true) => true
    | _ => false
  if workspace != window.session || tab != window.id || zoomed then
    throw "herdr returned a different or zoomed layout"

def liveLayout (result : Value) : Except String LiveLayout := do
  let area ← rectAt result ["layout", "area"]
  let (panes, splits) ← layoutArrays result
  let parsed ← panes.mapM fun pane => do
    let id ← textAt pane "pane layout" [] "pane_id"
    unless !(trim id).isEmpty do throw "herdr pane layout returned a blank pane ID"
    return (⟨id, ← rectAt pane ["rect"]⟩ : LivePane)
  let residual := match parsed, splits with
    | [_], [split] => (split.field "direction").bind Value.text == some "right"
    | _, _ => false
  return ⟨area, parsed, residual⟩

structure CreatePlan where
  argv : List String
  priorWindow : Option String
  deriving BEq, Repr

def createPlan (server : Server) (target : PaneTarget) (cwd : String) : CreatePlan :=
  match target with
  | .newWindow session name =>
    ⟨server.argv ["tab", "create", "--workspace", session, "--cwd", cwd,
      "--label", name, "--no-focus"], none⟩
  | .column window pane rightward =>
    ⟨server.argv ["pane", "split", pane, "--direction", if rightward then "right" else "down",
      "--no-focus", "--cwd", cwd], some window⟩

def created (plan : CreatePlan) (result : Value) : Except String (String × String) := do
  let (context, path, window) ←
    (match plan.priorWindow with
    | some window => pure ("pane split", ["pane"], window)
    | none => do
      let window ← textAt result "tab create" ["tab"] "tab_id"
      return ("tab create", ["root_pane"], window) : Except String (String × List String × String))
  let pane ← textAt result context path "pane_id"
  if (trim pane).isEmpty then throw s!"herdr {context} returned an empty pane ID"
  if (trim window).isEmpty then throw s!"herdr {context} returned an empty tab ID"
  return (pane, window)

def createdContext (plan : CreatePlan) (result : Value) (session window : String) :
    Except String Bool := do
  let field := if plan.priorWindow.isSome then "pane" else "root_pane"
  match result.path [field, "workspace_id"], result.path [field, "tab_id"] with
  | none, none => return false
  | some (.string workspace), some (.string tab) =>
    if workspace == session && tab == window then return true
    else throw "herdr creation reply returned a pane outside the requested window"
  | _, _ => throw "herdr creation reply has incomplete pane context"

private def deltaScaled (goal ratio : Float) : Float := ((goal - ratio) * 10000.0).round

private def resize (server : Server) (pane direction : String) (delta : Float) :
    Except String (List String) := do
  let amount ← orError (Reply.shortestFloat (delta.abs / 10000.0) true)
    "herdr pane resize amount is outside finite binary64"
  return server.argv ["pane", "resize", "--pane", pane, "--direction", direction, "--amount", amount]

private structure Split where
  rect : Rect
  down : Bool
  ratio : Float

private def readSplit (value : Value) : Except String Split := do
  let rect ← rectAt value ["rect"]
  let direction ← textAt value "pane layout" [] "direction"
  unless direction == "down" || direction == "right" do throw "herdr split direction is unsupported"
  let ratio ← floatAt value [] "ratio"
  unless 0 < ratio && ratio ≤ 1 do throw "herdr split ratio is unsupported"
  return ⟨rect, direction == "down", ratio⟩

private def equalizeStack (server : Server) (splits : List Split) :
    Nat → List LivePane → Except String (List (List String))
  | _, [] | _, [_] => .ok []
  | 0, _ => .error "herdr split tree exceeds the live pane count"
  | fuel + 1, panes@(first :: _ :: _) => do
    let last ← orError panes.getLast? "herdr stack is empty"
    let bounds := {first.rect with height := last.rect.y + last.rect.height - first.rect.y}
    let [root] := splits.filter (fun split => split.down && split.rect == bounds) |
      throw "herdr split tree does not match the live stack"
    let separator := bounds.y.toFloat + bounds.height.toFloat * root.ratio
    let candidates := (panes.zipIdx).drop 1
    let distance := fun (candidate : LivePane × Nat) =>
      (candidate.1.rect.y.toFloat - separator).abs
    let middle ← orError (candidates.mergeSort (fun a b => distance a ≤ distance b)).head?
      "herdr stack has no separator"
    unless distance middle ≤ 1.0 do throw "herdr split ratio does not match the live stack"
    let delta := deltaScaled (middle.2.toFloat / panes.length.toFloat) root.ratio
    let current ← if delta.abs ≥ 10.0 then do
      let index := if delta > 0 then middle.2 - 1 else middle.2
      let adjacent ← orError panes[index]? "herdr split has no adjacent pane"
      return [← resize server adjacent.id (if delta > 0 then "down" else "up") delta]
    else pure []
    let top ← equalizeStack server splits fuel (panes.take middle.2)
    let bottom ← equalizeStack server splits fuel (panes.drop middle.2)
    return current ++ top ++ bottom

def equalize (server : Server) (layout : LiveLayout) (result : Value) (anchor : Option String := none) :
    Except String (List (List String)) := do
  let (_, rawSplits) ← layoutArrays result
  let splits ← rawSplits.mapM readSplit
  let stacks := paneColumns layout.panes
  let horizontal := splits.filter (!·.down)
  let supported := match stacks, horizontal with
    | [_], [] => true
    | (left :: _) :: _ :: [], [root] =>
      let expected := layout.area.x.toFloat + layout.area.width.toFloat * root.ratio
      root.rect == layout.area && ((left.rect.x + left.rect.width).toFloat - expected).abs ≤ 1.0
    | _, _ => false
  unless supported && splits.length + 1 == layout.panes.length do
    throw "herdr split tree does not form independent stacks"
  let mut commands := []
  for stack in stacks do
    let stackCommands ← equalizeStack server splits stack.length stack
    if anchor.all (fun selected => stack.any (·.id == selected)) then
      commands := commands ++ stackCommands
  return commands

def restore (server : Server) (layout : LiveLayout) (result : Value) :
    Except String (List String) := do
  let (_, splits) ← layoutArrays result
  let ([pane], [rawSplit]) := (layout.panes, splits) |
    throw "herdr residual split must have exactly one pane"
  let split ← readSplit rawSplit
  let expected := layout.area.x.toFloat + layout.area.width.toFloat * split.ratio
  unless !split.down && split.rect == layout.area &&
      ((pane.rect.x + pane.rect.width).toFloat - expected).abs ≤ 1.0 do
    throw "herdr residual split does not match the live pane"
  let delta := deltaScaled 1.0 split.ratio
  unless delta > 0.0 do throw "herdr residual split cannot grow to full width"
  resize server pane.id "right" delta

def verifyEmptyTab (tab : String) (result : Value) : Except String Unit := do
  let panes ← arrayAt result "pane list" [] "panes"
  for pane in panes do
    if (← textAt pane "pane list" [] "tab_id") == tab then
      throw "window has unrelated panes"

attribute [spec_entry] envelope errorCode paneContext panePid windowName keyTarget sessionName
  layoutContext liveLayout createPlan created createdContext equalize restore

end Herdr


inductive HostResponse where
  | aggregate (result : HostResult)
  | raw (evidence : Process.Evidence)

structure HostObservation where
  request : Request
  finishedAt : Nat
  response : HostResponse

structure HostTrace where
  now : Nat
  remaining : List HostObservation
  requests : List Request := []
  subprocessRequests : List (Request × List Process.Request) := []
  diagnostics : List String := []
  invalid : Option String := none

abbrev Operation := ExceptT Error (StateM HostTrace)

private def liftResult (result : Except String α) : Operation α :=
  match result with
  | .ok value => pure value
  | .error cause => throw { message := cause }

def runOperation (start : Nat) (observations : List HostObservation) (operation : Operation α) :
    Except String (Except Error α × HostTrace) :=
  let (result, trace) := operation.run.run { now := start, remaining := observations }
  match trace.invalid, trace.remaining with
  | some cause, _ => .error cause
  | none, _ :: _ => .error "multiplexer observations contain an unused response"
  | none, [] => .ok (result, trace)

private def hostResult : Process.Outcome → HostResult
  | .binaryNotFound cause => .binaryNotFound cause
  | .notStarted cause => .notStarted cause
  | .timeout _ diagnostics => .timedOut diagnostics
  | .ioFailure cause diagnostics => .failed cause.toUTF8 diagnostics
  | .exited true _ stdout _ => .succeeded stdout
  | .exited false _ _ stderr => .failed stderr []

def probeProcess (agent : Backend.Agent) (started remaining : Nat) (evidence : Process.Evidence) :
    Except String (Except String String × List Process.Request) := do
  let (raw, requests) ← Process.evaluate started (some (started + Backend.probeBudget remaining))
    (some 4096) evidence
  let outcome := match raw with
    | .binaryNotFound cause | .notStarted cause => Backend.ProbeResult.notStarted cause
    | .timeout true _ => .pipesOpenAtDeadline
    | .timeout false _ => .runningAtDeadline
    | .ioFailure cause _ => .readFailed cause
    | .exited success status stdout stderr => .exited (if success then 0 else 1) status stdout stderr
  return (Backend.interpretProbe agent outcome, requests)

private def hostCall (deadline : Option Nat) (argv : List String) :
    Operation (Request × Nat × HostResult) := do
  let request : Request := { argv, deadline }
  let state ← get
  if deadline.any (· ≤ state.now) then
    return (request, state.now, .notStarted "command deadline expired before launch")
  let words := String.intercalate " " argv
  match state.remaining with
  | observed :: rest =>
    if observed.request == request && state.now ≤ observed.finishedAt then
      let interpreted : Except String (HostResult × List Process.Request) :=
        match observed.response with
        | .aggregate result => .ok (result, [])
        | .raw evidence => do
          if let .started _ samples _ := evidence then
            unless samples.all (·.monotonicMs ≤ observed.finishedAt) do
              throw "subprocess observation outlasts its reported host response"
          let (outcome, effects) ← Process.evaluate state.now deadline none evidence
          return (hostResult outcome, effects)
      match interpreted with
      | .ok (result, subprocess) =>
        set { state with
          now := observed.finishedAt, remaining := rest, requests := state.requests ++ [request],
          subprocessRequests := state.subprocessRequests ++ [(request, subprocess)] }
        return (request, state.now, result)
      | .error cause =>
        set { state with invalid := some (state.invalid.getD cause) }
        throw { message := cause }
    else
      let cause := s!"multiplexer response is not correlated with {words}"
      set { state with invalid := some (state.invalid.getD cause) }
      throw { message := cause }
  | [] =>
    let cause := s!"no multiplexer response for {words}"
    set { state with invalid := some (state.invalid.getD cause) }
    throw { message := cause }

private def renderedCall (server : Server) (call : Request × Nat × HostResult) : Operation String := do
  let (request, now, result) := call
  match interpret server.kind request now result with
  | .ok stdout => return stdout
  | .error error =>
    modify fun trace => { trace with diagnostics := trace.diagnostics ++ error.stderr }
    throw error

private def command (server : Server) (deadline : Option Nat) (argv : List String) :
    Operation String := do
  renderedCall server (← hostCall deadline argv)

private def jsonCommand (server : Server) (deadline : Option Nat) (argv : List String)
    (extra : Char → Bool) : Operation Reply.Value := do
  liftResult (Herdr.envelope (← command server deadline argv) extra)

private def bestEffort (diagnostic : Option String) (operation : Operation Unit) : Operation Unit := do
  try operation catch error =>
    if let some prefixText := diagnostic then
      modify fun trace => { trace with diagnostics := trace.diagnostics ++ [prefixText ++ error.render] }

private def isMissingPane (server : Server) : HostResult → Bool
  | .failed stderr _ =>
    let text := String.fromUTF8Lossy stderr
    if server.kind == .tmux then tmuxPaneGone text else Herdr.errorCode text == some "pane_not_found"
  | _ => false

def readPaneContext (server : Server) (deadline : Option Nat) (pane : String)
    (extra : Char → Bool) : Operation (Option Context) := do
  let call ← hostCall deadline (paneContextArgs server pane)
  if isMissingPane server call.2.2 then return none
  let raw ← renderedCall server call
  if server.kind == .tmux then liftResult (tmuxContext pane raw extra)
  else return some (← liftResult (Herdr.envelope raw extra >>= Herdr.paneContext pane))

def readPanePid (server : Server) (deadline : Option Nat) (pane : String)
    (extra : Char → Bool) : Operation (Option Int) := do
  let call ← hostCall deadline (paneProcessArgs server pane)
  if server.kind == .herdr && isMissingPane server call.2.2 then return none
  let raw ← renderedCall server call
  if server.kind == .tmux then
    let pid ← liftResult (tmuxPanePid pane raw extra)
    return pid.map Int.ofNat
  else do
    let result ← liftResult (Herdr.envelope raw extra)
    return some (← liftResult (Herdr.panePid result))

private def readLayoutReply (server : Server) (deadline : Option Nat) (window : ManagedWindow)
    (extra : Char → Bool) : Operation (LiveLayout × Option Reply.Value) := do
  if server.kind == .tmux then
    let raw ← command server deadline (tmuxListPanes server window.id)
    return (← liftResult (tmuxLayout raw extra), none)
  let anchor ← liftResult (orError window.panes.head? "window has no registered pane anchor")
  let reply ← jsonCommand server deadline (Herdr.layoutArgs server anchor) extra
  liftResult (Herdr.layoutContext window reply)
  return (← liftResult (Herdr.liveLayout reply), some reply)

def readLayout (server : Server) (deadline : Option Nat) (window : ManagedWindow)
    (extra : Char → Bool) : Operation LiveLayout := do
  let (layout, reply) ← readLayoutReply server deadline window extra
  let verified ← liftResult (windowLayout server.kind window layout)
  if let some result := reply then
    unless verified.shared do
      let _ ← liftResult (Herdr.equalize server layout result)
  return layout

def readRegistrationContext (server : Server) (start : Nat) (context : Context)
    (extra : Char → Bool) : Operation (String × Option Context) := do
  let deadline := some (start + 5000)
  let reply ← command server deadline (windowNameArgs server context.window)
  let actual ← if server.kind == .tmux then liftResult (tmuxWindowName context.window reply extra)
    else do
      let result ← liftResult (Herdr.envelope reply extra)
      liftResult (Herdr.windowName context.window result extra)
  let current ← readPaneContext server deadline context.pane extra
  return (actual, current)

def closePane (server : Server) (deadline : Option Nat) (pane : String) : Operation Unit := do
  let call ← hostCall deadline (closeArgs server pane)
  unless isMissingPane server call.2.2 do
    let _ ← renderedCall server call

def closeOwnedPane (server : Server) (deadline : Option Nat) (expected : Context)
    (extra : Char → Bool) : Operation Unit := do
  let actual ← readPaneContext server deadline expected.pane extra
  if let some current := actual then
    unless current == expected do
      throw {message := s!"pane {expected.pane} differs from its registered placement"}
    closePane server deadline expected.pane

private def runCommands (server : Server) (deadline : Option Nat)
    (commands : List (List String)) : Operation Unit := do
  for argv in commands do
    let _ ← command server deadline argv

private def withWindowError (window : ManagedWindow) (operation : Operation α) : Operation α := do
  try operation catch cause => throw {cause with message := windowError window cause.message}

private def verifyLayout (server : Server) (deadline : Option Nat) (window : ManagedWindow)
    (extra : Char → Bool) (allowResidual : Bool := false) :
    Operation (Layout.Window × LiveLayout × Option Reply.Value) := do
  for pane in window.panes do
    liftResult (checkContext window pane (← readPaneContext server deadline pane extra))
  let (layout, reply) ← readLayoutReply server deadline window extra
  let verified ← liftResult (windowLayout server.kind window layout allowResidual)
  if verified.shared then throw {message := "window has unrelated panes"}
  return (verified, layout, reply)

private def verifyEmptyWindow (server : Server) (deadline : Option Nat) (window : ManagedWindow)
    (extra : Char → Bool) : Operation Unit := do
  if server.kind == .tmux then
    let call ← hostCall deadline (tmuxListPanes server window.id)
    if let .failed stderr _ := call.2.2 then
      if ((String.fromUTF8Lossy stderr).splitOn "can't find window").length > 1 then return
    let _ ← renderedCall server call
    throw {message := "window has unrelated panes"}
  else
    let result ← jsonCommand server deadline (server.argv ["pane", "list"]) extra
    liftResult (Herdr.verifyEmptyTab window.id result)

def restoreWindow (server : Server) (deadline : Option Nat) (window : ManagedWindow)
    (extra : Char → Bool) (anchor : Option String := none) : Operation Unit := do
  withWindowError window do
    if window.panes.isEmpty then
      verifyEmptyWindow server deadline window extra
      return
    let (verified, layout, reply) ← verifyLayout server deadline window extra
      (allowResidual := anchor.isNone)
    if server.kind == .tmux then
      let columns := [verified.left, verified.right].filter fun column =>
        anchor.all column.contains
      runCommands server deadline (tmuxEqualize server columns)
    else
      let result ← liftResult (orError reply "herdr restoration requires a live layout reply")
      if layout.residualRight then
        let _ ← command server deadline (← liftResult (Herdr.restore server layout result))
        let (_, full, raw) ← verifyLayout server deadline window extra
        let restored ← liftResult (orError raw "herdr restoration requires a live layout reply")
        let _ ← liftResult (Herdr.equalize server full restored)
      else
        runCommands server deadline (← liftResult (Herdr.equalize server layout result anchor))

def closeAndRestore (server : Server) (deadline : Option Nat) (pane : String) (window : ManagedWindow)
    (extra : Char → Bool) : Operation (Option Error) := do
  closeOwnedPane server deadline ⟨window.session, window.id, pane⟩ extra
  try
    restoreWindow server deadline window extra
    return none
  catch cause =>
    return some cause

private def creating (server : Server) (deadline : Option Nat) (argv : List String) :
    Operation String := do
  let call ← hostCall deadline argv
  try renderedCall server call catch error => throw (creationError error)

private def createdReply (result : Except String α) : Operation α :=
  match result with
  | .ok value => pure value
  | .error error => throw { message := error, started := true, cleanup := some .unknown }

private def verifyCreatedContext (server : Server) (deadline : Option Nat) (expected : Context)
    (extra : Char → Bool) : Operation Unit := do
  let actual ← try readPaneContext server deadline expected.pane extra catch cause =>
    throw {cause with started := true, cleanup := some .unknown}
  unless actual == some expected do
    createdReply (.error s!"{token server.kind} created pane {expected.pane} differs from the requested session and window")

def spawnPane (server : Server) (deadline : Nat) (slot : SlotPlacement) (cwd : String)
    (native : List String) (id : Int) (name : String) (extra : Char → Bool) :
    Operation (String × String) := do
  let bound := some deadline
  let session ← match slot.target, slot.managed with
    | .newWindow session _, none => pure session
    | .column windowId _ _, some window =>
      withWindowError window do
        unless windowId == window.id do throw {message := "planned target window changed"}
        let (verified, layout, raw) ← verifyLayout server bound window extra
        if let some result := raw then
          let _ ← liftResult (Herdr.equalize server layout result)
        let side ← liftResult (orError (Layout.chooseSide server.kind verified)
          "window no longer admits a member")
        let fresh ← liftResult (splitTarget verified side)
        unless fresh == slot.target do throw {message := "window no longer admits the selected split"}
        return window.session
    | _, _ => throw {message := "planned pane target has inconsistent managed placement"}
  let checkCreated := fun pane => createdReply (do
    if slot.managed.any (fun window => window.panes.contains pane) then
      throw s!"creation reply reused registered pane ID {pane}")
  let finish := fun pane => do
    bestEffort none (runCommands server bound [namePaneArgs server pane (paneName id name)])
    if let some managed := slot.managed then
      bestEffort (some "layout restoration failed: ")
        (restoreWindow server bound {managed with panes := managed.panes ++ [pane]} extra (some pane))
  if server.kind == .tmux then
    let argv ← liftResult (tmuxCreateArgs server slot.target cwd native)
    let raw ← creating server bound argv
    let (pane, window) ← createdReply (tmuxCreated slot.target raw extra)
    checkCreated pane
    verifyCreatedContext server bound ⟨session, window, pane⟩ extra
    finish pane
    return (pane, window)
  else
    let plan := Herdr.createPlan server slot.target cwd
    let raw ← creating server bound plan.argv
    let result ← createdReply (Herdr.envelope raw extra)
    let (pane, window) ← createdReply (Herdr.created plan result)
    checkCreated pane
    let confirmed ← createdReply (Herdr.createdContext plan result session window)
    unless confirmed do
      verifyCreatedContext server bound ⟨session, window, pane⟩ extra
    try
      let _ ← command server bound (Herdr.runArgs server pane native)
    catch original =>
      let closed ← try
          match slot.managed with
          | some managed => pure (.ok (← closeAndRestore server bound pane managed extra))
          | none => pure (.ok (← closeAndRestore server bound pane
              ⟨session, window, slot.windowName, slot.ordinal, [], none,
                "Inspect the window and retry"⟩ extra))
        catch cause =>
          pure (.error cause)
      throw (ownedRunError pane original closed)
    finish pane
    return (pane, window)

def verifyPressTarget (server : Server) (expected : Context) (deadline : Nat)
    (extra : Char → Bool) : Operation Unit := do
  let call ← try
      command server (some deadline) (keyTargetArgs server expected.pane)
    catch cause =>
      throw { cause with started := false }
  if server.kind == .tmux then
    unless checkTmuxKeyTarget expected call do
      throw { message := "press target context does not match the recorded placement" }
  else
    liftResult ((Herdr.envelope call extra).bind (Herdr.keyTarget expected))

def writePressKeys (server : Server) (pane : String) (deadline : Nat)
    (keys : List Key) : Operation Unit := do
  let stdout ← command server (some deadline) (keyArgs server pane keys)
  match checkKeyAck server.kind stdout with
  | .ok () => pure ()
  | .error cause => throw cause

attribute [spec_entry] runOperation probeProcess readPaneContext readPanePid readLayout readRegistrationContext
  closePane closeOwnedPane restoreWindow closeAndRestore spawnPane verifyPressTarget writePressKeys

end Multiplexer
