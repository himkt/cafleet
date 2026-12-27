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

structure Placement where
  fleet : Int
  kind : String
  server : Server
  target : Context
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

structure ProcessSample where
  atMs : Nat
  exited : Bool
  stdoutEOF : Bool
  stderrEOF : Bool
  deriving BEq, Repr

inductive ProcessDecision where
  | wait | complete | expireBeforeStart | killReapAndClose
  deriving BEq, Repr

def processDecision (deadline : Option Nat) (started : Bool) (sample : ProcessSample) :
    ProcessDecision :=
  if !started then
    if deadline.any (· ≤ sample.atMs) then .expireBeforeStart else .wait
  else if sample.exited && sample.stdoutEOF && sample.stderrEOF &&
      !(deadline.any (· < sample.atMs)) then .complete
  else if deadline.any (· ≤ sample.atMs) then .killReapAndClose
  else .wait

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

def renameWindowArgs (server : Server) (window name : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["rename-window", "-t", window, name]
    | .herdr => ["tab", "rename", window, name])

def tmuxWindowName (window raw : String) (extra : Char → Bool) : Except String String :=
  let error := unexpectedTmux "display-message" raw extra
  if raw.endsWith "\n" then
    match splitPrefix (raw.dropEnd 1).toString 1 with
    | [echoed, name] => if echoed == window then .ok name else .error error
    | _ => .error error
  else .error error

def confirmWindow (expected : Context) (canonical actual : String) (current : Option Context) : Bool :=
  canonical == actual && current == some expected

def tmuxWindowHeight (raw : String) (extra : Char → Bool) : Except String Nat :=
  orError (positiveInt (trim raw)) (unexpectedTmux "display-message" raw extra)

def heightArgs (server : Server) (window : String) (anchors : List String) : List (List String) :=
  match server.kind with
  | .tmux => [server.argv ["display-message", "-p", "-t", window, "#{window_height}"]]
  | .herdr => anchors.map fun anchor => server.argv ["pane", "layout", "--pane", anchor]

def firstHeight (responses : List (Except String Nat)) : Except String Nat :=
  match responses with
  | [] => .error "no pane anchors available for window height"
  | [.error cause] => .error cause
  | .ok height :: _ => .ok height
  | .error _ :: remaining => firstHeight remaining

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

private def csiEnd (chars : List Char) : Option (List Char) := do
  let parameters := chars.dropWhile (fun c => '0' ≤ c && c ≤ '?')
  let intermediates := parameters.dropWhile (fun c => ' ' ≤ c && c ≤ '/')
  let final :: remaining := intermediates | none
  guard ('@' ≤ final && final ≤ '~')
  return remaining

private def stripCsiChars : Nat → List Char → List Char
  | 0, remaining => remaining
  | _ + 1, [] => []
  | fuel + 1, '\x1b' :: '[' :: remaining =>
    match csiEnd remaining with
    | some next => stripCsiChars fuel next
    | none => '\x1b' :: '[' :: stripCsiChars fuel remaining
  | fuel + 1, next :: remaining => next :: stripCsiChars fuel remaining

def stripCsi (raw : String) : String := String.ofList (stripCsiChars raw.length raw.toList)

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
    (stripCsi row).toList.all Backend.whitespace).take lines).reverse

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

inductive PaneTarget where
  | column (window : String) (side : Layout.Side) (members opposite : List String)
  | newWindow (session name : String)
  deriving BEq, Repr

structure Resident where
  id : Int
  ordinal : Nat
  side : Layout.Side
  agent : Backend.Agent
  concrete : Option (String × String × String)
  deriving Repr

structure SlotPlacement where
  ordinal : Nat
  side : Layout.Side
  windowName : String
  target : PaneTarget
  advanceFrom : Option Nat
  deriving BEq, Repr

def editorMinimum : Backend.Agent → Option Nat
  | .claude => some 9
  | .codex => some 5
  | .opencode => some 4

