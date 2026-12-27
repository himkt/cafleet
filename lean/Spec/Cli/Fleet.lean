import Spec.Cli.Execution
import Spec.Cli.Member
import Spec.Multiplexer

namespace Cli.Fleet

open Multiplexer (Context Server HostObservation)

structure ExecutableIdentity where
  path : String
  device : Nat
  inode : Nat
  deriving BEq, Repr

def ExecutableIdentity.matches (a b : ExecutableIdentity) : Bool :=
  a.device == b.device && a.inode == b.inode

structure Process where
  pid : Int
  parent : Int
  argv : List String
  executable : Except String ExecutableIdentity
  generation : Except String (Option String)

inductive WalkEnd where
  | complete | stopped (pid : Int) | unreadable (cause : String)

structure Walk where
  chain : List Process
  ending : WalkEnd

def ancestry (start : Int) (read : Int → Except String (Option Process)) : Walk :=
  collect 4096 start []
where
  collect : Nat → Int → List Process → Walk
    | 0, pid, list => ⟨list.reverse, .stopped (list.head?.map (·.pid) |>.getD pid)⟩
    | fuel + 1, pid, list =>
      if pid == 1 then ⟨list.reverse, .complete⟩ else
        match read pid with
        | .error cause => ⟨list.reverse, .unreadable cause⟩
        | .ok none => ⟨list.reverse, .stopped pid⟩
        | .ok (some process) =>
          if process.pid != pid then ⟨list.reverse, .unreadable s!"process read returned the wrong pid for {pid}"⟩
          else if process.parent == 0 then ⟨(process :: list).reverse, .stopped pid⟩
          else collect fuel process.parent (process :: list)

def linuxProcess (pid : Int) (stat command : String) : Except String (Int × List String) := do
  let malformed := s!"malformed /proc/{pid}/stat"
  let fields ← Backend.orError ((stat.splitOn ")").getLast?) malformed
  let parent ← Backend.orError ((Backend.words fields)[1]?.bind String.toInt?) malformed
  unless (stat.splitOn ")").length > 1 do throw malformed
  let args := if command.isEmpty then [] else
    let args := command.splitOn "\x00"
    if command.endsWith "\x00" then args.dropLast else args
  return (parent, args)

def linuxNested (status : String) : Except String Bool := do
  let some line := (status.splitOn "\n").find? (·.startsWith "NSpid:") | return false
  let tokens := Backend.words (line.drop 6).toString
  unless tokens.all (fun value => value.toInt?.isSome) do
    throw s!"malformed /proc/self/status NSpid line: {line}"
  return tokens.length > 1

inductive KernelRead (α : Type) where
  | missing | read (value : α) | failed (error : String)

def linuxEntry (pid : Int) (stat cmdline : KernelRead ByteArray) :
    Except String (Option (Int × List String)) := do
  let read := fun file observation =>
    match observation with
    | KernelRead.missing => .ok none
    | KernelRead.read bytes => .ok (some (String.fromUTF8Lossy bytes))
    | KernelRead.failed cause => .error s!"cannot read /proc/{pid}/{file}: {cause}"
  let stat ← read "stat" stat
  let cmdline ← read "cmdline" cmdline
  match stat, cmdline with
  | some stat, some cmdline => return some (← linuxProcess pid stat cmdline)
  | _, _ => return none

def macParent (pid : Int) (ps : Except String ByteArray) : Except String (Option Int) := do
  let stdout ← ps.mapError ("cannot run ps: " ++ ·)
  let some line := ((String.fromUTF8Lossy stdout).splitOn "\n").find?
      (fun line => !(Backend.trim line).isEmpty) |
    return none
  let fields := Backend.words line
  let parent ← Backend.orError (fields.head?.bind String.toInt?)
    s!"ps printed no parent for {pid}: {line}"
  if fields.length < 2 then throw s!"ps printed no command for {pid}: {line}"
  return some parent

private def argumentCount (bytes : List UInt8) : Except String Nat :=
  match bytes with
  | [a, b, c, d] =>
    let n := a.toNat + 256 * b.toNat + 65536 * c.toNat + 16777216 * d.toNat
    if n ≥ 2 ^ 31 then .error "out of range integral type conversion attempted" else .ok n
  | _ => .error "missing process argument count"

def macArgv (bytes : ByteArray) : Except String (List String) := do
  let packed := bytes.data.toList
  let count ← argumentCount (packed.take 4)
  let suffix := (packed.drop 4).dropWhile (· != 0)
  if suffix.isEmpty then throw "missing process executable"
  let fields := (suffix.splitOn 0).dropWhile List.isEmpty
  if fields.length < count then throw "incomplete process argument vector"
  (fields.take count).mapM fun field =>
    Backend.orError (String.fromUTF8? ⟨field.toArray⟩) "process argument is not valid UTF-8"

structure LoginEvidence where
  executablePath : String
  pid : Int
  parent : Int
  effectiveUid : Nat
  realUid : Nat
  currentGeneration : Except String (Option String)

def macLogin (pid parent : Int) (generation : String) (callerUid errno : Nat) (cause : String)
    (observed : Except String LoginEvidence) : Except String (List String) := do
  unless errno == 22 && callerUid != 0 do throw cause
  let login ← observed
  unless login.executablePath == "/usr/bin/login" && login.effectiveUid == 0 &&
      login.realUid == callerUid && login.pid == pid && login.parent == parent do throw cause
  unless (← login.currentGeneration) == some generation do throw cause
  return ["/usr/bin/login"]

inductive MacArguments where
  | encoded (bytes : ByteArray)
  | failed (errno : Nat) (cause : String) (login : Except String LoginEvidence)

inductive ProcessObservation where
  | linux (stat cmdline : KernelRead ByteArray) (executable : Except String ExecutableIdentity)
      (generation : Except String (Option String))
  | mac (generation : Except String (Option String)) (ps : Except String ByteArray)
      (arguments : MacArguments) (executable : Except String ExecutableIdentity) (callerUid : Nat)

def observedProcess (pid : Int) : ProcessObservation → Except String (Option Process)
  | .linux stat cmdline executable generation => do
    let some (parent, argv) ← linuxEntry pid stat cmdline | return none
    return some ⟨pid, parent, argv, executable, generation⟩
  | .mac generation ps arguments executable callerUid => do
    let some start ← generation | return none
    let some parent ← macParent pid ps | return none
    let argv ← match arguments with
      | .encoded bytes => macArgv bytes
      | .failed errno cause login => macLogin pid parent start callerUid errno cause login
    return some ⟨pid, parent, argv, executable, generation⟩

def sharedAncestor (chain : List Process) : Option (Int × String) :=
  chain.findSome? fun p => (Backend.sharedServer p.argv).map (p.pid, ·)

private def paneVariable : Multiplexer.Kind → String
  | .tmux => "TMUX_PANE"
  | .herdr => "HERDR_PANE_ID"

private def launchPrompt : String := "; start cafleet launch from the intended Director pane"

