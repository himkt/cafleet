import Spec.Guide

namespace Config

abbrev Environment := List (String × ByteArray)

inductive Backend where
  | claude
  | codex
  | opencode
  deriving DecidableEq, Repr

def Backend.name : Backend → String
  | .claude => "claude"
  | .codex => "codex"
  | .opencode => "opencode"

def Backend.variable : Backend → String
  | .claude => "CLAUDE_CONFIG_DIR"
  | .codex => "CODEX_HOME"
  | .opencode => "OPENCODE_CONFIG_DIR"

def Backend.defaultDirectory : Backend → String
  | .claude => ".claude"
  | .codex => ".codex"
  | .opencode => ".config/opencode"

def readVariable (environment : Environment) (name : String) : Except String (Option String) := do
  match environment.lookup name with
  | none => pure none
  | some bytes =>
    match String.fromUTF8? bytes with
    | some text => pure (some text)
    | none => throw s!"{name} is not valid UTF-8"

def home (environment : Environment) : Except String String := do
  match ← readVariable environment "HOME" with
  | some directory =>
    if directory.startsWith "/" then pure directory
    else throw s!"HOME must be an absolute path (got '{directory}')"
  | none => throw "HOME is not set"

def joinPath (directory relative : String) : String :=
  if directory.isEmpty || directory.endsWith "/" then directory ++ relative
  else directory ++ "/" ++ relative

structure BackendPaths where
  base : String
  skills : String
  override : Option (String × String)
  deriving DecidableEq, Repr

def resolveAtHome (environment : Environment) (backend : Backend) (directory : String) :
    Except String BackendPaths := do
  let name := backend.variable
  let value ← readVariable environment name
  let base ← match value with
    | none => pure (joinPath directory backend.defaultDirectory)
    | some path =>
      if path.startsWith "/" then pure path
      else throw s!"{name} must be an absolute path (got '{path}')"
  let skillsBase := if backend == .opencode then joinPath directory backend.defaultDirectory
    else base
  pure ⟨base, joinPath skillsBase "skills", value.map (name, ·)⟩

def resolveBackend (environment : Environment) (backend : Backend) :
    Except String BackendPaths := do
  resolveAtHome environment backend (← home environment)

def memberEnvironment (pane : Environment) (paths : BackendPaths) : Environment :=
  match paths.override with
  | none => pane
  | some (name, value) =>
    (name, value.toUTF8) :: pane.filter (fun (key, _) => key != name)

def defaultDatabaseURL (environment : Environment) (version : String) : Except String String :=
  match home environment with
  | .ok directory => .ok s!"sqlite:///{directory}/.local/share/cafleet/cafleet_{version}.db"
  | .error cause => .error (cause ++ "; cannot derive the default database path")

structure Settings where
  databaseURL : String
  explicit : Bool
  deriving DecidableEq, Repr

def selectDatabase (environment : Environment) (version : String) (explicit : Option String) :
    Except String Settings := do
  match explicit with
  | some url => pure ⟨url, true⟩
  | none => pure ⟨← defaultDatabaseURL environment version, false⟩

def databasePath (url : String) : Except String String :=
  match url.dropPrefix? "sqlite:///" with
  | none => .error s!"database URL must use the sqlite scheme (sqlite:///<path>); got '{url}'"
  | some suffix =>
    let path := suffix.toString
    if path.isEmpty || path == ":memory:" then .error "database URL has no file path"
    else .ok path

def sqliteFilename (path : String) : String :=
  if path.startsWith "file:" then "./" ++ path else path

def databaseArgument (canonical : String) (canonicalDefault : Except String String) :
    Option String :=
  match canonicalDefault with
  | .ok path => if path == canonical then none else some ("sqlite:///" ++ canonical)
  | .error _ => some ("sqlite:///" ++ canonical)

def defaultPath (environment : Environment) (version : String) : Except String String := do
  databasePath (← defaultDatabaseURL environment version)

structure Canonicalization where
  path : String
  result : Except String String

def compareDefault (environment : Environment) (version canonical : String)
    (reply : Canonicalization) : Except String (Option String) := do
  let requested ← defaultPath environment version
  unless reply.path == requested do
    throw "default database canonicalization response does not match the request"
  pure (databaseArgument canonical reply.result)

def spawnDatabase (environment : Environment) (version canonical : String)
    (reply : Canonicalization) : Except String String := do
  return (← compareDefault environment version canonical reply).getD "default"

def actionDatabase (environment : Environment) (version canonical : String)
    (reply : Canonicalization) : Except String (List String) := do
  match ← compareDefault environment version canonical reply with
  | none => pure []
  | some url => pure ["--database-url", url]

inductive Multiplexer where
  | tmux
  | herdr
  deriving DecidableEq, Repr

structure MuxServer where
  backend : Multiplexer
  server : String
  deriving DecidableEq, Repr

inductive ServerSource where
  | registration (verifiedLaunch : MuxServer)
  | existingPane (placement : MuxServer)
  deriving DecidableEq, Repr

def operationServer : ServerSource → MuxServer
  | .registration verifiedLaunch => verifiedLaunch
  | .existingPane placement => placement

def remaining (deadline now : Nat) : Except String Nat :=
  if now < deadline then .ok (deadline - now) else .error "operation exceeded its deadline"

def boundedWait (deadline now limit : Nat) : Except String Nat :=
  (remaining deadline now).map (min limit)

theorem remaining_at_deadline (deadline : Nat) :
    remaining deadline deadline = .error "operation exceeded its deadline" := by
  simp [remaining]

theorem boundedWait_le_limit (deadline now limit budget : Nat)
    (h : boundedWait deadline now limit = .ok budget) : budget ≤ limit := by
  by_cases due : now < deadline
  · simp [boundedWait, remaining, due, Except.map] at h
    exact h ▸ Nat.min_le_left _ _
  · simp [boundedWait, remaining, due, Except.map] at h

theorem explicit_database_skips_home (environment : Environment) (version url : String) :
    selectDatabase environment version (some url) = .ok ⟨url, true⟩ := rfl

inductive OwnedResource where
  | lock (lease : Nat)
  | descriptor (generation : Nat)
  deriving DecidableEq

def cleanupComplete (owned released : List OwnedResource) : Bool :=
  owned.all (fun resource => released.contains resource)

attribute [spec_entry] readVariable resolveBackend memberEnvironment selectDatabase
  databasePath sqliteFilename defaultPath spawnDatabase actionDatabase operationServer
  remaining boundedWait remaining_at_deadline boundedWait_le_limit explicit_database_skips_home
  cleanupComplete

end Config

attribute [guide_entry] Config.readVariable Config.resolveBackend Config.memberEnvironment
  Config.selectDatabase Config.databasePath Config.sqliteFilename Config.defaultPath
  Config.operationServer Config.remaining Config.boundedWait Config.remaining_at_deadline
  Config.boundedWait_le_limit Config.cleanupComplete