def choosePlacement (fleet : Int) (server : Server) (director : Context) (directorName : String)
    (lastOrdinal : Nat) (creating : Backend.Agent) (membersInRegistryOrder : List Resident)
    (readHeight : String → List String → Except String Nat) (database : Option String := none) :
    Except String SlotPlacement := do
  let occupied := membersInRegistryOrder.filter (·.concrete.isSome)
  let ordinals := (0 :: occupied.map (·.ordinal)).mergeSort.eraseDups
  let inWindow := fun n => occupied.filter (·.ordinal == n)
  let onSide := fun n side => (inWindow n).filter (·.side == side)
  let panes := fun members => (members : List Resident).filterMap fun m => m.concrete.map (·.2.2)
  let windows := ordinals.map fun n => do
    let residents := inWindow n
    let (id, name, anchors) ← if n == 0 then .ok (director.window, directorName, [director.pane])
      else
        match residents.head?.bind (·.concrete) with
        | some (id, name, _) => .ok (id, name, panes residents)
        | none => .error s!"missing concrete placement for overflow ordinal {n}"
    let height ← (readHeight id anchors).mapError fun cause =>
      if n == 0 then cause else
        let ids := String.intercalate ", " ((residents.map (·.id)).mergeSort.map toString)
        let detail := (cause.dropSuffix? "\n").map String.Slice.toString |>.getD cause
        let detail := String.intercalate "; " (detail.splitOn "\n")
        let command := "cafleet member delete MEMBER_ID" ++ Formatting.databaseOption database
        s!"window {name} (ordinal {n}) of fleet {fleet} cannot be read: {detail}. Its active members {ids} may have lost their panes; run '{command}' for each, then retry."
    let sizes := fun side => (onSide n side).map (fun m => editorMinimum m.agent)
    return (⟨n, id, name, height, sizes .left, sizes .right⟩ : Layout.Window)
  match Layout.chooseSlot fleet lastOrdinal server.kind (editorMinimum creating) windows with
  | .error (.windowRead cause) => throw cause
  | .error .missingDirector => throw "fleet layout is missing its Director window"
  | .error (.invalidOrdinal _ n) => throw s!"fleet layout encountered an invalid window ordinal {n}"
  | .ok (.newWindow ordinal name side) =>
    return ⟨ordinal, side, name, .newWindow director.session name, some lastOrdinal⟩
  | .ok (.existing window side) =>
    let opposite := if window.ordinal == 0 then [director.pane]
      else panes (onSide window.ordinal (if side == .left then .right else .left))
    return ⟨window.ordinal, side, window.windowName,
      .column window.windowId side (panes (onSide window.ordinal side)) opposite, none⟩

def tmuxCreateArgs (server : Server) (target : PaneTarget) (cwd : String)
    (command : List String) : Except String (List String) := do
  let args ← match target with
    | .column _ side members opposite =>
      if let some pane := members.getLast? then .ok ["split-window", "-v", "-d", "-t", pane]
      else do
        let pane ← orError opposite.head? "empty column has no opposite pane"
        let before := if side == .left then ["-b"] else []
        pure (["split-window", "-h", "-f"] ++ before ++ ["-l", "50%", "-d", "-t", pane])
    | .newWindow session name =>
      .ok ["new-window", "-d", "-t", session ++ ":", "-n", name, "-c", cwd]
  let format := match target with
    | .column .. => "#{pane_id}" | .newWindow .. => "#{window_id}|#{pane_id}"
  return server.argv (args ++ ["-P", "-F", format] ++ command)

def tmuxCreated (target : PaneTarget) (raw : String) (extra : Char → Bool) :
    Except String (String × String) :=
  match target with
  | .column window .. =>
    let pane := trim raw
    if pane.isEmpty then .error "tmux split-window returned an empty pane ID" else .ok (pane, window)
  | .newWindow .. =>
    match splitPrefix (trim raw) 1 with
    | [window, pane] =>
      if !window.isEmpty && !pane.isEmpty then .ok (pane, window)
      else .error (unexpectedTmux "new-window" raw extra)
    | _ => .error (unexpectedTmux "new-window" raw extra)

def paneName (id : Int) (name : String) : String := s!"{id} - {name}"

def namePaneArgs (server : Server) (pane name : String) : List String :=
  server.argv (match server.kind with
    | .tmux => ["select-pane", "-t", pane, "-T", name]
    | .herdr => ["pane", "rename", pane, name])

def tmuxListPanes (server : Server) (window : String) : List String :=
  server.argv ["list-panes", "-t", window, "-F", "#{pane_id}|#{pane_left}"]

private def stripLineEndings : List String → List String
  | [] => []
  | [last] => [last]
  | line :: rest =>
    (if line.endsWith "\r" then (line.dropEnd 1).toString else line) :: stripLineEndings rest

