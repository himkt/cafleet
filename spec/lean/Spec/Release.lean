import Spec.Config

namespace Release

structure File where
  path : String
  bytes : ByteArray
  deriving BEq

inductive EntryKind where
  | directory
  | file (bytes : ByteArray)
  | unreadable (cause : String)

structure Entry where
  components : List ByteArray
  kind : EntryKind

abbrev Tree := Except String (List Entry)

private def visiblePath : List ByteArray → Except String (Option (List String))
  | [] => .ok (some [])
  | bytes :: rest => do
    let some name := String.fromUTF8? bytes | throw "asset name is not valid UTF-8"
    if name.startsWith "." then pure none
    else if name.isEmpty || name.contains '/' || name.toList.any (fun c => c.toNat == 0) then
      throw "invalid asset path component"
    else
      return (← visiblePath rest).map (name :: ·)

def collectAssets (tree : Tree) : Except String (List File) := do
  let mut files := []
  for entry in (← tree) do
    if let some parts ← visiblePath entry.components then
      if parts.isEmpty then throw "asset entry needs a relative path"
      let path := String.intercalate "/" parts
      match entry.kind with
      | .directory => pure ()
      | .unreadable cause => throw s!"cannot read {path}: {cause}"
      | .file bytes => files := ⟨path, bytes⟩ :: files
  if files.isEmpty then throw "asset tree is empty"
  let ordered := files.mergeSort (fun a b => a.path ≤ b.path)
  if (ordered.map File.path).Nodup then pure ordered
  else throw "duplicate asset path"

structure Embedded where
  schema : ByteArray
  skills : List File
  presets : List File
  extensions : List File
  deriving BEq

structure Inputs where
  version : String
  schema : ByteArray
  skills : Tree
  presets : Tree
  extensions : Tree
  opencodeModes : List String

private def schemaWhitespace (character : Char) : Bool :=
  let n := character.toNat
  (9 ≤ n && n ≤ 13) || n == 32 || n == 133 || n == 160 || n == 5760 ||
    (8192 ≤ n && n ≤ 8202) || n == 8232 || n == 8233 || n == 8239 || n == 8287 ||
    n == 12288

def embed (inputs : Inputs) : Except String Embedded := do
  let some sql := String.fromUTF8? inputs.schema | throw "spec/schema.sql: invalid UTF-8"
  if sql.toList.all schemaWhitespace then throw "spec/schema.sql: empty SQL"
  return ⟨inputs.schema, ← collectAssets inputs.skills, ← collectAssets inputs.presets,
    ← collectAssets inputs.extensions⟩

def versionLine (version : String) : String :=
  s!"cafleet {version}\n"

def archiveName (version target : String) : String :=
  s!"cafleet-v{version}-{target}.tar.gz"

structure Package where
  tag : String
  name : String
  files : List File

def packageMatches (version target : String) (executable : ByteArray) (package : Package) :
    Bool :=
  package.tag == version && package.name == archiveName version target &&
    package.files == [⟨"cafleet", executable⟩]

structure Build where
  exitCode : Nat
  executable : ByteArray
  embedded : Embedded
  versionOutput : ByteArray
  readPaths : List String
  availablePaths : List String
  availableTools : List String
  executedTools : List String
  automaticProvisioning : Bool

private def excludedPath (path : String) : Bool :=
  path == "SPEC.md" || path == "spec/SPEC.md" || path == "spec/terminal-vectors.json" ||
    ["spec/lean", "assets/conformance/screens", "docs/build"].any
      (fun root => path == root || path.startsWith (root ++ "/"))

private def proofTool (tool : String) : Bool :=
  tool == "lean" || tool == "lake"

def buildMatches (version : String) (expected : Embedded) (stripped : Bool) (build : Build) :
    Bool :=
  build.exitCode == 0 && !build.executable.isEmpty && build.embedded == expected &&
    build.versionOutput == (versionLine version).toUTF8 &&
    !build.readPaths.any excludedPath && !build.executedTools.any proofTool &&
    (!stripped || (!build.availablePaths.any excludedPath &&
      !build.availableTools.any proofTool && !build.automaticProvisioning))

