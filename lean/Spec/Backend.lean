import Spec.Config

namespace Backend

def orError (value : Option α) (error : ε) : Except ε α :=
  match value with
  | some result => .ok result
  | none => .error error

inductive Agent where
  | claude | codex | opencode
  deriving BEq, DecidableEq, Repr

def Agent.token : Agent → String
  | .claude => "claude"
  | .codex => "codex"
  | .opencode => "opencode"

def registry : List Agent := [.claude, .codex, .opencode]

def resolve (token : String) : Option Agent := registry.find? (·.token == token)

def stored (token : String) : Except String Agent :=
  orError (resolve token) s!"invalid stored value for member_placements.coding_agent: {token}"

def whitespace (c : Char) : Bool :=
  let n := c.toNat
  (9 ≤ n && n ≤ 13) || [32, 133, 160, 5760, 8232, 8233, 8239, 8287, 12288].contains n ||
    (8192 ≤ n && n ≤ 8202)

def trim (s : String) : String :=
  String.ofList ((s.toList.dropWhile whitespace).reverse.dropWhile whitespace).reverse

def words (s : String) : List String :=
  ((s.toList.map fun c => if whitespace c then ' ' else c) |> String.ofList).splitOn " "
    |>.filter (!·.isEmpty)

inductive PolicyClass where
  | auto | manual
  deriving BEq, DecidableEq, Repr

def choices : Agent → List (String × PolicyClass)
  | .claude => [("default", .manual), ("manual", .manual), ("dontAsk", .auto),
      ("acceptEdits", .manual), ("auto", .auto), ("bypassPermissions", .auto), ("plan", .manual)]
  | .codex => [("on-request", .manual), ("never", .auto), ("approve-for-me", .auto)]
  | .opencode => [("cafleet", .auto), ("cafleet-ask", .manual)]

def defaultMode : Agent → String
  | .claude => "auto"
  | .codex => "approve-for-me"
  | .opencode => "cafleet-ask"

def permissionArgv (agent : Agent) (mode : String) : List String :=
  match agent with
  | .claude => ["--permission-mode", mode]
  | .codex =>
    if mode == "approve-for-me" then ["--approve-for-me"]
    else ["--ask-for-approval", mode, "--sandbox", "workspace-write"]
  | .opencode => ["--agent", mode]

structure LaunchPolicy where
  requested : Option String
  resolved : String
  policyClass : PolicyClass
  argv : List String
  deriving BEq, Repr

def policy (agent : Agent) (requested : Option String) : Except String LaunchPolicy := do
  let mode := requested.getD (defaultMode agent)
  let catalog := choices agent
  let (_, policyClass) ← orError (catalog.find? (·.1 == mode))
    s!"--permission-mode for {agent.token} must be one of {String.intercalate ", " (catalog.map Prod.fst)} (got '{mode}')"
  return ⟨requested, mode, policyClass, permissionArgv agent mode⟩

def validateModel (agent : Agent) (model : Option String) : Except String Unit := do
  if let (.opencode, some value) := (agent, model) then
    match value.splitOn "/" with
    | provider :: first :: rest =>
      if provider.isEmpty || (first.isEmpty && rest.isEmpty) then
        throw s!"Error: --model for the opencode backend must be '<provider-id>/<model-id>' (got '{value}')."
    | _ => throw s!"Error: --model for the opencode backend must be '<provider-id>/<model-id>' (got '{value}')."

def effortTokens (agent : Agent) (effort : Option String) : Except String (List String) := do
  let some value := effort | return []
  let levels := match agent with
    | .claude => ["low", "medium", "high", "xhigh", "max"]
    | .codex => ["minimal", "low", "medium", "high", "xhigh"]
    | .opencode => []
  if agent == .opencode then throw "Error: opencode does not support reasoning effort."
  unless levels.contains value do
    throw s!"Error: --effort for the {agent.token} backend must be one of {String.intercalate ", " levels} (got '{value}')."
  return if agent == .claude then ["--effort", value] else [s!"--config=model_reasoning_effort={value}"]

private def memberPrefix : Agent → List String
  | .claude => []
  | .codex => ["--no-daemon"]
  | .opencode => ["mini", "--standalone"]

@[spec_entry] def emittedPermissionArgv (agent : Agent) (requested : Option String)
    (resolved : String) (argv : List String) : Except String (List String) := do
  let selected ← policy agent requested
  let nativePrefix := memberPrefix agent
  let arguments := argv.drop 1
  let permission := (arguments.drop nativePrefix.length).take selected.argv.length
  unless !argv.isEmpty && arguments.take nativePrefix.length == nativePrefix &&
      selected.resolved == resolved && permission == selected.argv do
    throw "capture emitted permission argv mismatch"
  pure permission

