import Spec.Backend
import Spec.Config
import Spec.Formatting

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

structure Target where
  target : String
  bottleTag : String
  deriving BEq

inductive PackageMemberKind where
  | directory
  | regular
  | other
  deriving BEq

structure PackageMember where
  path : String
  kind : PackageMemberKind
  mode : Nat
  bytes : ByteArray

structure Package where
  name : String
  members : List PackageMember

def packageMatches (name path : String) (ancestors : List String) (executable : ByteArray)
    (package : Package) : Bool :=
  package.name == name && decide (package.members.map PackageMember.path).Nodup &&
    (package.members.any fun member => member.path == path) &&
    package.members.all fun member =>
      if member.path == path then
        member.kind == .regular && member.mode == 0x1ED && member.bytes == executable
      else member.kind == .directory && ancestors.contains member.path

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

inductive SetupFaultResidue where
  | none
  | writtenPrefix (count : Nat)
  | removedPaths (paths : List String)

structure SetupFault where
  index : Nat
  effect : SetupEffect
  cause : String
  residue : SetupFaultResidue := .none

inductive SetupTargetKind where
  | directory
  | file (bytes : ByteArray)
  | symlink (target : String)
  deriving BEq

instance : Repr SetupTargetKind where
  reprPrec kind _ := match kind with
    | .directory => "directory"
    | .file bytes => "file " ++ repr bytes.data
    | .symlink target => "symlink " ++ repr target

structure SetupTarget where
  path : String
  kind : SetupTargetKind
  deriving BEq, Repr

structure SetupResult where
  effects : List SetupEffect
  error : Option String
  targets : List SetupTarget
  faultApplied : Bool

structure SetupInvocation where
  environment : Config.Environment
  explicitDatabase : Option String
  selected : List Config.Backend
  canonicalExecutable : Except String String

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

private def orderedTargets (targets : List SetupTarget) : List SetupTarget :=
  targets.mergeSort (fun a b => a.path ≤ b.path)

private structure DirectoryPath where
  absolute : Bool
  componentsRev : List String := []

private def DirectoryPath.text (path : DirectoryPath) : String :=
  (if path.absolute then "/" else "") ++ String.intercalate "/" path.componentsRev.reverse

private def DirectoryPath.parent (path : DirectoryPath) : DirectoryPath :=
  match path.componentsRev with
  | [] | ".." :: _ => if path.absolute then path
      else { path with componentsRev := ".." :: path.componentsRev }
  | _ :: rest => { path with componentsRev := rest }

private def pathComponents (path : String) : List String :=
  (path.splitOn "/").filter (· != "")

private def findTarget (targets : List SetupTarget) (path : String) : Option SetupTargetKind :=
  (targets.find? (·.path == path)).map (·.kind)

private def hasChildren (targets : List SetupTarget) (path : String) : Bool :=
  targets.any (·.path.startsWith (path ++ "/"))

private def isDirectory (targets : List SetupTarget) (path : String) : Bool :=
  match findTarget targets path with
  | some .directory => true
  | none => hasChildren targets path
  | _ => false

private def resolveDirectories (links : Nat) (targets : List SetupTarget) (parent : DirectoryPath)
    (components : List (String × Bool)) : Except String (Option (List SetupTarget × DirectoryPath)) :=
  match components with
  | [] => .ok (some (targets, parent))
  | (name, create) :: rest =>
    if name == "." then resolveDirectories links targets parent rest
    else if name == ".." then resolveDirectories links targets parent.parent rest
    else
      let child := { parent with componentsRev := name :: parent.componentsRev }
      let path := child.text
      match findTarget targets path with
      | some .directory => resolveDirectories links targets child rest
      | some (.file _) => .error s!"{path} is not a directory"
      | some (.symlink target) =>
        match links with
        | 0 => .error s!"too many symbolic links at {path}"
        | links + 1 =>
          if target.isEmpty then .error s!"symbolic link at {path} has an empty target"
          else
            let base := if target.startsWith "/" then ⟨true, []⟩ else parent
            resolveDirectories links targets base ((pathComponents target).map (·, false) ++ rest)
      | none =>
        if create || hasChildren targets path then
          resolveDirectories links (⟨path, .directory⟩ :: targets) child rest
        else .ok none