inductive SetupEffect where
  | removeSkill (root : String)
  | createParents (target : String)
  | removeTarget (target : String)
  | copySkill (file : File)
  | replace (file : File)
  | stdout (text : String)
  deriving BEq

structure SetupFault where
  index : Nat
  effect : SetupEffect
  cause : String

structure SetupResult where
  effects : List SetupEffect
  error : Option String

structure SetupInvocation where
  environment : Config.Environment
  explicitDatabase : Option String
  selected : List Config.Backend
  canonicalExecutable : String

private def skillsRoots (assets : List File) : List String :=
  assets.filterMap fun file =>
    match file.path.splitOn "/" with
    | [skill, "SKILL.md"] => some skill
    | _ => none

private def preset (embedded : Embedded) (source target : String) : Except String File := do
  let some file := embedded.presets.find? (fun file => file.path == source)
    | throw s!"missing embedded preset {source}"
  pure ⟨target, file.bytes⟩

private def agentTag (agent : Config.Backend) (version kind target : String) : SetupEffect :=
  .stdout s!"{agent.name}: installed {kind} (v{version}) -> {target}\n"

private abbrev Install := ExceptT String (StateM (Array SetupEffect))

private def liftResult : Except String α → Install α
  | .ok value => pure value
  | .error cause => throw cause

private def perform (fault : Option SetupFault) (effect : SetupEffect) (errorPrefix : String) :
    Install Unit := do
  let completed ← get
  if let some failure := fault then
    if failure.index == (completed : Array SetupEffect).size then
      if failure.effect == effect then throw (errorPrefix ++ failure.cause)
      else throw "setup failure does not match the requested effect"
  modify (·.push effect)

private def output (fault : Option SetupFault) (effect : SetupEffect) : Install Unit :=
  perform fault effect "failed to write output: "

private def replaceTarget (fault : Option SetupFault) (category : String) (file : File) :
    Install Unit := do
  let errorPrefix := s!"failed to install {category} into {file.path}: "
  perform fault (.createParents file.path) errorPrefix
  perform fault (.removeTarget file.path) errorPrefix
  perform fault (.replace file) errorPrefix

private def installAgent (inputs : Inputs) (embedded : Embedded) (agent : Config.Backend)
    (paths : Config.BackendPaths) (executable : String) (fault : Option SetupFault) :
    Install Unit := do
  let roots := skillsRoots embedded.skills
  if roots.isEmpty then throw "embedded skills have no top-level manifests"
  let errorPrefix := s!"failed to install skills into {paths.skills}: "
  for root in roots do
    perform fault (.removeSkill (Config.joinPath paths.skills root)) errorPrefix
    for file in embedded.skills do
      if file.path.startsWith (root ++ "/") then
        let target := Config.joinPath paths.skills file.path
        perform fault (.createParents target) errorPrefix
        perform fault (.copySkill ⟨target, file.bytes⟩) errorPrefix
  output fault (agentTag agent inputs.version (String.intercalate ", " roots) paths.skills)
  match agent with
  | .claude => pure ()
  | .codex =>
    let target := Config.joinPath paths.base "rules/cafleet.rules"
    let file ← liftResult (preset embedded "codex/cafleet.rules" target)
    replaceTarget fault "preset" file
    output fault (agentTag agent inputs.version "preset" target)
  | .opencode =>
    for mode in inputs.opencodeModes do
      let target := Config.joinPath paths.base s!"agents/{mode}.md"
      let file ← liftResult (preset embedded s!"opencode/{mode}.md" target)
      replaceTarget fault "preset" file
      output fault (agentTag agent inputs.version "preset" target)
    let plugins := Config.joinPath paths.base "plugins"
    let extensions := embedded.extensions.filterMap fun file =>
      (file.path.dropPrefix? "opencode/").map fun relative =>
        { file with path := Config.joinPath plugins relative.toString }
    if extensions.isEmpty then throw "missing embedded opencode extension"
    for file in extensions do
      replaceTarget fault "extension" file
    let record := Config.joinPath plugins "cafleet.executable"
    if !executable.startsWith "/" then
      throw s!"failed to install extension into {record}: cannot resolve the running cafleet"
    let failure := s!"failed to install extension into {record}: "
    perform fault (.removeTarget record) failure
    perform fault (.replace ⟨record, (executable ++ "\n").toUTF8⟩) failure
    for file in extensions do
      output fault (agentTag agent inputs.version "extension" file.path)