def launchArgv (agent : Agent) (executable : String) (requested model effort : Option String)
    (displayName prompt : String) : Except String (LaunchPolicy × List String) := do
  validateModel agent model
  let effortArgv ← effortTokens agent effort
  let selection ← policy agent requested
  unless executable.startsWith "/" do
    throw s!"native executable must be an absolute UTF-8 path (got {executable})"
  let claudeOptions := if agent == .claude then
    ["--prompt-suggestions", "false", "--allowedTools", "Bash(cafleet message *)", "--name", displayName]
    else []
  let modelArgv := model.map (fun value => ["--model", value]) |>.getD []
  let promptArgv := if agent == .opencode then ["--prompt", prompt] else [prompt]
  return (selection, [executable] ++ memberPrefix agent ++ selection.argv ++ claudeOptions ++
    modelArgv ++ effortArgv ++ promptArgv)

def directorArgv : Agent → List String
  | .claude => ["claude"]
  | .codex => ["codex", "--no-daemon"]
  | .opencode => ["opencode", "mini", "--standalone"]

def Agent.configBackend : Agent → Config.Backend
  | .claude => .claude
  | .codex => .codex
  | .opencode => .opencode

def resolveConfig (agent : Agent) (home override : Option ByteArray) :
    Except String Config.BackendPaths :=
  let backend := agent.configBackend
  let environment := (home.map ("HOME", ·)).toList ++
    (override.map (backend.variable, ·)).toList
  Config.resolveBackend environment backend

structure ExecutableStat where
  regular : Bool
  mode : Nat
  deriving BEq, Repr

def ExecutableStat.isExecutable (stat : ExecutableStat) : Bool :=
  stat.regular && (stat.mode &&& 73) != 0

def resolveExecutable (agent : Agent) (path : List String)
    (statFollowingLinks : String → Option ExecutableStat) : Except String String :=
  orError (path.findSome? fun entry =>
    if entry.startsWith "/" then
      let candidate := Config.joinPath entry agent.token
      (statFollowingLinks candidate).filter ExecutableStat.isExecutable
        |>.map (fun _ => candidate)
    else none) s!"binary {agent.token} not found on PATH"

def available (agent : Agent) (mode : String) (home override : Option ByteArray)
    (path : List String) (stat : String → Option ExecutableStat)
    (readPreset : String → Except String ByteArray) : Except String (Config.BackendPaths × String) := do
  let config ← resolveConfig agent home override
  let executable ← resolveExecutable agent path stat
  if agent == .opencode then
    let preset := Config.joinPath config.base s!"agents/{mode}.md"
    if let .error cause := readPreset preset then
      throw s!"cannot read opencode agent preset at {preset}: {cause}; run 'cafleet setup --coding-agent opencode' first"
  return (config, executable)

structure Version where
  major : Nat
  minor : Nat
  patch : Nat
  prerelease : List String
  deriving BEq, Repr

private def numeral (s : String) : Bool :=
  !s.isEmpty && s.toList.all (fun c => '0' ≤ c && c ≤ '9')

private def canonicalNat (s : String) : Option Nat := do
  guard (numeral s && (s == "0" || !s.startsWith "0"))
  s.toNat?

private def versionNumber (s : String) : Option Nat := do
  let n ← canonicalNat s
  guard (n < 2 ^ 64)
  return n

private def identifier (s : String) : Bool :=
  !s.isEmpty && s.toList.all (fun c =>
    ('A' ≤ c && c ≤ 'Z') || ('a' ≤ c && c ≤ 'z') || ('0' ≤ c && c ≤ '9') || c == '-')

def parseVersion (s : String) : Option Version := do
  let coreAndPre ← match s.splitOn "+" with
    | [value] => some value
    | [value, build] => if (build.splitOn ".").all identifier then some value else none
    | _ => none
  let (core, prerelease) ← match coreAndPre.splitOn "-" with
    | [core] => some (core, [])
    | core :: first :: rest =>
      let ids := (String.intercalate "-" (first :: rest)).splitOn "."
      if ids.all (fun id => identifier id && (!numeral id || (canonicalNat id).isSome))
      then some (core, ids) else none
    | [] => none
  let [major, minor, patch] := core.splitOn "." | none
  return ⟨← versionNumber major, ← versionNumber minor, ← versionNumber patch, prerelease⟩

private def compareIdentifiers : List String → List String → Ordering
  | [], [] => .eq
  | [], _ :: _ => .lt
  | _ :: _, [] => .gt
  | a :: as, b :: bs =>
    let result := match a.toNat?, b.toNat? with
      | some x, some y => compare x y
      | some _, none => .lt
      | none, some _ => .gt
      | none, none => compare a b
    if result == .eq then compareIdentifiers as bs else result