termination_by (links, components.length)

private def resolveTarget (targets : List SetupTarget) (path : String) (create : Bool) :
    Except String (Option (List SetupTarget × String)) := do
  let name :: parent := (pathComponents path).reverse | throw "setup target has no final entry"
  if name == "." || name == ".." then throw "invalid final setup target"
  let directories ← resolveDirectories 40 targets ⟨path.startsWith "/", []⟩
    (parent.reverse.map (·, create))
  return directories.map fun (entries, directory) => (entries, Config.joinPath directory.text name)

private def applySetupEffect (targets : List SetupTarget) (effect : SetupEffect) :
    Except String (List SetupTarget) := do
  match effect with
  | .stdout _ => pure targets
  | .createParents path =>
    let some (entries, _) ← resolveTarget targets path true
      | throw s!"parent directory for {path} is missing"
    pure entries
  | .removeSkill path | .removeTarget path =>
    match ← resolveTarget targets path false with
    | none => pure targets
    | some (entries, resolved) =>
      let recursive := isDirectory entries resolved
      pure (entries.filter fun entry => entry.path != resolved &&
        !(recursive && entry.path.startsWith (resolved ++ "/")))
  | .copySkill file | .replace file =>
    let some (entries, resolved) ← resolveTarget targets file.path false
      | throw s!"parent directory for {file.path} is missing"
    match findTarget entries resolved with
    | some .directory | some (.symlink _) => throw s!"setup target {file.path} was not removed"
    | none =>
      if hasChildren entries resolved then throw s!"setup target {file.path} was not removed"
      pure (⟨resolved, .file file.bytes⟩ :: entries)
    | some (.file _) => pure (⟨resolved, .file file.bytes⟩ :: entries.filter (·.path != resolved))

def applySetupEffects (initialTargets : List SetupTarget) (effects : List SetupEffect) :
    Except String (List SetupTarget) :=
  (effects.foldlM applySetupEffect initialTargets).map orderedTargets

private def applyPartialRemoval (targets : List SetupTarget) (path : String) (removed : List String) :
    Except String (List SetupTarget) := do
  let some (entries, root) ← resolveTarget targets path false |
    throw "partial removal requires an existing directory"
  unless isDirectory entries root do
    throw "partial removal requires an existing directory"
  unless !removed.isEmpty && removed.eraseDups.length == removed.length &&
      removed.all (fun entry => entry.startsWith (root ++ "/") && (findTarget entries entry).isSome) do
    throw "partial removal requires distinct entries inside the removed directory"
  let remaining := entries.filter (fun entry => !removed.contains entry.path)
  if removed.any (hasChildren remaining) then
    throw "partial removal leaves entries under a removed directory"
  pure remaining

private def applyFaultResidue (targets : List SetupTarget) (effect : SetupEffect) :
    SetupFaultResidue → Except String (List SetupTarget)
  | .none => .ok targets
  | .writtenPrefix count => do
    let file ← match effect with
      | .copySkill file | .replace file => pure file
      | _ => throw "partial write requires a file write"
    unless count < file.bytes.size do throw "partial write requires a proper byte prefix"
    applySetupEffect targets (.replace { file with bytes := file.bytes.extract 0 count })
  | .removedPaths paths =>
    match effect with
    | .removeSkill path | .removeTarget path => applyPartialRemoval targets path paths
    | _ => .error "partial removal requires a removal"

private structure InstallState where
  effects : Array SetupEffect := #[]
  targets : List SetupTarget := []
  faultApplied : Bool := false

private abbrev Install := ExceptT String (StateM InstallState)