private def install (inputs : Inputs) (embedded : Embedded) (invocation : SetupInvocation)
    (initialized : Bool) (fault : Option SetupFault) : Install Unit := do
  let settings ← liftResult (Config.selectDatabase invocation.environment inputs.version
    invocation.explicitDatabase)
  let database ← liftResult (Config.databasePath settings.databaseURL)
  let line := if initialized then s!"Initialized database at {database}.\n"
    else s!"Database already initialized at {database}.\n"
  output fault (.stdout line)
  let home ← liftResult (Config.home invocation.environment)
  for agent in [Config.Backend.claude, .codex, .opencode] do
    if invocation.selected.isEmpty || invocation.selected.contains agent then
      let paths ← liftResult (Config.resolveAtHome invocation.environment agent home)
      installAgent inputs embedded agent paths invocation.canonicalExecutable fault
  if fault.isSome then throw "setup failure has no matching requested effect"

def setupPlan (inputs : Inputs) (embedded : Embedded) (invocation : SetupInvocation)
    (initialized : Bool) (fault : Option SetupFault := none) : SetupResult :=
  let (result, effects) := ((install inputs embedded invocation initialized fault).run).run #[]
  ⟨effects.toList, match result with
    | .ok _ => none
    | .error cause => some cause⟩

private def replaceInTree (files : List File) (replacement : File) : List File :=
  replacement :: files.filter (fun file =>
    file.path != replacement.path && !file.path.startsWith (replacement.path ++ "/"))

def installedFiles (effects : List SetupEffect) : List File :=
  let installed := effects.foldl (init := []) fun files action =>
    match action with
    | .removeSkill root | .removeTarget root =>
      files.filter (fun file => file.path != root && !file.path.startsWith (root ++ "/"))
    | .copySkill file | .replace file => replaceInTree files file
    | .stdout _ | .createParents _ => files
  installed.mergeSort (fun a b => a.path ≤ b.path)

structure DatabaseSchema where
  applicationId : Nat
  versionRows : List String
  catalog : List (String × String × String × Option String)
  deriving BEq, Repr

structure SetupObservation where
  invocation : SetupInvocation
  exitCode : Nat
  stdout : ByteArray
  stderr : ByteArray
  installedFiles : List File
  database : DatabaseSchema
  childCommands : List (List String)
  networkRequests : List String

def setupMatches (inputs : Inputs) (embedded : Embedded) (reference : DatabaseSchema)
    (observation : SetupObservation) : Bool :=
  match setupPlan inputs embedded observation.invocation true with
  | ⟨someEffects, none⟩ =>
    let output := String.join (someEffects.filterMap fun
      | .stdout text => some text
      | _ => none)
    observation.exitCode == 0 && observation.stderr.isEmpty &&
      observation.childCommands.isEmpty && observation.networkRequests.isEmpty &&
      observation.stdout == output.toUTF8 &&
      observation.installedFiles == installedFiles someEffects &&
      observation.database == reference
  | ⟨_, some _⟩ => false

structure Publication where
  target : String
  build : Build
  package : Package

structure Evidence where
  localFull : Build
  localStripped : Build
  fullSetup : SetupObservation
  strippedSetup : SetupObservation
  referenceDatabase : DatabaseSchema
  publication : List Publication