def sharedRefusal (pid : Int) (label : String) : String :=
  s!"cannot verify this session's pane: a shared {label} server (pid {pid}) runs this command, so its multiplexer environment can belong to another pane" ++ launchPrompt

private def verifyPane (walk : Walk) (server : Server) (pane : String)
    (panePid : Except String (Option Int)) (nested : Except String Bool) : Except String Unit := do
  let backend := Multiplexer.token server.kind
  let key := paneVariable server.kind
  if pane.isEmpty then throw s!"cannot identify its {backend} pane because {key} is not set{launchPrompt}"
  let refuse := fun cause => s!"cannot verify that {key}={pane} is this session's pane: {cause}{launchPrompt}"
  let some pid ← panePid |
    throw (refuse s!"the pane does not exist on the {backend} server {server.selector}")
  if ← nested then throw (refuse "this command runs in a nested PID namespace")
  if walk.chain.any (·.pid == pid) then return ()
  throw (refuse (match walk.ending with
    | .complete => s!"the pane's process {pid} is not an ancestor of this command"
    | .unreadable cause => s!"the process ancestry could not be read: {cause}"
    | .stopped stopped => s!"the process ancestry stopped at pid {stopped} before reaching pid 1"))

def verifyCaller (walk : Walk) (server : Server) (pane : String)
    (panePid : Except String (Option Int)) (nested : Except String Bool) : Except String Unit := do
  if let some (pid, label) := sharedAncestor walk.chain then throw (sharedRefusal pid label)
  verifyPane walk server pane panePid nested

structure MuxDiscovery where
  tmuxSocket : Multiplexer.HostResult
  herdrSessions : Except String String

def discoverMux (environment : Config.Environment) (observed : MuxDiscovery) :
    Execution (Server × String) := do
  let readVar := fun key => appResult (Config.readVariable environment key)
  let herdr ← readVar "HERDR_ENV"
  let tmux ← readVar "TMUX"
  let kind ← appResult (Multiplexer.detect herdr tmux)
  let key := paneVariable kind
  let some pane := (← readVar key).filter (!·.isEmpty) |
    throw (Failure.app s!"cannot identify its {Multiplexer.token kind} pane because {key} is not set{launchPrompt}")
  let server ← if kind == .tmux then
      match tmux.bind Multiplexer.tmuxSocketFromEnv with
      | some socket => pure socket
      | none => do
        Cli.request "discover tmux server" Multiplexer.tmuxDiscoveryArgv
        appResult ((Multiplexer.tmuxSocketReply observed.tmuxSocket).mapError (·.render))
    else do
      let explicit ← readVar "HERDR_SESSION"
      let socket ← if explicit.any (!·.isEmpty) then pure none else readVar "HERDR_SOCKET_PATH"
      let reply ← if socket.any (!·.isEmpty) then
          Cli.request "discover herdr server" ["herdr", "session", "list", "--json"]
          appResult observed.herdrSessions
        else pure ""
      appResult (Multiplexer.Herdr.sessionName explicit socket reply
        (fun character => (Formatting.quoteText (String.singleton character)).startsWith "\"\\u{"))
  return (⟨kind, server⟩, pane)

private def basename (path : String) : String := (path.splitOn "/").getLast?.getD ""

def discover (own : ExecutableIdentity) (walk : Walk) : Except String (Process × Process) := do
  match walk.ending with
  | .unreadable cause => throw s!"cannot identify Director launch: {cause}"
  | .stopped pid => throw s!"cannot identify Director launch: ancestry stopped at pid {pid}"
  | .complete => pure ()
  let mut selected : Option (Process × Process) := none
  for (ancestor, child) in (walk.chain.drop 1).zip walk.chain do
    let executable ← ancestor.executable
    let same := executable.matches own
    if same || basename executable.path == "cafleet" ||
        (ancestor.argv.head?.map basename) == some "cafleet" then
      let parsed ← (Cli.parse (ancestor.argv.drop 1)).mapError fun _ =>
        "cannot identify ancestor CAFleet command"
      if parsed.command == .launch then
        unless same do throw "ancestor cafleet launch uses another executable; select the launching binary"
        if selected.isSome then throw "multiple cafleet launch ancestors"
        selected := some (ancestor, child)
  Backend.orError selected "cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it."

inductive FileAccess where
  | usable
  | missing (cause : String)
  | denied (cause : String)
  | unreadable (cause : String)
  | nonUtf8 (display : String)
  deriving Repr

def launchExecutable (cwd cmd : String) (path : List String) (inspect : String → FileAccess) :
    Except String String := do
  let absolute := fun value => if value.startsWith "/" then value else Config.joinPath cwd value
  let quoted := Formatting.quoteText cmd
  if cmd.contains '/' then
    let candidate := absolute cmd
    match inspect candidate with
    | .usable => return candidate
    | .missing cause | .denied cause | .unreadable cause =>
      throw s!"cannot resolve executable {quoted}: {cause}"
    | .nonUtf8 display => throw s!"launch executable path is not valid UTF-8: {display}"
  let candidates := path.map fun entry => Config.joinPath (if entry.isEmpty then cwd else absolute entry) cmd
  let mut denied : Option String := none
  for candidate in candidates do
    match inspect candidate with
    | .usable => return candidate
    | .missing _ => pure ()
    | .denied cause => denied := denied.orElse fun _ => some cause
    | .unreadable cause => throw s!"cannot access executable {Formatting.quoteText candidate}: {cause}"
    | .nonUtf8 display => throw s!"launch executable path is not valid UTF-8: {display}"
  match denied with
  | some cause => throw s!"cannot execute {quoted} from PATH: {cause}"
  | none => throw s!"executable {quoted} not found on PATH"

inductive ChildOutcome where
  | exited (code : Nat) | signaled (signal : Nat) | unobserved

def childStatus : ChildOutcome → Nat
  | .exited code => code
  | .signaled signal => 128 + signal
  | .unobserved => 1

structure AttachEvidence where
  agent : String
  executable : ExecutableIdentity
  nativeExecutable : ExecutableIdentity
  nativeArgv : List String
  versionProbe : Multiplexer.Process.Evidence
  editorVerified : Bool
  canonicalDatabase : String
  databaseIdentity : String
  databaseObservation : Storage.FileObservation
  caller : Walk
  server : Server
  context : Context
  panePid : Except String (Option Int)
  nested : Except String Bool
  generation : String
  insert : Except String Unit
  publish : Except String Unit

private def identityText (executable : ExecutableIdentity) : String :=
  s!"{executable.device}:{executable.inode}"