private def liftResult : Except String α → Install α
  | .ok value => pure value
  | .error cause => throw cause

private def perform (fault : Option SetupFault) (effect : SetupEffect) (errorPrefix : String) :
    Install Unit := do
  let completed ← (get : Install InstallState)
  if let some failure := fault then
    if failure.index == completed.effects.size then
      unless failure.effect == effect do throw "setup failure does not match the requested effect"
      let targets ← liftResult (applyFaultResidue completed.targets effect failure.residue)
      set { completed with targets, faultApplied := true }
      throw (errorPrefix ++ failure.cause)
  let targets ← liftResult ((applySetupEffect completed.targets effect).mapError (errorPrefix ++ ·))
  set { completed with effects := completed.effects.push effect, targets }

private def output (fault : Option SetupFault) (effect : SetupEffect) : Install Unit :=
  perform fault effect "failed to write output: "

private def replaceTarget (fault : Option SetupFault) (category : String) (file : File) :
    Install Unit := do
  let errorPrefix := s!"failed to install {category} into {file.path}: "
  perform fault (.createParents file.path) errorPrefix
  perform fault (.removeTarget file.path) errorPrefix
  perform fault (.replace file) errorPrefix

private def opencodeModes : List String := (Backend.choices .opencode).map Prod.fst

private def executableRecordWhitespace (c : Char) : Bool :=
  let code := c.toNat
  (0x09 ≤ code && code ≤ 0x0d) || (0x2000 ≤ code && code ≤ 0x200a) ||
    [0x20, 0x85, 0xa0, 0x1680, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff].contains code

private def executableRecordPath (path : String) : Bool :=
  let chars := path.toList
  !chars.contains '\r' && !chars.contains '\n' &&
    !chars.head?.any executableRecordWhitespace && !chars.getLast?.any executableRecordWhitespace

private def installAgent (inputs : Inputs) (embedded : Embedded) (agent : Config.Backend)
    (paths : Config.BackendPaths) (executable : Except String String) (fault : Option SetupFault) :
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
    for mode in opencodeModes do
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
    let failure := s!"failed to install extension into {record}: "
    let executable ← liftResult (executable.mapError fun cause =>
      failure ++ "cannot resolve the running cafleet: " ++ cause)
    if !executable.startsWith "/" then
      throw (failure ++ "cannot resolve the running cafleet: expected an absolute path")
    unless executableRecordPath executable do
      throw (failure ++ "the running cafleet path cannot round-trip as a single-line executable record")
    perform fault (.removeTarget record) failure
    perform fault (.replace ⟨record, (executable ++ "\n").toUTF8⟩) failure
    for file in extensions do
      output fault (agentTag agent inputs.version "extension" file.path)

private def install (inputs : Inputs) (embedded : Embedded) (invocation : SetupInvocation)
    (selection : Except String Config.Settings) (initialized : Bool) (fault : Option SetupFault) :
    Install Unit := do
  if (invocation.selected.isEmpty || invocation.selected.contains .opencode) &&
      inputs.opencodeModes != opencodeModes then
    throw "OpenCode preset modes differ from the launch policy registry"
  let settings ← liftResult selection
  let home ← liftResult (Config.home invocation.environment)
  let database ← liftResult (Config.databasePath settings.databaseURL)
  let line := if initialized then s!"Initialized database at {database}.\n"
    else s!"Database already initialized at {database}.\n"
  output fault (.stdout line)
  for agent in [Config.Backend.claude, .codex, .opencode] do
    if invocation.selected.isEmpty || invocation.selected.contains agent then
      let paths ← liftResult (Config.resolveAtHome invocation.environment agent home)
      installAgent inputs embedded agent paths invocation.canonicalExecutable fault
  if fault.isSome then throw "setup failure has no matching requested effect"