def Version.precedence (a b : Version) : Ordering :=
  let base := (compare a.major b.major).then ((compare a.minor b.minor).then (compare a.patch b.patch))
  if base != .eq then base else
    match a.prerelease, b.prerelease with
    | [], [] => .eq
    | [], _ :: _ => .gt
    | _ :: _, [] => .lt
    | as, bs => compareIdentifiers as bs

def directorMinimum : Agent → Version
  | .claude => ⟨2, 1, 337, []⟩
  | .codex => ⟨0, 177, 3, []⟩
  | .opencode => ⟨2, 4, 5, []⟩

def supportsDirectorVersion (agent : Agent) (raw : String) : Bool :=
  (parseVersion raw).any fun version => version.precedence (directorMinimum agent) != .lt

structure GoalEvidence where
  set : Bool
  status : Bool
  pause : Bool
  resume : Bool
  clear : Bool
  complete : Bool
  survivesCompaction : Bool
  survivesRestart : Bool
  continues : Bool

def GoalEvidence.eligible (e : GoalEvidence) : Bool :=
  e.set && e.status && e.pause && e.resume && e.clear && e.complete &&
    e.survivesCompaction && e.survivesRestart && e.continues

def directorLaunchEligible (agent : Agent) (resolvedIdentity childIdentity : String)
    (nativeArgv : List String) : Bool :=
  resolvedIdentity == childIdentity && !resolvedIdentity.isEmpty &&
    (nativeArgv.drop 1).take ((directorArgv agent).length - 1) == (directorArgv agent).drop 1 &&
    !nativeArgv.isEmpty

def directorPTYEligible (agent : Agent) (resolvedIdentity childIdentity : String)
    (nativeArgv : List String) (version : String) (verifiedEditor : Bool) : Bool :=
  directorLaunchEligible agent resolvedIdentity childIdentity nativeArgv &&
    supportsDirectorVersion agent version && verifiedEditor

def directorEligible (agent : Agent) (resolvedIdentity childIdentity : String)
    (nativeArgv : List String) (version : String) (verifiedEditor : Bool)
    (goal : GoalEvidence) : Bool :=
  directorPTYEligible agent resolvedIdentity childIdentity nativeArgv version verifiedEditor &&
    goal.eligible

structure ApprovalForm where
  name : String
  detects : Bool
  allowBound : Bool
  denyBound : Bool

def memberEligible (agent : Agent) (ptyLifecycle : Bool)
    (defaultForms : List String) (rules : List ApprovalForm) : Bool :=
  ptyLifecycle && (policy agent none).isOk &&
    defaultForms.all fun form => rules.any fun rule =>
      rule.name == form && rule.detects && rule.allowBound && rule.denyBound

def sharedServer (argv : List String) : Option String :=
  (argv.dropLast.zip (argv.drop 1)).findSome? fun (program, _) =>
    if (program.splitOn "/").getLast? == some "codex" then
      let following := (argv.dropWhile (· != program)).drop 1
      if following.contains "app-server" then some "codex app-server" else none
    else none

inductive ProbeResult where
  | notStarted (cause : String)
  | runningAtDeadline
  | pipesOpenAtDeadline
  | readFailed (cause : String)
  | exited (code : Int) (status : String) (stdout stderr : ByteArray)

def probeArgv (executable : String) : List String := [executable, "--version"]

def probeBudget (remainingMs : Nat) : Nat := min 2000 remainingMs

private def firstLine (s : String) : Option String :=
  if s.isEmpty then none
  else (s.splitOn "\n").head?.map fun line =>
    if s.contains '\n' && line.endsWith "\r" then (line.dropEnd 1).toString else line

def versionToken (line : String) : Except String String :=
  match (words line).filterMap (fun token =>
    let value := if token.startsWith "v" then (token.drop 1).toString else token
    (parseVersion value).map (fun _ => value)) with
  | [value] => .ok value
  | [] => .error "printed no version token"
  | _ => .error "printed several version tokens"

def decodeProbe : ProbeResult → Except String String
  | .notStarted cause => .error s!"could not start: {cause}"
  | .runningAtDeadline => .error "did not finish within its deadline"
  | .pipesOpenAtDeadline => .error "output did not close within its deadline"
  | .readFailed cause => .error s!"output could not be read: {cause}"
  | .exited code status stdout stderr => do
    if code != 0 then
      let line := (firstLine (String.fromUTF8Lossy (capped stderr))).getD ""
      throw (if (trim line).isEmpty then s!"exited with {status}" else s!"exited with {status}: {line}")
    let output ← orError (String.fromUTF8? (capped stdout)) "printed non-UTF-8 output"
    let first ← orError (firstLine output) "printed no output"
    versionToken first
where
  capped (bytes : ByteArray) : ByteArray := bytes.extract 0 (min bytes.size 4096)