def attachRelay (host : CommonHost) (wrapper : String) (childPid : Int) (now : Nat)
    (observed : AttachEvidence) : Execution Unit := do
  let agent ← appResult (Backend.stored observed.agent)
  Cli.request "verify Director native child" [toString childPid, observed.executable.path]
  unless Backend.directorLaunchEligible agent (identityText observed.executable)
      (identityText observed.nativeExecutable) observed.nativeArgv do
    throw (Failure.app (if observed.executable.matches observed.nativeExecutable then
      "cafleet launch does not have a supported Director editor"
      else "the launch child does not match the requested coding agent"))
  Cli.request "probe Director native version" (Backend.probeArgv observed.executable.path)
  let (version, _) ← appResult (Multiplexer.probeProcess agent now 2000 observed.versionProbe)
  let version ← appResult version
  unless Backend.supportsDirectorVersion agent version && observed.editorVerified do
    throw (Failure.app "cafleet launch does not have a supported Director editor")
  Cli.request "check Director attachment database" [observed.canonicalDatabase]
  storageResult (Storage.requireCurrent observed.canonicalDatabase host.release.version observed.databaseObservation)
  Cli.request "verify Director attachment pane" (Multiplexer.paneProcessArgs observed.server observed.context.pane)
  appResult (verifyCaller observed.caller observed.server observed.context.pane observed.panePid observed.nested)
  let prior ← brokerResult (Broker.directorSession (← get).storage wrapper)
  let session ← if let some session := prior then do
    unless session.database == observed.databaseIdentity && session.pane == observed.context.pane do
      throw (Failure.app "runtime database identity changed")
    pure session
  else do
    Cli.request "insert unbound Director session" [wrapper, observed.databaseIdentity,
      Multiplexer.token observed.server.kind, observed.server.selector, observed.context.session,
      observed.context.window, observed.context.pane, observed.agent]
    appResult observed.insert
    pure ⟨wrapper, observed.databaseIdentity, observed.context.pane, none, none, none⟩
  if let some previous := session.nativeGeneration then
    unless previous == observed.generation do throw (Failure.app "Director launch identity changed")
    return ()
  Cli.request "publish Director child generation" [wrapper, toString childPid, observed.generation]
  appResult observed.publish
  let published := {session with nativeGeneration := some observed.generation}
  modify fun state =>
    let sessions := if prior.isSome then state.storage.sessions.map fun row =>
      if row.generation == wrapper then published else row
      else state.storage.sessions ++ [published]
    { state with storage := { state.storage with sessions } }
  Cli.record (.commit "publish Director attachment")

structure RelayTurn where
  monotonicMs : Nat
  input : ByteArray := ByteArray.empty
  terminalReply : ByteArray := ByteArray.empty
  ptyOutput : ByteArray := ByteArray.empty
  resize : Option (Nat × Nat) := none
  childExit : Option ChildOutcome := none
  childEOF : Bool := false
  outerEOF : Bool := false
  disconnected : Bool := false
  termination : Bool := false
  attach : Option AttachEvidence := none

def relay (host : CommonHost) (wrapper : Option String) (childPid : Int)
    (initialSize : Nat × Nat) (turns : List RelayTurn) :
    Execution ChildOutcome := do
  let mut size := initialSize
  let mut previous := 0
  let mut exited : Option (ChildOutcome × Nat) := none
  let mut childEOF := false
  for turn in turns do
    unless previous ≤ turn.monotonicMs do
      throw (Failure.missingEvidence "monotonic launch relay turns")
    previous := turn.monotonicMs
    childEOF := childEOF || turn.childEOF
    if let some (outcome, deadline) := exited then
      if turn.monotonicMs > deadline then return outcome
    if let some outcome := turn.childExit then
      if exited.isNone then exited := some (outcome, turn.monotonicMs + 250)
    if !turn.ptyOutput.isEmpty then Cli.emitBytes host turn.ptyOutput
    if let some (outcome, deadline) := exited then
      if childEOF || turn.monotonicMs ≥ deadline then return outcome
    else
      if turn.outerEOF || turn.disconnected || turn.termination then return .unobserved
      if childEOF then continue
      if let some attachment := turn.attach then
        let some wrapper := wrapper | throw (Failure.missingEvidence "launch wrapper generation")
        try
          attachRelay host wrapper childPid turn.monotonicMs attachment
          Cli.request "reply to Director attachment" ["ok"]
        catch failure =>
          Cli.request "reply to Director attachment" ["error", failure.diagnostics]
      if !turn.input.isEmpty then
        Cli.request "forward outer input to launch PTY" [reprStr turn.input.data]
      if !turn.terminalReply.isEmpty then
        Cli.request "forward terminal reply to launch PTY" [reprStr turn.terminalReply.data]
      if let some next := turn.resize then
        unless next == size do
          Cli.request "resize launch PTY and relay terminal" [toString next.1, toString next.2]
          size := next
  throw (Failure.missingEvidence "terminal launch relay outcome")

structure LaunchEvidence where
  executables : List (String × FileAccess) := []
  prepare : Except String Unit
  rawMode : Except String Unit
  terminalSize : Except String (Nat × Nat)
  spawn : Except String Int
  turns : List RelayTurn := []
  wrapperGeneration : Option String := none
  sessionRemoval : Except String Unit := .ok ()
  ptyCleanup : List String := []
  sessionPreviewAttempt : Option (Storage.PlacementRow × Queue.Attempt) := none

private def retireSessionPreview (rows : Storage.Rows) (session : Storage.DirectorSession)
    (observed : Option (Storage.PlacementRow × Queue.Attempt)) : Except Broker.Error (List Storage.MessageRow × Option Int) := do
  let some fleetId := session.fleet | return (rows.messages, none)
  let fleet ← Broker.requireLiveFleet rows fleetId
  let placement ← Broker.directorPlacement rows fleet
  unless placement.pane.map (·.paneId) == some session.pane do
    throw (.application "Director placement changed")
  let attempt := observed.bind fun (bound, attempt) =>
    match Storage.decodePlacement bound with
    | .ok prior => if prior = placement then some attempt else none
    | .error _ => none
  (Queue.retire rows.messages fleet.director attempt).mapError .queue

private def cleanupLaunch (evidence : LaunchEvidence) : Execution Unit := do
  Cli.request "release launch PTY and restore terminal" []
  for diagnostic in evidence.ptyCleanup do
    Cli.emitStderr (diagnostic ++ "\n").toUTF8
  if let some generation := evidence.wrapperGeneration then
    let sameGeneration := fun (session : Storage.DirectorSession) => session.generation == generation
    let rows := (← get).storage
    if let some session := rows.sessions.find? sameGeneration then
      Cli.request "remove Director session" [generation]
      let removal := do
        let retired ← (retireSessionPreview rows session evidence.sessionPreviewAttempt).mapError Cli.brokerDetail
        evidence.sessionRemoval
        pure retired
      match removal with
      | .error cause => Cli.emitStderr (s!"Director session cleanup failed: {cause}\n").toUTF8
      | .ok (messages, retired) =>
        modify fun state => { state with storage := {
          rows with messages, sessions := rows.sessions.filter (!sameGeneration ·) } }
        Cli.record (.commit "remove Director session")
        if let some messageId := retired then
          Cli.emitStderr (s!"Director message {messageId}: preview delivery uncertain after session removal\n").toUTF8