def setupPlanWithSelection (inputs : Inputs) (embedded : Embedded) (invocation : SetupInvocation)
    (selection : Except String Config.Settings) (initialized : Bool) (fault : Option SetupFault)
    (initialTargets : List SetupTarget := []) : SetupResult :=
  let (result, state) := ((install inputs embedded invocation selection initialized fault).run).run
    { targets := initialTargets }
  ⟨state.effects.toList, (match result with | .ok _ => none | .error cause => some cause),
    orderedTargets state.targets, state.faultApplied⟩

def setupPlan (inputs : Inputs) (embedded : Embedded) (invocation : SetupInvocation)
    (initialized : Bool) (fault : Option SetupFault := none)
    (initialTargets : List SetupTarget := []) : SetupResult :=
  let selection := Config.selectDatabase invocation.environment inputs.version invocation.explicitDatabase
  setupPlanWithSelection inputs embedded invocation selection initialized fault initialTargets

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
  initialized : Bool := true
  fault : Option SetupFault := none
  initialTargets : List SetupTarget := []
  finalTargets : List SetupTarget := []

def setupMatches (inputs : Inputs) (embedded : Embedded) (reference : DatabaseSchema)
    (observation : SetupObservation) : Bool :=
  let plan := setupPlan inputs embedded observation.invocation observation.initialized
    observation.fault observation.initialTargets
  let output := String.join (plan.effects.filterMap fun
    | .stdout text => some text
    | _ => none)
  let (exitCode, stderr) := match plan.error with
    | none => (0, "")
    | some cause => (1, Formatting.applicationError cause)
  (observation.fault.isNone || plan.faultApplied) &&
    observation.exitCode == exitCode && observation.stderr == stderr.toUTF8 &&
    observation.childCommands.isEmpty && observation.networkRequests.isEmpty &&
    observation.stdout == output.toUTF8 &&
    observation.installedFiles == installedFiles plan.effects &&
    orderedTargets observation.finalTargets == plan.targets &&
    observation.database == reference

structure Publication where
  target : Target
  build : Build
  archive : Option Package
  bottle : Option Package
  versionExitCode : Nat

def checkPublication (version : String) (publication : Publication) : Except String Unit := do
  let target := publication.target.target
  let bottleTag := publication.target.bottleTag
  let executable := publication.build.executable
  if executable.isEmpty then throw s!"{target}: build executable is empty"
  let some archive := publication.archive | throw s!"{target}: missing archive"
  unless packageMatches (archiveName version target) "cafleet" [] executable archive do
    throw s!"{target}: publication archive differs from the release executable"
  let some bottle := publication.bottle | throw s!"{target}: missing bottle"
  let keg := s!"cafleet/{version}"
  let bin := s!"{keg}/bin"
  unless packageMatches s!"cafleet-{version}.{bottleTag}.bottle.tar.gz" s!"{bin}/cafleet"
      ["cafleet", keg, bin] executable bottle do
    throw s!"{target}: publication bottle differs from the release executable"
  unless publication.versionExitCode == 0 &&
      publication.build.versionOutput == (versionLine version).toUTF8 do
    throw s!"{target}: packaged executable failed the native version check"

structure Evidence where
  localFull : Build
  localStripped : Build
  fullSetup : SetupObservation
  strippedSetup : SetupObservation
  referenceDatabase : DatabaseSchema
  publication : List Publication

def check (inputs : Inputs) (targets : List Target) (evidence : Evidence) : Except String Unit := do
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
      evidence.fullSetup.initialized && evidence.strippedSetup.initialized &&
      evidence.fullSetup.exitCode == 0 && evidence.strippedSetup.exitCode == 0 &&
      setupMatches inputs embedded evidence.referenceDatabase evidence.fullSetup &&
      setupMatches inputs embedded evidence.referenceDatabase evidence.strippedSetup do
    throw "setup output, installed assets, or schema differ from release inputs"
  if targets.isEmpty || !(decide (targets.map Target.target).Nodup) ||
      !(decide (targets.map Target.bottleTag).Nodup) ||
      evidence.publication.map Publication.target != targets then
    throw "publication evidence differs from the target registry"
  for publication in evidence.publication do
    unless buildMatches inputs.version embedded true publication.build do
      throw s!"{publication.target.target}: publication build failed release isolation"
    checkPublication inputs.version publication