def tmuxEqualize (server : Server) (raw : String) (extra : Char → Bool) :
    Except String (List (List String)) := do
  let rows ← ((stripLineEndings (raw.splitOn "\n")).filter fun line => !(trim line).isEmpty).mapM fun line =>
    match splitPrefix line 1 with
    | [pane, column] => .ok (pane, column)
    | _ => .error (unexpectedTmux "list-panes" raw extra)
  let columns := (rows.map Prod.snd).eraseDups
  return columns.filterMap fun column =>
    match rows.filter (·.2 == column) with
    | (pane, _) :: _ :: _ => some (server.argv ["select-layout", "-E", "-t", pane])
    | _ => none

def creationError (error : Error) : Error :=
  if error.started then { error with cleanup := some .unknown } else error

def ownedRunError (pane : String) (original : Error)
    (closed : Except Error (Option Error)) : Error :=
  { original with cleanup := some (match closed with
    | .ok none => .closed
    | .ok (some cause) => .restorationFailed pane cause.render
    | .error cause => .closeFailed pane cause.render) }

attribute [spec_entry] recorded detect Server.argv Error.render interpret processDecision physicalCwd
  quoted paneContextArgs paneProcessArgs tmuxContext tmuxPanePid windowNameArgs renameWindowArgs
  tmuxWindowName confirmWindow tmuxWindowHeight heightArgs firstHeight tmuxSocketFromEnv
  tmuxDiscoveryArgv tmuxSocketReply shellCommand stripCsi captureArgs captureWindow parseKeys keyArgs
  keyTargetArgs checkTmuxKeyTarget checkKeyAck closeArgs tmuxPaneGone choosePlacement tmuxCreateArgs
  tmuxCreated paneName namePaneArgs tmuxListPanes tmuxEqualize creationError ownedRunError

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

def windowHeight (result : Value) : Except String Nat := do
  let height ← orError ((result.path ["layout", "area", "height"]).bind Value.int64)
    (missing "pane layout" "area")
  return height.toNat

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

private def y (value : Value) : Option Float :=
  (value.path ["rect", "y"]).bind Value.float

private def beforeY (a b : Value) : Bool :=
  match y a, y b with
  | none, _ => true
  | some _, none => false
  | some a, some b => a ≤ b

private def columns (panes : List Value) : Except String (List (Float × List Value)) := do
  let withX ← panes.mapM fun pane => do
    let x ← floatAt pane ["rect"] "x"
    return (x, pane)
  let allX := (withX.map Prod.fst).mergeSort (· ≤ ·)
  let unique := allX.foldl (fun reverse x =>
    if reverse.head? == some x then reverse else x :: reverse) []
  return unique.reverse.map fun x =>
    (x, (withX.filterMap (fun (other, pane) => if x == other then some pane else none)).mergeSort beforeY)

inductive Reparent where
  | right (leftChain : List String)
  | left (rightChain : List String)
  deriving BEq, Repr

structure CreatePlan where
  argv : List String
  priorWindow : Option String
  reparent : Option Reparent
  deriving BEq, Repr

def splitAnchor (members opposite : List String) : Except String String :=
  orError (members.head?.orElse fun _ => opposite.head?) "empty column has no opposite pane"

def createPlan (server : Server) (target : PaneTarget) (cwd : String) (layout : Option Value) :
    Except String CreatePlan := do
  match target with
  | .newWindow session name =>
    return ⟨server.argv ["tab", "create", "--workspace", session, "--cwd", cwd,
      "--label", name, "--no-focus"], none, none⟩
  | .column window side members opposite =>
    let anchor ← splitAnchor members opposite
    let result ← orError layout "herdr column split requires a live pane layout"
    let (panes, _) ← layoutArrays result
    let grouped ← columns panes
    let ids ← grouped.mapM fun (_, column) => column.mapM fun pane =>
      textAt pane "pane layout" [] "pane_id"
    let error := s!"herdr pane layout of {anchor} does not contain {anchor}"
    let chain ← orError (ids.find? (·.contains anchor)) error
    let splitPane ← orError (if members.isEmpty then chain.head? else chain.getLast?) error
    let direction := if members.isEmpty then "right" else "down"
    let reparent := if !members.isEmpty then none else
      if side == .left then some (.left chain)
      else if chain.length > 1 then some (.right chain) else none
    return ⟨server.argv ["pane", "split", splitPane, "--direction", direction,
      "--no-focus", "--cwd", cwd], some window, reparent⟩