def launch (host : CommonHost) (evidence : LaunchEvidence) (inv : Invocation) : Execution Nat := do
  unless host.stdinTerminal && host.stdoutTerminal do
    throw (Failure.app "cafleet launch requires interactive stdin and stdout")
  let herdr ← appResult (Config.readVariable host.environment "HERDR_ENV")
  let tmux ← appResult (Config.readVariable host.environment "TMUX")
  let _ ← appResult (Multiplexer.detect herdr tmux)
  let command ← inv.requiredText "<COMMAND>"
  let path := (host.environment.lookup "PATH").map fun bytes =>
    (String.fromUTF8Lossy bytes).splitOn ":"
  Cli.request "resolve launch executable" [command]
  let executable ← appResult (launchExecutable host.cwd command (path.getD [])
    (fun candidate => (evidence.executables.lookup candidate).getD (.missing "No such file or directory")))
  let argv := executable :: inv.texts "<ARG>"
  Cli.request "prepare launch PTY and relay" []
  appResult evidence.prepare
  let outcome ← try
    Cli.request "install launch signals and enter raw mode" []
    appResult evidence.rawMode
    Cli.request "read launch terminal size" []
    let (rows, columns) ← appResult evidence.terminalSize
    Cli.request "apply launch terminal size" [toString rows, toString columns]
    Cli.request "spawn launch PTY child" argv
    let child ← appResult evidence.spawn
    Cli.request "relay launch PTY" [toString child]
    relay host evidence.wrapperGeneration child (rows, columns) evidence.turns
  catch cause =>
    cleanupLaunch evidence
    throw cause
  cleanupLaunch evidence
  return childStatus outcome

structure LaunchSnapshot where
  identity : Broker.LaunchIdentity
  executableIdentity : ExecutableIdentity
  databaseIdentity : Except String String
  nativePid : Option Int
  fleet : Option Int
  deriving Repr

inductive RegisterCommit where
  | committed
  | activeFailure (cause : String) (rollback : Except String Unit)
  | endedFailure (cause : String) (committed : Bool)

structure CreateEvidence where
  own : ExecutableIdentity
  callerPid : Int
  processes : Int → ProcessObservation
  selectedDatabaseIdentity : String
  attachment : Option (Nat × Int × AttachEvidence) := none
  attach : Except String (Option LaunchSnapshot)
  reread : Except String (Option LaunchSnapshot)
  liveWrapper : Except String (Option String)
  liveChild : Except String (Option String)
  muxAvailable : Except String Unit
  verifyPaneAt : Nat
  paneVerification : List HostObservation
  linuxStatus : Option (Except String ByteArray)
  transactionChecks : Except String Unit
  postNamingChecks : Except String Unit
  monotonicStart : Nat
  naming : List HostObservation
  commit : RegisterCommit
  rollbackOnError : Except String Unit := .ok ()
  bindingReread : Except String (Option (Int × Int))

private def snapshotEqual (a b : LaunchSnapshot) : Bool :=
  a.identity == b.identity && a.executableIdentity.matches b.executableIdentity &&
    a.nativePid == b.nativePid && a.fleet == b.fleet

private def checkSnapshot (own : ExecutableIdentity) (database : String)
    (result : Except String (Option LaunchSnapshot)) : Execution LaunchSnapshot := do
  let some snapshot ← appResult result |
    throw (Failure.app "Director launch not found; select the same database as cafleet launch")
  unless own.matches snapshot.executableIdentity do throw (Failure.app "Director launch executable changed")
  let stored ← appResult (snapshot.databaseIdentity.mapError ("invalid Director database identity: " ++ ·))
  unless database == stored do throw (Failure.app "runtime database identity changed")
  return snapshot

private def renderContext (context : Option Context) : String :=
  match context with
  | none => "none"
  | some value =>
    let q := Formatting.quoteText
    s!"session={q value.session} window_id={q value.window} pane_id={q value.pane}"

private def quoteExtra (character : Char) : Bool :=
  (Formatting.quoteText (String.singleton character)).startsWith "\"\\u{"

def namingDiagnostic (boot : Broker.FleetBootstrap) (server : Server) (context : Context) : String :=
  let q := Formatting.quoteText
  let backend := Multiplexer.token server.kind
  let inspection := if server.kind == .tmux then
      s!"tmux -S {q server.selector} display-message -p -t {q context.window} " ++
        "'#{window_id}|#{window_name}'"
    else s!"herdr --session {q server.selector} tab get {q context.window}"
  s!"fleet create naming attempt: fleet_id={boot.id} backend={backend} server={q server.selector} window_id={q context.window} pane_id={q context.pane} requested_name={q boot.windowName}; the terminal name may have changed. Inspect 'cafleet fleet list' and `{inspection}`. The attempted fleet ID can be reused after rollback."

private def createdOutput (created : Broker.CreatedFleet) (json : Bool) : Formatting.Result :=
  if !json then .text s!"{created.fleet.id} director={created.director.id}"
  else
    let fleet := created.fleet
    let director := created.director
    let placement := created.placement
    let textOrNull := fun text => text.map Wire.Value.str |>.getD .null
    let placed := Wire.Value.obj [("backend", .str placement.backend),
      ("mux_session", .str placement.session),
      ("mux_window_id", textOrNull (placement.pane.map (·.windowId))),
      ("mux_window_name", textOrNull (placement.pane.map (·.windowName))),
      ("window_ordinal", .num (Lean.JsonNumber.fromInt placement.ordinal)),
      ("column_side", .str (if placement.side == .left then "left" else "right")),
      ("mux_pane_id", textOrNull (placement.pane.map (·.paneId))),
      ("coding_agent", .str placement.agent), ("created_at", .str placement.createdAt)]
    .json (.obj [("fleet_id", .num (Lean.JsonNumber.fromInt fleet.id)),
      ("name", .str fleet.name), ("created_at", .str fleet.createdAt),
      ("director", .obj [("member_id", .num (Lean.JsonNumber.fromInt director.id)),
        ("name", .str director.name), ("description", .str director.description),
        ("status", .str director.status), ("registered_at", .str director.registeredAt),
        ("kind", .str "director"), ("placement", placed), ("runtime", .null)])])