def Accepts (inputs : Inputs) (targets : List Target) (evidence : Evidence) : Prop :=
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

section PublicationRegression

private def releaseExecutable : ByteArray := "123".toUTF8

private def bottleExecutable : PackageMember :=
  ⟨"cafleet/1.2.3/bin/cafleet", .regular, 0x1ED, releaseExecutable⟩

private def releaseBottle : Package := {
  name := "cafleet-1.2.3.arm64_sonoma.bottle.tar.gz"
  members := [⟨"cafleet", .directory, 0x1ED, ByteArray.empty⟩,
    ⟨"cafleet/1.2.3", .directory, 0x1ED, ByteArray.empty⟩,
    ⟨"cafleet/1.2.3/bin", .directory, 0x1ED, ByteArray.empty⟩, bottleExecutable]
}

private def releasePublication : Publication := {
  target := ⟨"aarch64-apple-darwin", "arm64_sonoma"⟩
  build := {
    exitCode := 0, executable := releaseExecutable, embedded := ⟨ByteArray.empty, [], [], []⟩
    versionOutput := "cafleet 1.2.3\n".toUTF8, readPaths := [], availablePaths := []
    availableTools := [], executedTools := [], automaticProvisioning := false
  }
  archive := some {
    name := "cafleet-v1.2.3-aarch64-apple-darwin.tar.gz"
    members := [⟨"cafleet", .regular, 0x1ED, releaseExecutable⟩]
  }
  bottle := some releaseBottle
  versionExitCode := 0
}

private def rejectedBottle (bottle : Option Package) : Bool :=
  !(checkPublication "1.2.3" { releasePublication with bottle }).isOk

private def replaceBottleExecutable (member : PackageMember) : Package :=
  { releaseBottle with members := releaseBottle.members.map fun original =>
    if original.path == bottleExecutable.path then member else original }

#guard (checkPublication "1.2.3" releasePublication).isOk
#guard rejectedBottle none
#guard rejectedBottle (some (replaceBottleExecutable { bottleExecutable with bytes := "altered".toUTF8 }))
#guard rejectedBottle (some (replaceBottleExecutable { bottleExecutable with mode := 0x1A4 }))
#guard rejectedBottle (some (replaceBottleExecutable { bottleExecutable with kind := .other }))
#guard rejectedBottle (some { releaseBottle with members := releaseBottle.members ++ [bottleExecutable] })
#guard rejectedBottle (some { releaseBottle with members :=
  ⟨"cafleet/unexpected", .directory, 0x1ED, ByteArray.empty⟩ :: releaseBottle.members })
#guard rejectedBottle (some { releaseBottle with name := "cafleet-1.2.3.arm64_linux.bottle.tar.gz" })
#guard !(checkPublication "1.2.3" { releasePublication with archive := none }).isOk
#guard !(checkPublication "1.2.3" { releasePublication with versionExitCode := 1 }).isOk
#guard !(checkPublication "1.2.3" { releasePublication with
  build := { releasePublication.build with versionOutput := "cafleet 1.2.3".toUTF8 } }).isOk

end PublicationRegression

attribute [spec_entry] collectAssets embed versionLine archiveName packageMatches buildMatches
  setupPlan applySetupEffects installedFiles setupMatches Accepts hostSupports responsibilityOwner
  observationMatches checkPublication

end Release

attribute [guide_entry] Release.hostSupports Release.collectAssets Release.embed Release.setupPlan
  Release.applySetupEffects Release.installedFiles Release.responsibilityOwner Release.versionLine
  Release.archiveName Release.packageMatches Release.buildMatches Release.setupMatches
  Release.Accepts Release.checkPublication