def check (inputs : Inputs) (targets : List String) (evidence : Evidence) : Except String Unit := do
  let embedded ← embed inputs
  unless buildMatches inputs.version embedded false evidence.localFull do
    throw "local full-input build differs from release inputs"
  unless buildMatches inputs.version embedded true evidence.localStripped do
    throw "local stripped build failed release isolation"
  unless evidence.referenceDatabase.applicationId == 1128351299 &&
      evidence.referenceDatabase.versionRows == [inputs.version] do
    throw "reference database differs from the release identity or version"
  unless evidence.fullSetup.invocation.selected.isEmpty &&
      evidence.strippedSetup.invocation.selected.isEmpty &&
      setupMatches inputs embedded evidence.referenceDatabase evidence.fullSetup &&
      setupMatches inputs embedded evidence.referenceDatabase evidence.strippedSetup do
    throw "setup output, installed assets, or schema differ from release inputs"
  if targets.isEmpty || !(decide targets.Nodup) ||
      evidence.publication.map Publication.target != targets then
    throw "publication evidence differs from the target registry"
  for target in evidence.publication do
    unless buildMatches inputs.version embedded true target.build do
      throw s!"{target.target}: publication build failed release isolation"
    unless packageMatches inputs.version target.target target.build.executable target.package do
      throw s!"{target.target}: publication archive differs from the release executable"

def Accepts (inputs : Inputs) (targets : List String) (evidence : Evidence) : Prop :=
  check inputs targets evidence = .ok ()

inductive HostFeature where
  | processIdentity
  | processAncestry
  | localFiles
  | advisoryLocks
  | unixSockets
  | signals
  | pty
  | sqliteSchema
  | sqliteForeignKeys
  | sqliteJson
  | sqliteTransactions
  | sqliteReturning
  deriving DecidableEq

def hostSupports (available : List HostFeature) (sqlite : Bool)
    (requiredByOperation : List HostFeature) : Bool :=
  let storage := if sqlite then
      [.localFiles, .sqliteSchema, .sqliteForeignKeys, .sqliteJson, .sqliteTransactions,
       .sqliteReturning]
    else []
  (storage ++ requiredByOperation).all (fun feature => available.contains feature)

inductive Role where
  | cli
  | multiplexer
  | memberRunner
  | directorRelay
  | nativeHost
  deriving DecidableEq

inductive Responsibility where
  | dispatch
  | syncBroker
  | paneDiscovery
  | windowManagement
  | capture
  | explicitPaneKeys
  | memberPty
  | memberControl
  | memberInbox
  | directorPty
  | directorInbox
  | nativeExecution
  deriving DecidableEq

def responsibilityOwner : Responsibility → Role
  | .dispatch | .syncBroker => .cli
  | .paneDiscovery | .windowManagement | .capture | .explicitPaneKeys => .multiplexer
  | .memberPty | .memberControl | .memberInbox => .memberRunner
  | .directorPty | .directorInbox => .directorRelay
  | .nativeExecution => .nativeHost

structure HostCause where
  failure : String
  namedErrno : Option String
  wording : ByteArray

inductive ExpectedField where
  | exact (bytes : ByteArray)
  | identity (key : String)
  | cause (failure : String) (namedErrno : Option String)

inductive ObservedField where
  | exact (bytes : ByteArray)
  | cause (detail : HostCause)

private def fieldMatches (identity : List (String × ByteArray)) :
    ExpectedField → ObservedField → Bool
  | .exact expected, .exact actual => expected == actual
  | .identity key, .exact actual =>
    match identity.lookup key with
    | some expected => expected == actual
    | none => false
  | .cause failure errno, .cause actual =>
    failure == actual.failure && match errno with
      | none => true
      | some name => actual.namedErrno == some name
  | _, _ => false

def observationMatches (identities : List (String × ByteArray)) (expected : List ExpectedField)
    (actual : List ObservedField) : Bool :=
  decide ((identities.map Prod.fst).Nodup) && expected.length == actual.length &&
    (expected.zip actual).all (fun (wanted, received) => fieldMatches identities wanted received)

attribute [spec_entry] collectAssets embed versionLine archiveName packageMatches buildMatches
  setupPlan installedFiles setupMatches Accepts hostSupports responsibilityOwner
  observationMatches

end Release