def create (host : CommonHost) (evidence : CreateEvidence) (inv : Invocation) : Execution Nat := do
  let name ← inv.requiredText "--name"
  let requested ← inv.requiredText "--coding-agent"
  Cli.request "walk process ancestry" [toString evidence.callerPid]
  let walk := ancestry evidence.callerPid fun pid => observedProcess pid (evidence.processes pid)
  let (wrapper, nativeBranch) ← appResult (discover evidence.own walk)
  Cli.request "read launch ancestor generation" [toString wrapper.pid]
  let some generation ← appResult wrapper.generation |
    throw (Failure.app "cafleet launch ancestor exited")
  Cli.request "attach Director relay" [toString wrapper.pid, generation, requested,
    evidence.selectedDatabaseIdentity]
  if let some (now, childPid, observed) := evidence.attachment then
    unless observed.databaseIdentity == evidence.selectedDatabaseIdentity do
      throw (Failure.app "runtime database identity changed")
    unless observed.agent == requested do throw (Failure.app "coding agent does not match cafleet launch")
    attachRelay host generation childPid now observed
  let launch ← checkSnapshot evidence.own evidence.selectedDatabaseIdentity evidence.attach
  let some nativePid := launch.nativePid |
    throw (Failure.app "cafleet launch is still starting; retry fleet create")
  if launch.identity.nativeGeneration.isEmpty then
    throw (Failure.app "cafleet launch is still starting; retry fleet create")
  unless requested == launch.identity.agent do throw (Failure.app "coding agent does not match cafleet launch")
  unless nativeBranch.pid == nativePid do throw (Failure.app "caller is not descended from the native Director")
  if let some (pid, label) := sharedAncestor (walk.chain.dropWhile (·.pid != wrapper.pid)) then
    throw (Failure.app ("cafleet fleet create " ++ sharedRefusal pid label))
  Cli.request "reread Director binding and process generations" [generation]
  let current ← checkSnapshot evidence.own evidence.selectedDatabaseIdentity evidence.reread
  let wrapperLive ← appResult evidence.liveWrapper
  let childLive ← appResult evidence.liveChild
  unless snapshotEqual launch current && current.identity.generation == generation &&
      wrapperLive == some generation &&
      childLive == some launch.identity.nativeGeneration do
    throw (Failure.app "Director launch identity changed")
  let db := (← get).storage
  if let some active := current.fleet then
    let fleet ← brokerResult (Broker.requireLiveFleet db active)
    throw (Failure.app s!"cafleet launch already bound to fleet {active} director={fleet.director}")
  let kind ← appResult (Multiplexer.recorded launch.identity.backend)
  let server : Server := ⟨kind, launch.identity.server⟩
  let expected : Context := ⟨launch.identity.session, launch.identity.windowId, launch.identity.paneId⟩
  if let some (_, childPid, observed) := evidence.attachment then
    unless childPid == nativePid && observed.generation == launch.identity.nativeGeneration &&
        observed.server == server && observed.context == expected do
      throw (Failure.app "Director launch identity changed")
  Cli.request "check multiplexer availability" [Multiplexer.token server.kind, server.selector]
  appResult evidence.muxAvailable
  let inspectPane : Multiplexer.Operation (Option Int) := do
    let actual ← Multiplexer.readPaneContext server none expected.pane quoteExtra
    unless actual == some expected do
      throw { message := "cafleet fleet create pane context does not match cafleet launch" }
    Multiplexer.readPanePid server none expected.pane quoteExtra
  let (observed, trace) ← appResult (Multiplexer.runOperation evidence.verifyPaneAt
    evidence.paneVerification inspectPane)
  for request in trace.requests do Cli.request "multiplexer command" request.argv
  for diagnostic in trace.diagnostics do Cli.emitStderr (diagnostic ++ "\n").toUTF8
  let panePid ← appResult (observed.mapError (·.render))
  let nested ← if panePid.isSome then
    Cli.request "inspect PID namespace" []
    match evidence.linuxStatus with
    | none => pure false
    | some status => do
      let text ← appResult ((status.bind fun bytes =>
        Backend.orError (String.fromUTF8? bytes) "stream did not contain valid UTF-8").mapError
          ("cannot read /proc/self/status: " ++ ·))
      appResult (linuxNested text)
  else pure false
  match verifyPane walk server expected.pane (.ok panePid) (.ok nested) with
  | .error _ => throw (Failure.app "cafleet fleet create cannot verify cafleet launch pane")
  | .ok () => pure ()
  Cli.request "begin fleet registration" []
  let rollbackFailure : Execution String := do
    Cli.request "rollback fleet registration" []
    return match evidence.rollbackOnError with
      | .ok () => ""
      | .error detail => s!"rolling back fleet registration failed: {detail}\n"
  let boot ← try
      appResult evidence.transactionChecks
      brokerResult (Broker.verifyUnbound db launch.identity)
      brokerResult (Broker.allocateFleet db name host.wallTime.stamp)
    catch failure =>
      let rollback ← rollbackFailure
      throw { failure with diagnostics := failure.diagnostics ++ rollback }
  let naming := Multiplexer.observeNaming server evidence.monotonicStart expected boot.windowName quoteExtra
  let register : Execution Formatting.Result := do
    let (observed, trace) ← appResult (Multiplexer.runOperation evidence.monotonicStart evidence.naming naming)
    for request in trace.requests do
      Cli.request "multiplexer command" request.argv
    for diagnostic in trace.diagnostics do Cli.emitStderr (diagnostic ++ "\n").toUTF8
    let (actual, context) ← appResult (observed.mapError (·.render))
    unless actual == boot.windowName do
      throw (Failure.app s!"Director window name verification failed: expected {Formatting.quoteText boot.windowName}, found {Formatting.quoteText actual}")
    unless context == some expected do
      throw (Failure.app s!"Director pane context changed during window naming: expected {renderContext (some expected)}, found {renderContext context}")
    Cli.request "recheck and bind Director launch" [generation, toString boot.id]
    appResult evidence.postNamingChecks
    let registered ← match Broker.registerFleet db boot launch.identity
      ⟨actual, context.map fun value => (value.session, value.window, value.pane)⟩ with
    | .ok value => pure value
    | .error (.broker cause) => throw (brokerFailure cause)
    | .error (.windowName wanted found) =>
      throw (Failure.app s!"Director window name verification failed: expected {Formatting.quoteText wanted}, found {Formatting.quoteText found}")
    | .error (.paneContext _ _) =>
      throw (Failure.app "Director pane context changed during window naming")
    let (after, created) := registered
    let output := createdOutput created (inv.flag "--json")
    let _ ← appResult (Formatting.render output)
    Cli.request "commit fleet registration" [toString boot.id]
    match evidence.commit with
    | .committed =>
      modify fun state => { state with storage := after }
      Cli.record (.commit "fleet registration")
      return output
    | .activeFailure cause rollback =>
      Cli.request "rollback fleet registration" []
      let suffix := match rollback with
        | .ok () => ""
        | .error detail => s!"rolling back fleet registration failed: {detail}\n"
      throw (Failure.app cause suffix)
    | .endedFailure cause committed =>
      if committed then
        modify fun state => { state with storage := after }
        Cli.record (.commit "fleet registration")
      throw (Failure.app cause "fleet registration outcome is unconfirmed: SQLite ended the transaction after a failed commit\n")
  let output ← try register catch failure =>
    let didCommit := (← get).effects.any fun effect =>
      match effect with
      | .request operation _ => operation == "commit fleet registration"
      | _ => false
    let rollback ← if didCommit then pure "" else rollbackFailure
    Cli.request "read Director launch binding after naming error" [generation]
    let binding := match evidence.bindingReread with
      | .ok none => ""
      | .ok (some (fleet, director)) =>
        s!"cafleet launch is bound to fleet {fleet} director={director}; inspect 'cafleet fleet list' before retrying\n"
      | .error cause => s!"cannot confirm registration: {cause}; check 'cafleet fleet list' with the selected database\n"
    throw { failure with diagnostics :=
      failure.diagnostics ++ rollback ++ binding ++ namingDiagnostic boot server expected ++ "\n" }
  Cli.emit host output
  return 0