def created (plan : CreatePlan) (result : Value) : Except String (String × String) := do
  let (context, path, window) ←
    (match plan.priorWindow with
    | some window => pure ("pane split", ["pane"], window)
    | none => do
      let window ← textAt result "tab create" ["tab"] "tab_id"
      return ("tab create", ["root_pane"], window) : Except String (String × List String × String))
  let pane ← textAt result context path "pane_id"
  if (trim pane).isEmpty then throw s!"herdr {context} returned an empty pane ID"
  return (pane, window)

def firstMove (server : Server) (plan : Reparent) : Except String (String × List String) := do
  let pane ← orError (match plan with
    | .right chain => chain[1]?
    | .left chain => chain.head?) "herdr re-parenting has no first pane"
  return (pane, server.argv ["pane", "move", pane, "--new-tab", "--no-focus"])

def nextMoves (server : Server) (plan : Reparent) (newPane tab temporary : String) :
    List (String × List String) :=
  let move (pane anchor window direction : String) : String × List String :=
    (pane, server.argv ["pane", "move", pane, "--tab", window, "--split", direction,
      "--target-pane", anchor, "--no-focus"])
  let moves (chain : List String) (window : String) : List (String × List String) :=
    ((chain.drop 1).zip chain).map fun (pane, anchor) => move pane anchor window "down"
  match plan with
  | .right chain => moves (chain.drop 1) temporary ++ moves chain tab
  | .left [] => []
  | .left (first :: rest) =>
    let chain := first :: rest
    moves chain temporary ++ [move first newPane tab "right"] ++ moves chain tab

def moved (pane raw : String) (result : Value) : Except String Unit :=
  match result.path ["move_result", "changed"] with
  | some (.bool true) => .ok ()
  | _ => do
    let rendered ← orError (Reply.compact result (raw.length + 1)) "herdr move result exceeds input depth"
    throw s!"herdr pane move of {pane} changed nothing: {rendered}"

def temporaryTab (result : Value) : Except String String :=
  textAt result "pane move" ["move_result", "created_tab"] "tab_id"

private def deltaScaled (goal ratio : Float) : Float := ((goal - ratio) * 10000.0).round

private def resize (server : Server) (pane direction : String) (delta : Float) :
    Except String (List String) := do
  let amount ← orError (Reply.shortestFloat (delta.abs / 10000.0) true)
    "herdr pane resize amount is outside finite binary64"
  return server.argv ["pane", "resize", "--pane", pane, "--direction", direction, "--amount", amount]

def equalize (server : Server) (result : Value) : Except String (List (List String)) := do
  let (panes, splits) ← layoutArrays result
  let grouped ← columns panes
  let mut commands := []
  for (x, column) in grouped do
    if let first :: _ :: _ := column then
      let width ← floatAt first ["rect"] "width"
      let down ← splits.filterM fun split => do
        if (split.field "direction").bind Value.text != some "down" then return false
        let splitX ← floatAt split ["rect"] "x"
        if splitX != x then return false
        return (← floatAt split ["rect"] "width") == width
      if down.length == column.length - 1 then
        for (split, index) in (down.mergeSort beforeY).zipIdx do
          let ratio ← floatAt split [] "ratio"
          let delta := deltaScaled (1.0 / (column.length - index).toFloat) ratio
          if delta.abs ≥ 10.0 then
            let selected := if delta > 0 then index else index + 1
            let pane ← orError column[selected]? "herdr equalization split has no adjacent pane"
            let id ← textAt pane "pane layout" [] "pane_id"
            let argv ← resize server id (if delta > 0 then "down" else "up") delta
            commands := argv :: commands
  return commands.reverse

def survivingPane (tab : String) (result : Value) : Except String (Option String) := do
  let panes ← arrayAt result "pane list" [] "panes"
  match panes.find? (fun pane => (pane.field "tab_id").bind Value.text == some tab) with
  | none => return none
  | some pane => return some (← textAt pane "pane list" [] "pane_id")

def restore (server : Server) (result : Value) : Except String (List (List String)) := do
  let (panes, splits) ← layoutArrays result
  match panes, splits with
  | [pane], [split] =>
    if (split.field "direction").bind Value.text != some "right" then return []
    let ratio ← floatAt split [] "ratio"
    let delta := deltaScaled 1.0 ratio
    if delta < 10.0 then return []
    return [← resize server (← textAt pane "pane layout" [] "pane_id") "right" delta]
  | [_], _ => return []
  | _, _ => equalize server result