def interpretProbe (agent : Agent) (observation : ProbeResult) : Except String String :=
  (decodeProbe observation).mapError fun detail =>
    s!"Warning: native version unavailable for {agent.token}: {agent.token} --version {detail}."

attribute [spec_entry] resolve stored choices policy validateModel effortTokens launchArgv directorArgv
  resolveConfig resolveExecutable available parseVersion Version.precedence supportsDirectorVersion
  directorPTYEligible directorEligible memberEligible sharedServer probeArgv probeBudget interpretProbe


inductive RuleDecision where
  | allow | prompt | forbidden
  deriving BEq, Repr

structure PrefixRule where
  tokens : List String
  decision : RuleDecision
  deriving BEq, Repr

def brokerRules : List PrefixRule :=
  ["send", "show"].map fun verb => ⟨["cafleet", "message", verb], .allow⟩

def matchingRule (rules : List PrefixRule) (argv : List String) : Option RuleDecision :=
  let applicable := rules.filter fun rule => !rule.tokens.isEmpty &&
    argv.take rule.tokens.length == rule.tokens
  if applicable.any (·.decision == .forbidden) then some .forbidden
  else if applicable.any (·.decision == .prompt) then some .prompt
  else if applicable.any (·.decision == .allow) then some .allow
  else none

inductive CommandShape where
  | isolated (argv : List String)
  | compound
  deriving BEq, Repr

def memberBrokerCall : CommandShape → Bool
  | .isolated argv => matchingRule brokerRules argv == some .allow
  | .compound => false

inductive NativeDecision where
  | allow | refuse | ask | review
  deriving BEq, Repr

def codexCommand (mode : String) (automaticReviewer : Bool) (requiresEscalation : Bool)
    (rules : List PrefixRule) (argv : List String) : NativeDecision :=
  let approval := if mode == "never" then .refuse
    else if mode == "approve-for-me" || automaticReviewer then .review
    else .ask
  match matchingRule rules argv with
  | some .forbidden => .refuse
  | some .prompt => approval
  | some .allow => .allow
  | none => if requiresEscalation then approval else .allow

structure ClaudeCommand where
  managedOnly : Bool
  managedRule : Option RuleDecision
  userRule : Option RuleDecision
  blockedByHook : Bool
  protectedPath : Bool
  builtInRead : Bool
  matcherArgv : List String

def claudeCommand (mode : String) (input : ClaudeCommand) : NativeDecision :=
  let spawnRule := if input.managedOnly then none
    else if input.matcherArgv.take 2 == ["cafleet", "message"] then some RuleDecision.allow
    else none
  let supplied := if input.managedOnly then input.managedRule.toList
    else input.managedRule.toList ++ input.userRule.toList ++ spawnRule.toList
  if input.blockedByHook || input.protectedPath || supplied.contains .forbidden then .refuse
  else if supplied.contains .prompt then
    if mode == "dontAsk" then .refuse else .ask
  else if supplied.contains .allow || input.builtInRead || mode == "bypassPermissions" then .allow
  else if mode == "dontAsk" then .refuse
  else if mode == "auto" then .review
  else .ask

def opencodeShell (mode : String) : CommandShape → Option NativeDecision
  | .compound => none
  | command@(.isolated _) =>
    some (if memberBrokerCall command then .allow
      else if mode == "cafleet-ask" then .ask else .refuse)

inductive CommandPolicy where
  | codex (mode : String) (automaticReviewer requiresEscalation : Bool) (rules : List PrefixRule)
  | claude (mode : String) (evidence : ClaudeCommand)
  | opencode (mode : String)

def commandDecision (policy : CommandPolicy) : CommandShape → Option NativeDecision
  | .compound | .isolated [] => none
  | command@(.isolated argv) =>
    match policy with
    | .codex mode reviewer escalation rules => some (codexCommand mode reviewer escalation rules argv)
    | .claude mode evidence => some (claudeCommand mode { evidence with matcherArgv := argv })
    | .opencode mode => opencodeShell mode command

attribute [spec_entry] matchingRule memberBrokerCall codexCommand claudeCommand opencodeShell commandDecision


end Backend

attribute [guide_entry] Backend.memberBrokerCall Backend.resolveConfig Backend.resolve
  Backend.stored Backend.directorArgv Backend.directorPTYEligible Backend.Version.precedence
  Backend.supportsDirectorVersion Backend.directorEligible Backend.memberEligible
  Backend.sharedServer Backend.available Backend.launchArgv Backend.validateModel
  Backend.effortTokens Backend.claudeCommand Backend.codexCommand Backend.matchingRule
  Backend.opencodeShell Backend.choices Backend.policy Backend.resolveExecutable
  Backend.parseVersion Backend.probeArgv Backend.probeBudget Backend.interpretProbe
  Backend.commandDecision