structure LockObservation where
  path : String
  atMs : Nat
  result : Multiplexer.Lock.Attempt
  unheldDescriptor : Option Nat := none

structure DeletionRound where
  read : Member.TeardownRead
  paneLocks : List LockObservation

inductive OwnerShutdown where
  | confirmed
  | incomplete (diagnostics : List String)

structure MemberCleanup where
  reads : Member.TeardownReads := {}
  ownerProcess : Except String Lifecycle.ProcessEvidence
  shutdown : Except String OwnerShutdown
  recovered : Except String Member.TeardownRecovery
  close : List HostObservation
  finalize : Except String Unit
  restore : List HostObservation

structure DeleteEvidence where
  canonicalDatabase : Except String String
  now : Nat
  signalMask : Multiplexer.Lock.SignalMask
  maskSetup : Except String Unit
  deferredSignals : List Multiplexer.Lock.Signal := []
  rounds : List DeletionRound
  layoutLock : List LockObservation
  preflightRead : Member.TeardownRead := .unchanged
  preflight : Except String Unit
  cleanup : List (Int × MemberCleanup)
  finalRead : Member.TeardownRead := .unchanged
  finalCommit : Except String Unit

private def paneLocks (placements : List Storage.PlacementRow) (canonical : Except String String) :
    Except String (List Multiplexer.Lock.DeleteLock) :=
  placements.filterMapM fun placement => do
    let some pane := placement.paneId | return none
    let scope := Multiplexer.Lock.Scope.pane placement.backend placement.session pane
    let path ← Multiplexer.Lock.path scope canonical
    return some ⟨path, placement.member, scope⟩

private def takeLock (scope : Multiplexer.Lock.Scope) (path : Multiplexer.Lock.Path)
    (started deadline : Nat) (busyMessage : String) (observations : List LockObservation) :
    Execution (Nat × Nat × List LockObservation) := do
  let mut now := started
  for (sample, index) in observations.zipIdx do
    unless sample.path == path.filename && now ≤ sample.atMs && sample.atMs ≤ deadline do
      throw (Failure.missingEvidence s!"lock observation for {path.filename}")
    Cli.request "create lock directory" [path.directory]
    match sample.result with
    | .directoryFailed _ => pure ()
    | _ =>
      Cli.request "open lock descriptor" [path.filename, "read-write", "create", "no-truncate", "0600"]
      match sample.result with
      | .openFailed _ => pure ()
      | _ => Cli.request "flock lock descriptor" [path.filename, "exclusive", "nonblocking"]
    match sample.result with
    | .busy | .flockFailed _ =>
      let some descriptor := sample.unheldDescriptor |
        throw (Failure.missingEvidence s!"unheld descriptor for {path.filename}")
      Cli.request "close lock descriptor" [path.filename, toString descriptor]
    | _ => pure ()
    match ← appResult (Multiplexer.Lock.checkAttempt scope path sample.result) with
    | some descriptor => return (sample.atMs, descriptor, observations.drop (index + 1))
    | none =>
      match Multiplexer.Lock.onBusy .deletion sample.atMs deadline with
      | .retryAt next =>
        Cli.request "wait for pane lock retry" [toString next]
        now := next
      | _ => throw (Failure.app busyMessage)
  throw (Failure.missingEvidence s!"lock attempt for {path.filename}")

private def withDescriptor (path : Multiplexer.Lock.Path) (fd : Nat) (action : Execution α) :
    Execution α := do
  let release := Cli.request "close lock descriptor" [path.filename, toString fd]
  let value ← try action catch failure =>
    unless Cli.terminated failure do release
    throw failure
  release
  return value

private def withPaneLocks (fleet : Int) (deadline : Nat)
    (locks : List Multiplexer.Lock.DeleteLock) (started : Nat) (observations : List LockObservation)
    (action : Nat → Execution α) : Execution α := do
  let release (guards : List (Multiplexer.Lock.Path × Nat)) : Execution Unit :=
    guards.forM fun (path, fd) => Cli.request "close lock descriptor" [path.filename, toString fd]
  let mut guards := []
  let mut now := started
  let mut pending := observations
  for lock in locks do
    let busy := s!"fleet {fleet} pane input remained busy for 5 seconds at member {lock.memberId}; fleet was not deleted."
    let (atMs, fd, remaining) ← try takeLock lock.scope lock.path now deadline busy pending catch failure =>
      unless Cli.terminated failure do release guards
      throw failure
    guards := guards ++ [(lock.path, fd)]
    now := atMs
    pending := remaining
  let value ← try
    unless pending.isEmpty do throw (Failure.missingEvidence "pane-lock trace with no unused observations")
    action now
  catch failure =>
    unless Cli.terminated failure do release guards
    throw failure
  release guards
  return value

private def cleanupMember (server : Server) (deadline started : Nat)
    (placement : Storage.PlacementRow) (target : Member.DeletionTarget)
    (scope : Execution Unit) (evidence : MemberCleanup) : Execution (Nat × List String) := do
  let member := placement.member
  let some pane := placement.paneId | throw (Failure.missingEvidence "concrete member pane")
  let some window := placement.windowId | throw (Failure.missingEvidence "concrete member window")
  Cli.request "revalidate member before cleanup" [toString member]
  let mut pinned ← target.revalidate evidence.reads.beforeCleanup "before cleanup"
  scope
  if let some selected := pinned.run then
    if ← Member.liveDeletionOwner selected evidence.ownerProcess then
      Cli.request "request runner shutdown" [toString member, toString deadline]
      match ← appResult evidence.shutdown with
      | .confirmed => pure ()
      | .incomplete diagnostics =>
        throw (Failure.app s!"member {member} child cleanup remains unconfirmed: {String.intercalate "; " diagnostics}; inspect with cafleet doctor")
    Cli.request "revalidate runtime owner before recovery" [toString member]
    pinned ← pinned.revalidate evidence.reads.beforeRecovery "during cleanup"
    scope
    Cli.request "recover member run" [toString member, toString deadline]
    pinned ← Member.recoverDeletionTarget pinned (← appResult evidence.recovered)
  Cli.request "revalidate member before pane close" [toString member]
  let _ ← pinned.revalidate evidence.reads.beforeClose "before pane close"
  scope
  let (close, trace) ← appResult (Multiplexer.runOperation started evidence.close
    (Multiplexer.closePane server (some deadline) pane))
  for request in trace.requests do Cli.request "multiplexer command" request.argv
  for diagnostic in trace.diagnostics do Cli.emitStderr (diagnostic ++ "\n").toUTF8
  let _ ← appResult (close.mapError fun error =>
    s!"pane {pane} could not be closed: {error.render}. Verify with 'cafleet doctor'.")
  Cli.request "finalize member deregistration" [toString member, toString (max deadline (trace.now + 1000))]
  pinned.revalidateClosedPane evidence.reads.afterClose pane
  appResult (evidence.finalize.mapError
    (fun cause => s!"pane {pane} was closed, but deregister failed: {cause}"))
  let (updated, deleted) ← brokerResult (Broker.deregisterMember (← get).storage member)
  unless deleted do throw (Failure.app s!"pane {pane} was closed, but deregistration changed no rows")
  modify fun state => { state with storage := updated }
  Cli.record (.commit "member deregistration")
  let (restored, restoreTrace) ← appResult (Multiplexer.runOperation trace.now evidence.restore
    (Multiplexer.restoreWindow server (some deadline) window quoteExtra))
  for request in restoreTrace.requests do Cli.request "multiplexer command" request.argv
  let warnings := match restored with
    | .ok () => []
    | .error cause => [s!"Member {member} was deregistered; optional layout restoration failed: {cause.render}"]
  return (restoreTrace.now, restoreTrace.diagnostics ++ warnings)