attribute [spec_entry] envelope errorCode paneContext panePid windowName windowHeight keyTarget sessionName
  createPlan created firstMove nextMoves moved temporaryTab equalize survivingPane restore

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
  if server.kind == .herdr && isMissingPane server call.2.2 then return none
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

def readHeight (server : Server) (deadline : Option Nat) (window : String) (anchors : List String)
    (extra : Char → Bool) : Operation Nat := do
  let read := fun argv => do
    let raw ← command server deadline argv
    if server.kind == .tmux then liftResult (tmuxWindowHeight raw extra)
    else do
      let result ← liftResult (Herdr.envelope raw extra)
      liftResult (Herdr.windowHeight result)
  let commands := heightArgs server window anchors
  let mut failure : Error := { message := "no pane anchors available for window height" }
  for argv in commands do
    try
      return ← read argv
    catch cause =>
      failure := cause
  throw failure

def observeNaming (server : Server) (start : Nat) (context : Context) (name : String)
    (extra : Char → Bool) : Operation (String × Option Context) := do
  let deadline := some (start + 5000)
  let reply ← command server deadline (renameWindowArgs server context.window name)
  if server.kind == .herdr then
    let _ ← liftResult (Herdr.envelope reply extra)
  let reply ← command server deadline (windowNameArgs server context.window)
  let actual ← if server.kind == .tmux then liftResult (tmuxWindowName context.window reply extra)
    else do
      let result ← liftResult (Herdr.envelope reply extra)
      liftResult (Herdr.windowName context.window result extra)
  if actual != name then return (actual, none)
  let current ← readPaneContext server deadline context.pane extra
  return (actual, current)

def renameAndConfirm (server : Server) (start : Nat) (context : Context) (name : String)
    (extra : Char → Bool) : Operation Bool := do
  let (actual, current) ← observeNaming server start context name extra
  return confirmWindow context name actual current

def closePane (server : Server) (deadline : Option Nat) (pane : String) : Operation Unit := do
  let call ← hostCall deadline (closeArgs server pane)
  unless isMissingPane server call.2.2 do
    let _ ← renderedCall server call

private def runCommands (server : Server) (deadline : Option Nat)
    (commands : List (List String)) : Operation Unit := do
  for argv in commands do
    let _ ← command server deadline argv

def restoreWindow (server : Server) (deadline : Option Nat) (window : String)
    (extra : Char → Bool) : Operation Unit := do
  if server.kind == .tmux then
    let call ← hostCall deadline (tmuxListPanes server window)
    if let .failed stderr _ := call.2.2 then
      if ((String.fromUTF8Lossy stderr).splitOn "can't find window").length > 1 then return ()
    let raw ← renderedCall server call
    runCommands server deadline (← liftResult (tmuxEqualize server raw extra))
  else
    let result ← jsonCommand server deadline (server.argv ["pane", "list"]) extra
    if let some pane ← liftResult (Herdr.survivingPane window result) then
      let layout ← jsonCommand server deadline (Herdr.layoutArgs server pane) extra
      runCommands server deadline (← liftResult (Herdr.restore server layout))

def closeAndRestore (server : Server) (deadline : Option Nat) (pane window : String)
    (extra : Char → Bool) : Operation (Option Error) := do
  closePane server deadline pane
  try
    restoreWindow server deadline window extra
    return none
  catch cause =>
    return some cause

private def reparent (server : Server) (deadline : Option Nat) (pane window : String)
    (plan : Herdr.Reparent) (extra : Char → Bool) : Operation Unit := do
  let checkMove := fun id argv => do
    let raw ← command server deadline argv
    let result ← liftResult (Herdr.envelope raw extra)
    liftResult (Herdr.moved id raw result)
    return result
  let (first, argv) ← liftResult (Herdr.firstMove server plan)
  let result ← checkMove first argv
  let temporary ← liftResult (Herdr.temporaryTab result)
  for (id, argv) in Herdr.nextMoves server plan pane window temporary do
    let _ ← checkMove id argv

private def creating (server : Server) (deadline : Option Nat) (argv : List String) :
    Operation String := do
  let call ← hostCall deadline argv
  try renderedCall server call catch error => throw (creationError error)