private def concrete (db : Storage.Rows) (fleet : Int) : List Storage.PlacementRow :=
  (db.placements.filter fun placement => placement.paneId.isSome &&
    db.members.any (fun member => member.id == placement.member && member.fleet == fleet &&
      member.status == "active")).mergeSort (fun left right => left.member ≤ right.member)

private def trimLastDots (detail : String) : String :=
  String.ofList (detail.toList.reverse.dropWhile (· == '.')).reverse

private def deleteOutput (fleet : Int) (count : Nat) (members : List (Int × String)) (json : Bool) :
    Formatting.Result :=
  let ordered := members.mergeSort fun left right => left.1 ≤ right.1
  if json then
    .json (.obj [("fleet_id", .num (Lean.JsonNumber.fromInt fleet)),
      ("deregistered_count", .num (Lean.JsonNumber.fromNat count)),
      ("members", .arr (ordered.map fun (id, pane) =>
        .obj [("member_id", .num (Lean.JsonNumber.fromInt id)), ("pane_status", .str pane)]))])
  else
    .text (String.intercalate "\n" (s!"Deleted fleet {fleet}. Deregistered {count} members." ::
      ordered.map (fun (id, pane) => s!"  member {id}: {pane}")))

private def validateFleetScope (id : Int) (remaining : List Storage.PlacementRow) : Execution Unit := do
  unless concrete (← get).storage id == remaining do
    throw (Failure.app s!"fleet {id} placement or runtime ownership changed during cleanup; fleet was not deleted.")

private def fleetTargets (fleet : Storage.Fleet) (placements : List Storage.PlacementRow) :
    Execution (List (Int × Member.DeletionTarget)) :=
  placements.filterMapM fun placement => do
    if placement.member == fleet.director then return none
    return some (placement.member, ← Member.deletionTarget placement.member)

private def commitDeletion (host : CommonHost) (fleet : Storage.Fleet) (remaining : List Storage.PlacementRow)
    (statuses : List (Int × String)) (evidence : DeleteEvidence) (deadline : Nat) (json : Bool) :
    Execution (Formatting.Result × Option Int) := do
  let id := fleet.id
  Cli.request "finalize fleet deregistration" [toString id, toString deadline]
  evidence.finalRead.apply
  validateFleetScope id remaining
  let afterMembers : Storage.Rows := (← get).storage
  let pending := afterMembers.members.filter fun member =>
    member.fleet == id && member.id != fleet.director && member.status == "active"
  let (after, (count, retired)) ← brokerResult (Broker.deleteFleet afterMembers id host.wallTime.stamp)
  appResult evidence.finalCommit
  modify fun state => { state with storage := after }
  Cli.record (.commit "fleet deregistration")
  let allStatuses := statuses ++ pending.map (fun member => (member.id, "(pending — no pane)"))
  return (deleteOutput id (count + statuses.length) allStatuses json, retired)

private def finalizeDelete (host : CommonHost) (fleet : Storage.Fleet) (snapshot : List Storage.PlacementRow)
    (targets : List (Int × Member.DeletionTarget))
    (evidence : DeleteEvidence) (started deadline : Nat) (json : Bool) :
    Execution (Except Failure (Formatting.Result × Option Int) × List String) := do
  let id := fleet.id
  let candidates ← appResult (paneLocks snapshot evidence.canonicalDatabase)
  let workers := candidates.filter (·.memberId != fleet.director)
  let ordered := workers.mergeSort fun left right =>
    left.path.filename < right.path.filename ||
      (left.path.filename == right.path.filename && left.memberId ≤ right.memberId)
  let mut statuses : List (Int × String) := []
  let mut now := started
  let mut remaining := snapshot
  let mut warnings := []
  let server ← if workers.isEmpty then pure none else do
    evidence.preflightRead.apply
    validateFleetScope id snapshot
    let director ← brokerResult (Broker.directorPlacement (← get).storage fleet)
    Cli.request "preflight fleet multiplexer" [toString id, director.backend, director.server]
    appResult evidence.preflight
    let kind ← appResult (Multiplexer.recorded director.backend)
    pure (some (⟨kind, director.server⟩ : Server))
  for lock in ordered do
    let member := lock.memberId
    let result : Except Failure (String × Nat × List String) ← try
      let some placement := snapshot.find? (fun row => row.member == member) |
        throw (Failure.missingEvidence "locked placement")
      let some pane := placement.paneId | throw (Failure.missingEvidence "locked pane")
      let some cleanup := evidence.cleanup.lookup member |
        throw (Failure.missingEvidence s!"teardown evidence for member {member}")
      let some target := targets.lookup member |
        throw (Failure.missingEvidence s!"locked deletion target for member {member}")
      let some pinned := server | throw (Failure.missingEvidence "preflighted fleet multiplexer")
      let (finished, notes) ← cleanupMember pinned deadline now placement target
        (validateFleetScope id remaining) cleanup
      pure (.ok (pane, finished, notes))
    catch failure => pure (.error failure)
    match result with
    | .ok (pane, finished, notes) =>
      now := finished
      warnings := warnings ++ notes
      statuses := statuses ++ [(member, pane ++ " (killed)")]
      remaining := remaining.filter (·.member != member)
    | .error failure =>
      if Cli.terminated failure then throw failure
      let prior := if statuses.isEmpty then "none" else
        String.intercalate ", " (statuses.map (toString ∘ Prod.fst))
      let cause := (failure.diagnostics.drop 7).trimAscii.toString
      let failure := { failure with diagnostics := (Failure.app
        s!"fleet {id} was not deleted: member {member}: {trimLastDots cause}. Members already deleted: {prior}.").diagnostics }
      return (.error failure, warnings)
  let result ← try
    pure (.ok (← commitDeletion host fleet remaining statuses evidence deadline json))
  catch failure => pure (.error failure)
  return (result, warnings)

private def deleteWithLocks (host : CommonHost) (fleet : Storage.Fleet)
    (evidence : DeleteEvidence) (json : Bool) :
    Execution (Except Failure (Formatting.Result × Option Int) × List String) := do
  let id := fleet.id
  let startRows := (← get).storage
  let mut snapshot := concrete startRows id
  let deadline := evidence.now + 5000
  let mut now := evidence.now
  for round in evidence.rounds do
    if now ≥ deadline then throw (Failure.app "operation exceeded its deadline")
    let candidates ← appResult (paneLocks snapshot evidence.canonicalDatabase)
    let ordered := Multiplexer.Lock.deletionLockOrder candidates
    let targets ← fleetTargets fleet snapshot
    let (atMs, formatted) ← withPaneLocks id deadline ordered now round.paneLocks fun paneAcquired => do
      Cli.request "revalidate fleet placement set" [toString id]
      round.read.apply
      let fresh := concrete (← get).storage id
      let rechecked ← fleetTargets fleet fresh
      unless fresh == snapshot && targets.all (fun (member, target) =>
          (rechecked.lookup member).any target.matches) do
        return (paneAcquired, none)
      let layout ← appResult (Multiplexer.Lock.path (.fleet id) evidence.canonicalDatabase)
      let layoutBound := Multiplexer.Lock.waitBound .layout paneAcquired 0
      let (layoutAcquired, fd, remaining) ← takeLock (.fleet id) layout paneAcquired layoutBound
        s!"fleet {id} pane layout remained busy for 60 seconds; fleet was not deleted." evidence.layoutLock
      withDescriptor layout fd do
        unless remaining.isEmpty do
          throw (Failure.missingEvidence "layout-lock trace with no unused observations")
        let deadline := Multiplexer.Lock.deletionDeadline deadline paneAcquired layoutAcquired
        let formatted ← finalizeDelete host fleet snapshot rechecked evidence layoutAcquired deadline json
        return (layoutAcquired, some formatted)
    if let some output := formatted then
      return output
    if atMs ≥ deadline then
      throw (Failure.app "operation exceeded its deadline")
    snapshot := concrete (← get).storage id
    now := min deadline (atMs + 50)
    Cli.request "wait for fleet placement retry" [toString now]
    if now == deadline then throw (Failure.app "operation exceeded its deadline")
  throw (Failure.missingEvidence "stable fleet placement set")

def delete (host : CommonHost) (evidence : Option DeleteEvidence) (inv : Invocation) : Execution Nat := do
  let id ← inv.requiredInteger "<FLEET_ID>"
  let fleet ← brokerResult (Broker.requireFleet (← get).storage id)
  let json := inv.flag "--json"
  if fleet.deletedAt.isSome then
    Cli.emit host (deleteOutput id 0 [] json)
    return 0
  let some evidence := evidence | throw (Failure.missingEvidence "fleet delete")
  if evidence.deferredSignals.contains .kill then
    throw (Failure.missingEvidence "SIGKILL must be represented as a forced process exit")
  let ((outcome, warnings), _) ← Cli.withTerminationSpan evidence.signalMask evidence.maskSetup
    evidence.deferredSignals (deleteWithLocks host fleet evidence json)
  for warning in warnings do Cli.emitStderr (warning ++ "\n").toUTF8
  let (output, retired) ← liftExcept outcome
  if let some messageId := retired then
    Cli.emitStderr (s!"Director message {messageId}: preview delivery uncertain after fleet deletion\n").toUTF8
  Cli.emit host output
  return 0

def showResult (fleet : Storage.Fleet) (json : Bool) : Formatting.Result :=
  if json then .json (.obj [("fleet_id", .num (Lean.JsonNumber.fromInt fleet.id)),
      ("name", .str fleet.name), ("created_at", .str fleet.createdAt),
      ("deleted_at", fleet.deletedAt.map Wire.Value.str |>.getD .null),
      ("director_member_id", .num (Lean.JsonNumber.fromInt fleet.director))])
  else .text (s!"fleet_id: {fleet.id}\nname: {fleet.name}\ncreated_at: {fleet.createdAt}" ++
    (fleet.deletedAt.map (fun timestamp => s!"\ndeleted_at: {timestamp}") |>.getD ""))

def listResult (fleets : List Broker.FleetSummary) (json : Bool) : Formatting.Result :=
  if json then .json (.arr (fleets.map fun row =>
    .obj [("fleet_id", .num (Lean.JsonNumber.fromInt row.fleet.id)),
      ("name", .str row.fleet.name), ("created_at", .str row.fleet.createdAt),
      ("director_member_id", .num (Lean.JsonNumber.fromInt row.fleet.director)),
      ("member_count", .num (Lean.JsonNumber.fromNat row.memberCount))]))
  else if fleets.isEmpty then .text "No fleets found."
  else .text (String.intercalate "\n" ("FLEET_ID DIRECTOR NAME MEMBERS CREATED_AT" ::
    fleets.map fun row =>
      s!"{row.fleet.id} {row.fleet.director} {row.fleet.name} {row.memberCount} {row.fleet.createdAt}"))

structure Evidence where
  launch : Option LaunchEvidence := none
  create : Option CreateEvidence := none
  delete : Option DeleteEvidence := none

def execute (host : CommonHost) (evidence : Evidence) (inv : Invocation) : Execution Nat := do
  match inv.command with
  | .launch =>
    let some input := evidence.launch | throw (Failure.missingEvidence "launch")
    launch host input inv
  | .fleetCreate =>
    let some input := evidence.create | throw (Failure.missingEvidence "fleet create")
    create host input inv
  | .fleetDelete => delete host evidence.delete inv
  | .fleetList =>
    let rows ← brokerResult (Broker.listFleets (← get).storage)
    Cli.emit host (listResult rows (inv.flag "--json"))
    return 0
  | .fleetShow =>
    let id ← inv.requiredInteger "<FLEET_ID>"
    Cli.request "read fleet" [toString id]
    let row ← brokerResult (Broker.requireFleet (← get).storage id)
    Cli.emit host (showResult row (inv.flag "--json"))
    return 0
  | _ => throw (Failure.missingEvidence "a fleet command")

attribute [spec_entry] ancestry linuxProcess linuxNested linuxEntry macParent macArgv macLogin observedProcess
  sharedAncestor sharedRefusal verifyCaller discoverMux
  discover launchExecutable childStatus attachRelay relay launch namingDiagnostic create delete showResult listResult execute

end Cli.Fleet

attribute [guide_entry] Cli.Fleet.namingDiagnostic Cli.Fleet.create Cli.Fleet.attachRelay
  Cli.Fleet.launchExecutable Cli.Fleet.childStatus Cli.Fleet.relay Cli.Fleet.launch
  Cli.Fleet.discoverMux Cli.Fleet.observedProcess Cli.Fleet.macLogin Cli.Fleet.macArgv
  Cli.Fleet.verifyCaller Cli.Fleet.execute Cli.Fleet.discover Cli.Fleet.listResult
  Cli.Fleet.showResult Cli.Fleet.delete