private def createdReply (result : Except String α) : Operation α :=
  match result with
  | .ok value => pure value
  | .error error => throw { message := error, started := true, cleanup := some .unknown }

def spawnPane (server : Server) (deadline : Nat) (target : PaneTarget) (cwd : String)
    (native : List String) (id : Int) (name : String) (extra : Char → Bool) :
    Operation (String × String) := do
  let bound := some deadline
  if server.kind == .tmux then
    let argv ← liftResult (tmuxCreateArgs server target cwd native)
    let raw ← creating server bound argv
    let (pane, window) ← createdReply (tmuxCreated target raw extra)
    bestEffort none (runCommands server bound [namePaneArgs server pane (paneName id name)])
    bestEffort none (restoreWindow server bound window extra)
    return (pane, window)
  else
    let readLayout : Operation (Option Reply.Value) := match target with
      | .newWindow .. => pure none
      | .column _ _ members opposite => do
        let anchor ← liftResult (Herdr.splitAnchor members opposite)
        return some (← jsonCommand server bound (Herdr.layoutArgs server anchor) extra)
    let layout ← readLayout
    let plan ← liftResult (Herdr.createPlan server target cwd layout)
    let raw ← creating server bound plan.argv
    let (pane, window) ← createdReply ((Herdr.envelope raw extra).bind (Herdr.created plan))
    try
      let _ ← command server bound (Herdr.runArgs server pane native)
    catch original =>
      let closed ← try
          pure (.ok (← closeAndRestore server bound pane window extra))
        catch cause =>
          pure (.error cause)
      throw (ownedRunError pane original closed)
    bestEffort none (runCommands server bound [namePaneArgs server pane (paneName id name)])
    if let some plan := plan.reparent then
      bestEffort (some "layout re-parenting incomplete: ") (reparent server bound pane window plan extra)
    bestEffort none (do
      let layout ← jsonCommand server bound (Herdr.layoutArgs server pane) extra
      runCommands server bound (← liftResult (Herdr.equalize server layout)))
    return (pane, window)

structure PressEvidence where
  heldPath : Lock.Path
  desiredPath : Lock.Path
  openFile : Except String Lock.FileIdentity
  namedFile : Except String Lock.FileIdentity
  reread : Except String Placement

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

def dispatchKeys (member : Int) (directorServer : Server) (expected : Placement) (start : Nat)
    (values : List String) (evidence : PressEvidence) (extra : Char → Bool) : Operation Unit := do
  let keys ← liftResult (parseKeys values)
  let deadline := start + 5000
  if expected.kind == "director" then
    throw { message := "cannot press keys in the Director's own pane" }
  verifyPressTarget directorServer expected.target deadline extra
  let reread ← liftResult evidence.reread
  unless reread == expected do
    throw { message := s!"member {member} placement changed before key dispatch" }
  liftResult (Lock.checkBinding evidence.heldPath evidence.desiredPath evidence.openFile evidence.namedFile)
  writePressKeys directorServer expected.target.pane deadline keys

attribute [spec_entry] runOperation probeProcess readPaneContext readPanePid readHeight observeNaming renameAndConfirm
  closePane restoreWindow closeAndRestore spawnPane verifyPressTarget writePressKeys dispatchKeys


end Multiplexer

attribute [guide_entry] Multiplexer.recorded Multiplexer.detect Multiplexer.Error.render
  Multiplexer.interpret Multiplexer.processDecision Multiplexer.verifyPressTarget
  Multiplexer.writePressKeys Multiplexer.parseKeys Multiplexer.keyArgs Multiplexer.dispatchKeys
  Multiplexer.Server.argv Multiplexer.choosePlacement Multiplexer.stripCsi Multiplexer.captureArgs
  Multiplexer.captureWindow Multiplexer.tmuxListPanes Multiplexer.tmuxEqualize
  Multiplexer.Herdr.createPlan Multiplexer.runOperation Multiplexer.readPaneContext
  Multiplexer.renameAndConfirm Multiplexer.closeAndRestore Multiplexer.spawnPane
  Multiplexer.Herdr.firstMove Multiplexer.Herdr.nextMoves Multiplexer.Herdr.moved
  Multiplexer.Herdr.equalize Multiplexer.Herdr.restore Multiplexer.probeProcess
