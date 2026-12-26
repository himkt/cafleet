import Spec.Evidence.Delivery
import Spec.Conformance
import Lean.Data.Json

open Lean (Json)

private def hexByte : List Char → Except String (UInt8 × List Char)
  | high :: low :: rest => do
    let digit (c : Char) : Except String Nat :=
      if '0' ≤ c && c ≤ '9' then .ok (c.toNat - '0'.toNat)
      else if 'a' ≤ c && c ≤ 'f' then .ok (c.toNat - 'a'.toNat + 10)
      else .error "expected lowercase hexadecimal"
    return (UInt8.ofNat ((← digit high) * 16 + (← digit low)), rest)
  | _ => .error "incomplete hexadecimal byte"

private def decodeHex (text : String) : Except String ByteArray := do
  let mut chars := text.toList
  let mut bytes := ByteArray.empty
  for _ in [:text.length / 2] do
    let (byte, rest) ← hexByte chars
    chars := rest
    bytes := bytes.push byte
  unless chars.isEmpty do throw "incomplete hexadecimal byte"
  return bytes

private def field (record : Json) (name : String)
    (decode : Json → Except String α) : Except String α :=
  ((record.getObjVal? name).bind decode).mapError (fun cause => s!"{name}: {cause}")

private def strings (value : Json) : Except String (List String) := do
  (← value.getArr?).toList.mapM Json.getStr?

private def decodeArgv (argv : List ByteArray) : Except String (List String) :=
  argv.mapM fun bytes =>
    match String.fromUTF8? bytes with
    | some text => .ok text
    | none => .error "argv: expected UTF-8"

private def host (path version : String) : Cli.HostEvidence :=
  let stamp : Storage.WallTime := ⟨2026, 2, 3, 1, 2, 0, 0⟩
  let storedStamp := "2026-02-03T01:02:00+00:00"
  let current : Storage.FileObservation := .existing
    ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩, ⟨.table, "messages"⟩],
      .ok (some (.text version))⟩
  { common := {
      release := ⟨version, ByteArray.empty, .ok [], .ok [], .ok [], []⟩
      database := [{ path, preflight := current, opened := current, initialized := current }]
      rows := { messages := [⟨7, 1, 2, storedStamp, "queued", storedStamp,
        "paired CLI evidence", 0, 0, none⟩] }
      wallTime := stamp, canonicalExecutable := "/bin/cafleet", stdoutWrites := [.written] }
    setup := {}, messages := {}, control := {}, fleet := {}, member := {}
    doctor := {
      mux := ⟨[], .complete, .ok "", .ok (), .ok none, .ok false, .ok none⟩
      databaseIdentity := .error "message show fixture" } }

private def requireRejection (label : String) (result : Except String α) : Except String Unit :=
  match result with
  | .ok _ => .error s!"{label}: accepted invalid evidence"
  | .error _ => .ok ()

private def ids := ["message-show-missing", "message-show-row"]

private abbrev DatabaseTrace := List (List String)

private def sql (statement : String) : List String := ["sql", statement]

private def databaseTrace (record : Json) : Except String DatabaseTrace := do
  let records ← field record "database" Json.getArr?
  records.toList.mapM fun event => do
    let values ← event.getArr?
    match values.toList with
    | [.str "sql", .str statement] => return sql (String.intercalate " " (Backend.words statement))
    | [.str phase, .num timeout] =>
      unless ["bound", "restore"].contains phase do throw s!"unexpected database budget event {phase}"
      return [phase, toString (← (Json.num timeout).getNat?)]
    | values => values.mapM Json.getStr?

private def connectionPragmas : DatabaseTrace :=
  [sql "PRAGMA foreign_keys=ON;", sql "PRAGMA busy_timeout=5000;"]

private def schemaStatements (autocommit : Bool := true) : DatabaseTrace :=
  [sql "PRAGMA schema_version", sql "PRAGMA application_id"] ++
  (if autocommit then
    [sql "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND lower(substr(name, 1, 7)) <> 'sqlite_')",
      sql "PRAGMA application_id"] else []) ++
  [sql "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='cafleet_database')",
    sql "SELECT cafleet_version FROM cafleet_database WHERE singleton_id=1"]

private def budgeted (events : DatabaseTrace) : DatabaseTrace :=
  [sql "PRAGMA busy_timeout", ["bound", "5000"]] ++ events ++ [["restore", "5000"]]

private def takeDatabase (path mode outcome : String) (bounded : Bool)
    (events : DatabaseTrace) : Except String (List (String × List String) × DatabaseTrace) := do
  let (inspection, opens) ← if mode == "read-write create" then pure ([], events) else do
    let ["inspect", target, "present"] :: rest := events | throw "expected database inspection"
    unless target == path do throw "database inspection path differs"
    pure ([("inspect database", [target])], rest)
  let ["open", target, observedMode] :: rest := opens | throw "expected database open"
  unless target == path && observedMode == mode do throw "database open path or mode differs"
  unless rest.take connectionPragmas.length == connectionPragmas do
    throw "expected configured connection PRAGMAs"
  let rest := rest.drop connectionPragmas.length
  let schema := schemaStatements ++ [["schema", outcome]]
  let expected := if bounded then budgeted schema else schema
  unless rest.take expected.length == expected do
    throw s!"{mode}: ordered schema reads or outcome differ"
  let operation := if observedMode == "read-only existing" then "open database for read-only preflight"
    else "open database"
  let requests := inspection ++ [(operation, [target]),
    ("configure database connection", [target, observedMode, "foreign_keys=ON", "busy_timeout=5000"])]
  let waits := if bounded then
    [("bound database wait", [target, "5000"]), ("restore database busy timeout", [target, "5000"])]
    else []
  return (requests ++ waits, rest.drop expected.length)

private def invocationDatabase (path : String) (events : DatabaseTrace) :
    Except String (List (String × List String) × DatabaseTrace) := do
  let (preflight, remaining) ← takeDatabase path "read-only existing" "current" true events
  let (live, operation) ← takeDatabase path "read-write existing" "current" true remaining
  -- Lean's invocation inspection covers both existing-file opens.
  return (preflight ++ live.drop 1, operation)

private def checkCase (id : String) (record : Json) : Except String Unit := do
  unless (← record.getObj?).size == 8 do throw "unexpected record fields"
  let argv ← (← field record "argv" strings).mapM decodeHex
  let status ← field record "status" Json.getNat?
  let stdout ← field record "stdout" (fun value => value.getStr?.bind decodeHex)
  let stderr ← field record "stderr" (fun value => value.getStr?.bind decodeHex)
  let version ← field record "version" Json.getStr?
  let events ← databaseTrace record
  let parser ← record.getObjVal? "result"
  let args ← decodeArgv argv
  let "--database-url" :: url :: command := args | throw "argv: expected explicit database URL"
  let path ← Storage.databasePath url
  unless path.startsWith "/" do throw "argv: expected absolute database path"
  let input := host path version
  let streams : Evidence.CliBytes := ⟨status, stdout, stderr⟩
  let messagePath := Lean.toJson (["message", "show"] : List String)
  let requests ← if id == "message-show-missing" then do
    unless command == ["message", "show"] do throw "argv: expected missing message ID"
    unless parser == Json.mkObj [
        ("tag", .str "early"), ("path", messagePath),
        ("category", .str "MissingRequiredArgument"), ("fields", Lean.toJson ["<MESSAGE_ID>"])] do
      throw "result: expected missing required <MESSAGE_ID>"
    unless events.isEmpty do throw "early exit accessed the database"
    pure []
  else do
    unless command == ["message", "show", "7", "--json"] do throw "argv: expected row 7 as JSON"
    unless parser == Json.mkObj [
        ("tag", .str "parsed"), ("path", messagePath), ("database", .str url),
        ("arguments", Json.mkObj [("<MESSAGE_ID>", Lean.toJson ([7] : List Nat)),
          ("--json", Lean.toJson [true])])] do
      throw "result: expected message show with ID 7 and --json"
    let (startup, operation) ← invocationDatabase path events
    let [["sql", statement]] := operation | throw "expected exactly one message lookup"
    let [_, subject] := statement.splitOn " FROM messages WHERE message_id="
      | throw "expected a lookup by message ID"
    pure (startup ++ [("read message", [subject])])
  Evidence.checkCliBytes argv input streams
  let exchange : Evidence.CliComparison := ⟨argv, input, streams, requests⟩
  Evidence.checkCliExchange exchange
  if id == "message-show-missing" then
    let unrelated := "error: unrelated <MESSAGE_ID>\n".toUTF8
    let observed (bytes : ByteArray) : Cli.Transition := {
      storage := input.common.rows, exitCode := status, stdout, stderr := bytes,
      effects := [.stderr bytes] }
    unless (Cli.replayBytes argv input (observed stderr)).isSome do
      throw "replayBytes: rejected captured stderr"
    unless (Cli.replayBytes argv input (observed unrelated)).isNone do
      throw "replayBytes: accepted unrelated stderr"
    requireRejection "unrelated stderr" (Evidence.checkCliBytes argv input { streams with stderr := unrelated })
    requireRejection "wrong stream" (Evidence.checkCliExchange
      { exchange with expected := { streams with stdout := stderr, stderr := ByteArray.empty } })
  else
    let _ ← Conformance.checkCliDispatch argv input { exitCode := status, stdout, stderr }
    requireRejection "changed application bytes" (Evidence.checkCliBytes argv input
      { streams with stdout := stdout.push 0 })

private def duplicateDatabaseEvent (record : Json) (select : Json → Bool) :
    Except String Json := do
  let events ← field record "database" Json.getArr?
  let some index := events.toList.findIdx? select
    | throw "database mutation target missing"
  let changed := events.toList.take (index + 1) ++ events.toList.drop index
  return record.setObjVal! "database" (.arr changed.toArray)

private def recordedSql (start : String) : Json → Bool
  | .arr #[.str "sql", .str statement] => (Backend.trim statement).startsWith start
  | _ => false

private def recordedOpen (mode : String) : Json → Bool
  | .arr #[.str "open", .str _, .str actual] => actual == mode
  | _ => false

private def jsonLines (source : String) : Except String (List Json) := do
  let "" :: reversed := (source.splitOn "\n").reverse | throw "truncated final JSONL record"
  reversed.reverse.mapM Json.parse

private def replay (source : String) : Except String Unit := do
  let mut seen := []
  for record in ← jsonLines source do
    let id ← field record "id" Json.getStr?
    unless ids.contains id do throw s!"{id}: unknown case"
    if seen.contains id then throw s!"{id}: duplicate case"
    checkCase id record |>.mapError (fun cause => s!"{id}: {cause}")
    if id == "message-show-row" then
      let events ← field record "database" Json.getArr?
      let some liveOpen := events.toList.findIdx? (recordedOpen "read-write existing")
        | throw "database mutation requires a live open"
      let repeated := (events.toList.take (liveOpen - 1)).toArray ++ events
      requireRejection "duplicated database preflight" (checkCase id (record.setObjVal! "database" (.arr repeated)))
      for (label, select) in [
        ("extra read-only database open", recordedOpen "read-only existing"),
        ("extra preflight schema read", recordedSql "PRAGMA schema_version"),
        ("extra message lookup", recordedSql "SELECT message_id, from_member_id, to_member_id")] do
        let mutated ← duplicateDatabaseEvent record select
        requireRejection label (checkCase id mutated)
    seen := id :: seen
  for id in ids do
    unless seen.contains id do throw s!"{id}: missing case"

private def names (items : List String) : Json := Lean.toJson items

private def inventoryArgument (name : String) (short : Option String := none)
    (index : Option Nat := none) (minimum : Nat := 1) (maximum : Option Nat := some 1)
    (required append last global : Bool := false) (choices : List String := []) : Json :=
  Json.mkObj [("name", .str name), ("short", Lean.toJson short), ("index", Lean.toJson index),
    ("minimum", Lean.toJson minimum), ("maximum", Lean.toJson maximum),
    ("required", .bool required), ("append", .bool append), ("last", .bool last),
    ("global", .bool global), ("conflicts", names []), ("choices", names choices)]

private def allPaths : List (List String) :=
  (Cli.Command.all.flatMap (fun command => (List.range (command.path.length + 1)).map command.path.take)).eraseDups

private def pathName (path : List String) : String := String.intercalate "/" path

private def checkInventory (nodes : List Json) : Except String Unit := do
  let mut seen := []
  for node in nodes do
    let path ← field node "path" strings
    let label := s!"inventory {pathName path}"
    unless allPaths.contains path do throw s!"{label}: unknown path"
    if seen.contains path then throw s!"{label}: duplicate path"
    seen := path :: seen
    let selected := Cli.Command.all.find? (fun command => command.path == path)
    unless (← node.getObj?).size == 5 do throw s!"{label}: unexpected fields"
    unless (← node.getObjVal? "hidden") == .bool (selected == some .memberRun) do
      throw s!"{label}: hidden differs"
    unless (← node.getObjVal? "leaf") == .bool selected.isSome do throw s!"{label}: leaf differs"
    let mut expected := [inventoryArgument "--database-url" (global := true),
      inventoryArgument "--help" (short := some "h") (minimum := 0) (maximum := some 0)]
    let mut groups := []
    if path.isEmpty then
      expected := expected ++ [inventoryArgument "--version" (short := some "V")
        (minimum := 0) (maximum := some 0)]
    if let some command := selected then
      let contract := command.syntax
      for option in contract.options do
        let flag := option.kind == .flag
        let repeated := contract.repeated == some option.name
        let choices := match option.kind with | .choices values => values | _ => []
        expected := expected ++ [inventoryArgument option.name
          (minimum := if flag then 0 else 1)
          (maximum := if repeated then none else some (if flag then 0 else 1))
          (required := option.required) (append := repeated) (choices := choices)]
      if command == .launch then
        expected := expected ++ [inventoryArgument "<COMMAND>" (index := some 1)
          (maximum := none) (required := true) (append := true) (last := true)]
      else
        for (position, index) in contract.positions.zipIdx do
          expected := expected ++ [inventoryArgument position.argument.name (index := some (index + 1))
            (maximum := if position.limit == 0 then none else some position.limit)
            (required := position.argument.required) (append := position.limit != 1)
            (last := position.afterSeparator)]
      groups := contract.exclusive.map fun (left, right) => Json.mkObj [
        ("arguments", names ([left, right].mergeSort (· ≤ ·))),
        ("required", .bool true), ("multiple", .bool false)]
    let actual := (← field node "arguments" Json.getArr?).toList
    unless actual.length == expected.length do throw s!"{label}: argument count differs"
    for argument in expected do
      let name ← field argument "name" Json.getStr?
      let found := actual.filter fun entry => (field entry "name" Json.getStr?).toOption == some name
      unless found == [argument] do
        throw s!"{label}: {name}: expected {argument.compress}, got {Lean.toJson found}"
    let actualGroups ← field node "groups" Json.getArr?
    let groupShape ← actualGroups.toList.mapM fun group => do
      let members ← field group "arguments" strings
      unless (← group.getObj?).size == 3 do throw s!"{label}: invalid group"
      pure <| Json.mkObj [("arguments", names (members.mergeSort (· ≤ ·))),
        ("required", ← group.getObjVal? "required"), ("multiple", ← group.getObjVal? "multiple")]
    unless groupShape == groups do throw s!"{label}: exclusive argument groups differ: {Lean.toJson groupShape}"
  unless seen.length == allPaths.length do
    throw s!"missing inventory paths: {repr (allPaths.filter (!seen.contains ·))}"

private def encodedHex (bytes : List UInt8) : String :=
  let digits := "0123456789abcdef".toList.toArray
  String.ofList (bytes.flatMap fun byte => [digits[byte.toNat / 16]!, digits[byte.toNat % 16]!])

private def parsedArguments (parsed : Cli.Invocation) : Json := Id.run do
  let mut args : List (String × List Json) := []
  for (name, value) in parsed.arguments do
    let name := if parsed.command == .launch && name == "<ARG>" then "<COMMAND>" else name
    let value := match value with
      | .flag => .bool true
      | .text text => .str text
      | .integer number => Lean.toJson number
      | .path bytes => Json.mkObj [("bytes", .str (encodedHex bytes))]
    let previous := args.find? (fun entry => entry.1 == name)
    args := (name, (previous.map Prod.snd).getD [] ++ [value]) :: args.filter (·.1 != name)
  return Json.mkObj (args.map fun (name, values) => (name, Lean.toJson values))

private def diagnosticCategories : Cli.Diagnostic → List String
  | .help _ true => ["DisplayHelp"]
  | .help _ false => ["DisplayHelpOnMissingArgumentOrSubcommand"]
  | .version => ["DisplayVersion"]
  | .unknownCommand _ => ["InvalidSubcommand", "UnknownArgument"]
  | .missingCommand _ => ["MissingSubcommand"]
  | .unexpected _ => ["UnknownArgument"]
  | .unexpectedValue .. => ["TooManyValues"]
  | .invalidUtf8 => ["InvalidUtf8"]
  | .missingValue _ => ["InvalidValue"]
  | .invalidValue .. => ["InvalidValue", "ValueValidation"]
  | .missing _ => ["MissingRequiredArgument"]
  | .conflict .. => ["ArgumentConflict"]

private def edgeArguments : List (String × List ByteArray) :=
  let text := [
    ("attached-repeat", ["setup", "--coding-agent=codex", "claude", "--help"]),
    ("detached-repeat", ["setup", "--coding-agent", "codex", "claude", "--help"]),
    ("conflict", ["message", "send", "--from-member-id=1", "--to-member-id=2", "body", "--file=-"]),
    ("required", ["message", "show"]), ("version-first", ["-Vh"]),
    ("help-first", ["-hV"]), ("help-repeat", ["-hh"]), ("group-help", ["member", "-hV"]),
    ("help-command", ["help", "help"]), ("help-value", ["--help=1"]),
    ("root-empty", []), ("group-empty", ["member"])]
  let invalid := ByteArray.mk #[128]
  text.map (fun (name, argv) => ("edge:" ++ name, argv.map String.toUTF8)) ++ [
    ("edge:invalid-only", [invalid]),
    ("edge:invalid-value", ["message".toUTF8, "show".toUTF8, invalid]),
    ("edge:invalid-before-version", [invalid, "--version".toUTF8]),
    ("edge:invalid-after-version", ["--version".toUTF8, invalid]),
    ("edge:descriptor-bytes", ["__member-run".toUTF8, "--descriptor".toUTF8, invalid])]

private def parserIds : List String := allPaths.flatMap (fun path =>
  ["help:" ++ pathName path, "unknown:" ++ pathName path]) ++
  Cli.Command.all.map (fun command => "parse:" ++ pathName command.path) ++ edgeArguments.map Prod.fst

private def checkParserCase (id version : String) (record : Json) : Except String Unit := do
  unless (← record.getObj?).size == 3 do throw "unexpected parser record fields"
  let argv ← (← field record "argv" strings).mapM decodeHex
  if let some (_, expected) := edgeArguments.find? (·.1 == id) then
    unless argv.map ByteArray.data == expected.map ByteArray.data do throw "argv: unexpected edge input"
  for (kind, token) in [("help:", "--help"), ("unknown:", "--cafleet-unknown-option")] do
    if id.startsWith kind then
      let suffix := (id.drop kind.length).toString
      let path := if suffix.isEmpty then [] else suffix.splitOn "/"
      unless argv.map ByteArray.data == (path ++ [token]).map (·.toUTF8.data) do
        throw "argv: unexpected path or probe argument"
  let result ← record.getObjVal? "result"
  let tag ← field result "tag" Json.getStr?
  match Cli.parseLocated argv with
  | .ok parsed =>
    unless tag == "parsed" do throw s!"result: expected parsed invocation, got {result.compress}"
    unless (← result.getObj?).size == 4 do throw "unexpected parsed result fields"
    if id.startsWith "parse:" then
      unless id == "parse:" ++ pathName parsed.command.path do throw "parsed a different leaf"
    unless (← result.getObjVal? "path") == names parsed.command.path do throw "path differs"
    unless (← result.getObjVal? "database") == Lean.toJson parsed.databaseUrl do throw "database differs"
    let expected := parsedArguments parsed
    unless (← result.getObjVal? "arguments") == expected do
      throw s!"arguments differ: expected {expected.compress}, got {(← result.getObjVal? "arguments").compress}"
  | .error (path, diagnostic) =>
    unless !id.startsWith "parse:" do throw s!"required successful parse, got {repr diagnostic}"
    unless tag == "early" do throw s!"result: expected early exit {repr diagnostic}"
    unless (← result.getObj?).size == 8 do throw "unexpected early result fields"
    let effects ← result.getObjVal? "effects"
    unless effects == Json.mkObj [("home_entries", Lean.toJson (0 : Nat)), ("sql_bytes", Lean.toJson (0 : Nat))] do
      throw "effects: early exit changed HOME or ran SQL"
    let category ← field result "category" Json.getStr?
    unless (diagnosticCategories diagnostic).contains category do
      throw s!"category: {category} for {repr diagnostic}"
    let fields ← field result "fields" Json.getObj?
    for (name, value) in fields.toList do
      unless value.getStr?.isOk || (strings value).isOk do throw s!"fields: invalid {name}"
    let matchesField (name : String) (value : Json) : Except String Unit := do
      unless fields.get? name == some value do throw s!"fields: {name} differs"
    match diagnostic with
    | .missing names => matchesField "InvalidArg" (Lean.toJson names)
    | .unexpected token => matchesField "InvalidArg" (.str token)
    | .unexpectedValue name value =>
      matchesField "InvalidArg" (.str name)
      matchesField "InvalidValue" (.str value)
    | .unknownCommand token =>
      matchesField (if category == "InvalidSubcommand" then "InvalidSubcommand" else "InvalidArg") (.str token)
    | .conflict first second =>
      matchesField "InvalidArg" (.str first)
      if first != second then matchesField "PriorArg" (.str second)
    | _ => pure ()
    let status ← field result "status" Json.getNat?
    let stdout ← field result "stdout" (fun value => value.getStr?.bind decodeHex)
    let stderr ← field result "stderr" (fun value => value.getStr?.bind decodeHex)
    let hasUsage stream := ((Formatting.stripAnsi (String.fromUTF8Lossy stream)).splitOn "\n").any fun line =>
      (Backend.words line).head? == some "Usage:"
    let expectedPath := if hasUsage stdout || hasUsage stderr then names path else .null
    unless (← result.getObjVal? "path") == expectedPath do throw "early exit path differs"
    Evidence.checkCliBytes argv (host "/cli-parser-fixture" version) ⟨status, stdout, stderr⟩

private def replayParser (source : String) : Except String Nat := do
  let header :: records ← jsonLines source | throw "missing parser inventory"
  unless (← header.getObj?).size == 2 do throw "unexpected parser header fields"
  let version ← field header "version" Json.getStr?
  checkInventory (← field header "inventory" Json.getArr?).toList
  let mut seen := []
  for record in records do
    let id ← field record "id" Json.getStr?
    unless parserIds.contains id do throw s!"{id}: unknown parser case"
    if seen.contains id then throw s!"{id}: duplicate parser case"
    checkParserCase id version record |>.mapError (fun cause => s!"{id}: {cause}")
    if id == "help:" then
      let result ← record.getObjVal? "result"
      let mutate (key : String) (value : Json) := record.setObjVal! "result" (result.setObjVal! key value)
      requireRejection "wrong help category" (checkParserCase id version (mutate "category" (.str "DisplayVersion")))
      requireRejection "early exit write" (checkParserCase id version (mutate "effects"
        (Json.mkObj [("home_entries", Lean.toJson (1 : Nat)), ("sql_bytes", Lean.toJson (0 : Nat))])))
    if id == "help:member/prompt" then
      let result ← record.getObjVal? "result"
      let mutate (key : String) (value : Json) := record.setObjVal! "result" (result.setObjVal! key value)
      requireRejection "missing help path" (checkParserCase id version (mutate "path" .null))
      let captured ← field result "stdout" (fun value => value.getStr?.bind decodeHex)
      let rendered := String.fromUTF8Lossy captured
      for (label, original, changed) in [
          ("missing required option metavar", "--from-member-id <DIRECTOR_MEMBER_ID>", "--from-member-id"),
          ("swapped positionals", "<MEMBER_ID> <TEXT>", "<TEXT> <MEMBER_ID>")] do
        let mutated := String.intercalate "\n" ((rendered.splitOn "\n").map fun line =>
          if (Backend.words line).head? == some "Usage:" then line.replace original changed else line)
        if mutated == rendered then throw s!"{label}: mutation did not change the captured usage"
        requireRejection label (checkParserCase id version
          (mutate "stdout" (.str (encodedHex mutated.toUTF8.data.toList))))
    if id == "edge:conflict" then
      let result ← record.getObjVal? "result"
      let checked := fun fields =>
        checkParserCase id version (record.setObjVal! "result" (result.setObjVal! "fields" fields))
      requireRejection "missing conflict arguments" (checked (Json.mkObj []))
      let fields ← result.getObjVal? "fields"
      requireRejection "changed conflicting argument" (checked (fields.setObjVal! "InvalidArg" (.str "--json")))
      requireRejection "changed prior argument" (checked (fields.setObjVal! "PriorArg" (.str "--json")))
    seen := id :: seen
  for id in parserIds do
    unless seen.contains id do throw s!"{id}: missing parser case"
  return seen.length

private structure DispatchWitness where
  command : Cli.Command
  tail : List String

private def dispatchWitnesses : List DispatchWitness :=
  [⟨.launch, ["--", "child"]⟩,
   ⟨.memberRun, ["--descriptor", "relative"]⟩,
   ⟨.setup, ["--coding-agent", "codex"]⟩,
   ⟨.doctor, ["--json"]⟩,
   ⟨.fleetCreate, ["--name", "proof", "--coding-agent", "codex"]⟩,
   ⟨.fleetList, ["--json"]⟩,
   ⟨.fleetShow, ["1", "--json"]⟩,
   ⟨.fleetDelete, ["1", "--json"]⟩,
   ⟨.memberCreate, ["--fleet-id", "1", "--name", "proof", "--description", "proof", "--coding-agent",
      "codex", "--permission-mode", "fixture-invalid", "body"]⟩,
   ⟨.memberDelete, ["1"]⟩,
   ⟨.memberShow, ["1", "--json"]⟩,
   ⟨.memberList, ["1", "--json"]⟩,
   ⟨.memberPrompt, ["1", "--from-member-id", "1", "proof"]⟩,
   ⟨.memberExec, ["1", "--from-member-id", "1", "proof"]⟩,
   ⟨.memberPress, ["2", "--from-member-id", "2", "Enter"]⟩,
   ⟨.memberCapture, ["1", "--lines", "1"]⟩,
   ⟨.messageSend, ["--from-member-id", "1", "--to-member-id", "2", "proof"]⟩,
   ⟨.eventShow, ["9"]⟩,
   ⟨.inputShow, ["9"]⟩,
   ⟨.inputReconcile, ["9", "--from-member-id", "3", "--disposition", "submitted", "--evidence-ref", "proof"]⟩,
   ⟨.permissionInspect, ["9", "--event-id", "9", "--from-member-id", "3"]⟩,
   ⟨.permissionRespond, ["9", "--event-id", "9", "--from-member-id", "3", "--expected-run-id", "8",
      "--expected-owner-epoch", "1", "--request-token", String.ofList (List.replicate 64 'a'), "--decision", "allow"]⟩]

private def fleetLookup := sql "FROM fleets WHERE fleet_id=1"

private def memberFleet (id : Nat) := sql s!"SELECT fleet_id, status FROM members WHERE member_id={id}"

private def memberStatus (id : Nat) := sql s!"SELECT status FROM members WHERE member_id={id} AND fleet_id=1"

private def activeMember (id : Nat) : DatabaseTrace :=
  [memberFleet id, fleetLookup, memberStatus id,
    sql s!"WHERE m.member_id={id} AND m.fleet_id=1 AND m.status='active'",
    sql s!"SELECT run_id FROM member_runs WHERE member_id={id} ORDER BY run_id DESC LIMIT 1"]

private def directorCheck (id : Nat) : DatabaseTrace :=
  [sql s!"SELECT fleet_id FROM members WHERE member_id={id} AND status='active'",
    sql s!"SELECT 1 FROM fleets WHERE fleet_id=1 AND deleted_at IS NULL AND director_member_id={id}"]

private def directorPlacement := sql
  "LEFT JOIN member_placements p ON p.member_id=f.director_member_id WHERE f.fleet_id=1"

private def dispatchOperations : Cli.Command → DatabaseTrace
  | .doctor => [sql "SELECT (SELECT MAX(r.run_id) FROM member_runs r WHERE r.member_id=m.member_id)",
      sql "LEFT JOIN director_sessions s ON s.fleet_id=f.fleet_id"]
  | .fleetList => [sql "FROM fleets f WHERE f.deleted_at IS NULL"]
  | .fleetShow | .memberCreate => [fleetLookup]
  | .fleetDelete => budgeted [fleetLookup]
  | .memberDelete => budgeted (activeMember 1) ++
      budgeted ([sql "BEGIN IMMEDIATE"] ++ activeMember 1 ++ [sql "ROLLBACK"])
  | .memberShow => activeMember 1 ++
      [sql "FROM director_sessions WHERE fleet_id=1 AND coding_agent='claude'"]
  | .memberList => [fleetLookup, memberStatus 1,
      sql "WHERE m.fleet_id=1 AND m.status='active' ORDER BY m.member_id"]
  | .memberPrompt | .memberExec => directorCheck 1 ++ budgeted (activeMember 1)
  | .memberPress => directorCheck 2 ++ budgeted (activeMember 2 ++ [directorPlacement])
  | .memberCapture => activeMember 1 ++ [directorPlacement]
  | .messageSend => budgeted [sql "BEGIN IMMEDIATE", memberFleet 1, sql "ROLLBACK"]
  | .eventShow => [sql "FROM member_runtime_events WHERE event_id=9"]
  | .inputShow => [sql "FROM member_input_operations WHERE input_id=9"]
  | .inputReconcile =>
      [sql "FROM member_input_operations i JOIN member_runs r ON r.run_id=i.run_id WHERE i.input_id=9"] ++
      budgeted [sql "BEGIN DEFERRED", sql "FROM member_input_operations WHERE input_id=9", sql "ROLLBACK"]
  | .permissionInspect =>
      budgeted [sql "BEGIN DEFERRED", sql "FROM member_interactions WHERE interaction_id=9", sql "ROLLBACK"]
  | .permissionRespond =>
      [sql "FROM member_interactions i JOIN member_runs r ON r.run_id=i.run_id WHERE i.interaction_id=9"] ++
      budgeted ([sql "BEGIN DEFERRED"] ++ schemaStatements false ++ [["schema", "current"],
        sql "SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1",
        sql "FROM member_runs WHERE run_id=8", sql "ROLLBACK"])
  | .launch | .memberRun | .setup | .fleetCreate | .messageShow => []

private def checkOperationTrace (expected actual : DatabaseTrace) : Except String Unit := do
  unless expected.length == actual.length do
    throw s!"expected {expected.length} database operation events, observed {actual.length}"
  for ((wanted, seen), index) in (expected.zip actual).zipIdx do
    let agrees : Bool := match wanted, seen with
      | ["sql", fragment], ["sql", statement] =>
        decide (((" " ++ statement ++ " ").splitOn (" " ++ fragment ++ " ")).length > 1)
      | _, _ => wanted == seen
    unless agrees do throw s!"database operation event {index + 1}: expected {wanted}, observed {seen}"

private def directorRows (stamp : String) (id : Int := 1) : Storage.Rows :=
  { fleets := [⟨1, "proof", stamp, none, some id, 0⟩]
    members := [⟨id, 1, "Director", "Root Director for this fleet", stamp, "active"⟩]
    placements := [⟨id, "main", "/nonexistent/cafleet-test/tmux.sock", "tmux", "claude",
      stamp, 0, "left", some "@1", some "main", some "%0"⟩]
    fleetSequence := 1
    memberSequence := id }

private def directorDelete : Cli.Member.DeleteEvidence :=
  { paneLocks := [⟨0, .ok true⟩], rechecks := [(0, .unchanged)]
    layoutLock := .error "Director deletion must stop before the layout lock"
    ownerProcess := .error "Director deletion must stop before reading the owner"
    shutdown := .error "Director deletion must stop before shutdown"
    recovery := .error "Director deletion must stop before recovery"
    close := .error "Director deletion must stop before closing"
    finalize := .error "Director deletion must stop before finalization"
    restore := .error "Director deletion must stop before restoration" }

private def directorPress (path : String) : Cli.Control.PressEvidence :=
  { mux := .ok ⟨.tmux, "/nonexistent/cafleet-test/tmux.sock"⟩
    canonicalDatabase := .ok path, now := 0, deadline := 5000, dispatchAt := 0
    attempts := [], signalMask := ⟨0, []⟩, deferSignals := .ok (), deferredSignals := []
    afterLock := .error "Director press must stop before locking"
    target := [], revalidated := .error "Director press must stop before revalidation"
    descriptorIdentity := .error "Director press must stop before locking"
    namedIdentity := .error "Director press must stop before locking"
    release := .ok (), writing := [] }

private def createEvidence (record : Json) : Except String Cli.Fleet.CreateEvidence := do
  let ancestry ← record.getObjVal? "ancestry"
  unless (← ancestry.getObj?).size == 3 do throw "unexpected ancestry fields"
  let pid ← field ancestry "pid" Json.getInt?
  unless pid > 1 do throw "expected a non-init caller pid"
  let candidate ← field ancestry "candidate" Json.getStr?
  let ending ← ancestry.getObjVal? "end"
  let tag ← field ending "tag" Json.getStr?
  let exe : Cli.Fleet.ExecutableIdentity := ⟨"/bin/fixture-child", 1, 2⟩
  let entry (current parent : Int) (argv : String) : Cli.Fleet.ProcessObservation :=
    .linux (.read s!"{current} (fixture-child) S {parent}".toUTF8)
      (.read argv.toUTF8) (.ok exe) (.ok (some "fixture"))
  unless tag == "complete" || candidate == "none" do
    throw "incomplete ancestry cannot classify launch candidates"
  let read ← match tag with
    | "complete" =>
      let parent := pid + 1
      match candidate with
      | "none" => pure fun (_ : Int) => entry pid 1 exe.path
      | "invalid-command" | "foreign-launch" =>
        let argv := if candidate == "invalid-command" then "cafleet\x00fixture-invalid"
          else "cafleet\x00launch\x00--\x00child"
        pure fun (current : Int) =>
          if current == parent then entry parent 1 argv else entry pid parent exe.path
      | _ => throw s!"unknown ancestry candidate {candidate}"
    | "stopped" =>
      let stopped ← field ending "pid" Json.getInt?
      unless stopped > 1 do throw "invalid stopped ancestor"
      pure fun (current : Int) =>
        if current == stopped then .linux .missing .missing (.ok exe) (.ok none)
        else entry pid stopped exe.path
    | "unreadable" =>
      let cause ← field ending "cause" Json.getStr?
      let some detail := cause.dropPrefix? "cannot run ps: "
        | throw s!"unsupported ancestry read failure: {cause}"
      pure fun (_ : Int) => .mac (.ok (some "fixture")) (.error detail.toString)
        (.encoded ByteArray.empty) (.ok exe) 501
    | _ => throw s!"unknown ancestry end {tag}"
  return {
    own := ⟨"/bin/cafleet", 1, 1⟩
    callerPid := pid
    processes := read
    selectedDatabaseIdentity := "proof"
    attach := .ok none
    reread := .ok none
    liveWrapper := .ok none
    liveChild := .ok none
    callerMux := ⟨.notStarted "empty PATH", .ok ""⟩
    muxAvailable := .ok ()
    verifyPaneAt := 0
    paneVerification := []
    linuxStatus := none
    transactionChecks := .ok ()
    postNamingChecks := .ok ()
    monotonicStart := 0
    naming := []
    commit := .committed
    bindingReread := .ok none
  }

private def dispatchHost (command : Cli.Command) (path version : String) (record : Json) :
    Except String Cli.HostEvidence := do
  let base := host path version
  let stamp := "2026-02-03T01:02:00+00:00"
  let rows := if command == .fleetDelete then
    let active := directorRows stamp
    { active with
      fleets := active.fleets.map (fun fleet => { fleet with deletedAt := some stamp })
      members := active.members.map (fun member => { member with status := "deregistered" })
      placements := [] }
  else if command == .memberPress then
    directorRows stamp 2
  else if [.fleetShow, .memberList, .memberCreate, .memberDelete, .memberShow, .memberPrompt,
      .memberExec, .memberCapture].contains command then
    directorRows stamp
  else {}
  let common := { base.common with rows }
  let common := if command == .setup then
    let previous : Storage.FileObservation := .existing
      ⟨.readable, .ok 1128351299, .ok [⟨.table, "cafleet_database"⟩],
        .ok (some (.text "fixture-legacy"))⟩
    { common with
      environment := [("HOME", "/cafleet-conformance-home".toUTF8)]
      database := common.database.map (fun db => { db with preflight := previous }) }
  else if command == .doctor then
    let environment : Config.Environment :=
      [("HOME", "/cafleet-conformance-home".toUTF8), ("TMUX", "cafleet-test,1,0".toUTF8)]
    let assets : Release.Tree := .ok [⟨["fixture".toUTF8], .file "fixture".toUTF8⟩]
    { common with
      environment
      release := { common.release with
        schema := "CREATE TABLE observation (id INTEGER);".toUTF8
        skills := assets
        presets := assets
        extensions := assets } }
  else common
  let create ← if command == .fleetCreate then some <$> createEvidence record else pure none
  return { base with
    common
    fleet.launch := some { prepare := .ok (), rawMode := .ok (), terminalSize := .ok (24, 80), spawn := .ok 0 }
    fleet.create := create
    member.delete := fun id => if id == 1 then some directorDelete else none
    control.capture := [(1, ⟨.ok ⟨.tmux, "/nonexistent/cafleet-test/tmux.sock"⟩, .ok "first\nlast\n"⟩)]
    control.press := [(2, directorPress path)]
    doctor.mux.available := .error "tmux binary not found on PATH"
    messages := { beginWrite := some (.ok ()), statement := some (.ok ()) } }

private def checkDispatchDatabase (command : Cli.Command) (path : String) (events : DatabaseTrace)
    (checked : Cli.Transition) : Except String Unit := do
  let (startup, operation) ← match command with
    | .launch => pure ([], events)
    | .memberRun => takeDatabase path "read-write create" "current" false events
    | .setup => takeDatabase path "read-only existing" "incompatible" true events
    | .doctor => do
      let (preflight, remaining) ← takeDatabase path "read-only existing" "current" true events
      let (live, operation) ← takeDatabase path "read-only existing" "current" false remaining
      let (_, [preflightPath]) :: preflight := preflight | throw "missing doctor preflight path"
      let _ :: (_, [livePath]) :: configuration := live | throw "missing doctor live database path"
      pure ([("classify database read-only within 5000 ms", [preflightPath])] ++ preflight ++
        [("open existing database read-only", [livePath])] ++ configuration, operation)
    | _ => invocationDatabase path events
  checkOperationTrace (dispatchOperations command) operation
  let projected ← match command with
    | .fleetShow => do
      let [["sql", statement]] := operation | throw "expected one fleet lookup"
      let [_, id] := statement.splitOn " FROM fleets WHERE fleet_id="
        | throw "expected a lookup by fleet ID"
      pure [("read fleet", [id])]
    | .doctor =>
      pure [("read live member runs", [path]), ("read live Director placements", [path])]
    | _ => pure []
  let databaseRequests := ["inspect database", "open database for read-only preflight", "open database",
    "configure database connection", "bound database wait", "restore database busy timeout",
    "classify database read-only within 5000 ms", "open existing database read-only",
    "read live member runs", "read live Director placements", "read fleet"]
  let modeled := checked.effects.filterMap fun
    | .request name args => if databaseRequests.contains name then some (name, args) else none
    | _ => none
  unless modeled == startup ++ projected do
    throw s!"modeled database requests {modeled} differ from observed projection {startup ++ projected}"

private def checkDispatch (witness : DispatchWitness) (record : Json) : Except String Unit := do
  let fields := if [.fleetCreate, .memberCapture].contains witness.command then 10 else 9
  unless (← record.getObj?).size == fields do throw "unexpected dispatch record fields"
  let argv ← (← field record "argv" strings).mapM decodeHex
  let "--database-url" :: url :: command ← decodeArgv argv | throw "argv: expected database URL"
  unless command == witness.command.path ++ witness.tail do throw "argv: unexpected invocation"
  let parsed ← (Cli.parseBytes argv).mapError (fun error => s!"argv: {repr error}")
  unless parsed.command == witness.command do throw "argv: parsed command differs"
  let path ← Storage.databasePath url
  unless path.startsWith "/" do throw "argv: expected absolute database path"
  let version ← field record "version" Json.getStr?
  let status ← field record "status" Json.getNat?
  let stdout ← field record "stdout" (fun value => value.getStr?.bind decodeHex)
  let stderr ← field record "stderr" (fun value => value.getStr?.bind decodeHex)
  let events ← databaseTrace record
  let before ← field record "rows_before" Json.getStr? >>= decodeHex
  let after ← field record "rows_after" Json.getStr? >>= decodeHex
  unless before.size == 32 && before.data == after.data do throw "durable rows changed"
  let input ← dispatchHost witness.command path version record
  let observation : Cli.Transition := { exitCode := status, stdout, stderr }
  let ⟨checked, _⟩ ← Conformance.checkCliDispatch argv input observation
  checkDispatchDatabase witness.command path events checked
  if witness.command == .memberCapture then
    let actual ← field record "mux_argv" strings
    let calls := checked.effects.filterMap fun effect => match effect with
      | .request "capture pane" args => some args
      | _ => none
    unless calls == [actual] do throw "capture multiplexer argv differs"
  unless checked.effects.all (fun effect => match effect with
    | .commit _ | .setup _ => false
    | _ => true) do throw "unexpected committed effect"

private def replayDispatch (source : String) : Except String Nat := do
  let commands := dispatchWitnesses.map (·.command)
  unless Cli.Command.all.all (fun command => command == .messageShow || commands.contains command) &&
      !commands.contains .messageShow && commands.eraseDups == commands do
    throw "dispatch witnesses must cover every command exactly once with the message-show slice"
  let mut seen := []
  let records ← jsonLines source
  for record in records do
    let id ← field record "id" Json.getStr?
    let some witness := dispatchWitnesses.find? (fun entry => pathName entry.command.path == id)
      | throw s!"{id}: unknown dispatch case"
    if seen.contains id then throw s!"{id}: duplicate dispatch case"
    checkDispatch witness record |>.mapError (fun cause => s!"{id}: {cause}")
    if witness.command == .fleetShow then
      let duplicate ← duplicateDatabaseEvent record (recordedSql "SELECT fleet_id, name, created_at")
      requireRejection "duplicated fleet lookup" (checkDispatch witness duplicate)
    if witness.command == .doctor then
      let events ← field record "database" Json.getArr?
      let last :: penultimate :: earlier := events.toList.reverse
        | throw "database mutation requires two doctor reads"
      let changed := (earlier.reverse ++ [last, penultimate]).toArray
      requireRejection "reordered doctor reads"
        (checkDispatch witness (record.setObjVal! "database" (.arr changed)))
    seen := id :: seen
  for witness in dispatchWitnesses do
    let id := pathName witness.command.path
    unless seen.contains id do throw s!"{id}: missing dispatch case"
  for (command, other) in [(Cli.Command.memberShow, Cli.Command.memberDelete),
      (.memberDelete, .memberShow)] do
    let id := pathName command.path
    let otherId := pathName other.path
    let some witness := dispatchWitnesses.find? (·.command == command)
      | throw s!"{id}: missing witness"
    let some record := records.find? (fun record => (record.getObjVal? "id").toOption == some (.str id))
      | throw s!"{id}: missing record"
    let some swapped := records.find? (fun record => (record.getObjVal? "id").toOption == some (.str otherId))
      | throw s!"{otherId}: missing record"
    let mut replacement := record
    for key in ["status", "stdout", "stderr"] do
      replacement := replacement.setObjVal! key (← swapped.getObjVal? key)
    requireRejection s!"{id}: swapped observation from {otherId}" (checkDispatch witness replacement)
  return seen.length

private def readEvidence (file : System.FilePath) : IO String := do
  let some source := String.fromUTF8? (← IO.FS.readBinFile file)
    | throw <| IO.userError s!"{file}: invalid UTF-8"
  return source

private def replayCaptureWrites (source : String) : Except String Nat := do
  let records ← (← Json.parse source).getArr?
  let mut seen := []
  for record in records do
    unless (← record.getObj?).size == 8 do throw "unexpected capture write record fields"
    let fault ← field record "fault" Json.getStr?
    if seen.contains fault then throw s!"duplicate capture write fault {fault}"
    let detail ← field record "detail" Json.getStr?
    let writer ← match fault with
      | "broken-pipe" => pure Formatting.WriteResult.brokenPipe
      | "other" => pure (.failed detail)
      | _ => throw s!"unknown capture write fault {fault}"
    let bytes (name : String) := field record name (fun value => value.getStr?.bind decodeHex)
    let evidence : Evidence.CliWriterObservation := {
      attempted := ← bytes "attempted"
      acceptedCount := ← field record "accepted_count" Json.getNat?
      remaining := ← bytes "remaining"
      writer
      observed := ⟨← field record "status" Json.getNat?, ← bytes "accepted", ← bytes "stderr"⟩
    }
    unless evidence.acceptedCount > 0 && !evidence.remaining.isEmpty do
      throw s!"{fault}: expected a partial write before suffix failure"
    let rendered := Formatting.Result.capture (Formatting.stripAnsi "old\r\x1b[31m雪\x1b[0m\nold\r緑")
    let check := Evidence.checkCliWriter rendered 0 ""
    check evidence |>.mapError (fun cause => s!"{fault}: {cause}")
    let accepted := evidence.observed.stdout
    let changedPrefix := (ByteArray.empty.push 0) ++ accepted.extract 1 accepted.size
    requireRejection s!"{fault}: changed accepted prefix" (check {
      evidence with observed := { evidence.observed with stdout := changedPrefix } })
    seen := fault :: seen
  unless seen.length == 2 do throw "expected broken-pipe and other capture write cases"
  return seen.length

private def runCaptureWrites : IO Unit := do
  let some directory ← IO.getEnv "CAFLEET_ADAPTER_EVIDENCE" | return
  let file := System.FilePath.join directory "capture-writes.json"
  match replayCaptureWrites (← readEvidence file) with
  | .error cause => throw <| IO.userError s!"{file}: {cause}"
  | .ok count => IO.println s!"Replayed {count} CLI capture write cases"

private def runSlice (file : String) : IO Unit := do
  let source ← readEvidence file
  let checked : Except String Unit := do
    replay source
    let first :: rest := source.splitOn "\n" | throw "expected evidence records"
    requireRejection "malformed JSONL" (replay (source ++ "!\n"))
    let malformed := (← Json.parse first).setObjVal! "argv" (names ["zz"])
    requireRejection "malformed argv" (replay (String.intercalate "\n" (malformed.compress :: rest)))
    requireRejection "missing JSONL record" (replay (first ++ "\n"))
    requireRejection "duplicate JSONL record" (replay (source ++ first ++ "\n"))
    requireRejection "truncated JSONL record" (replay ((source.dropEnd 1).toString))
  match checked with
  | .error cause => throw <| IO.userError s!"{file}: {cause}"
  | .ok () => IO.println s!"Replayed {ids.length} paired CLI cases"

def main (args : List String) : IO Unit := do
  match args with
  | [file] => runSlice file
  | [file, parserFile] =>
    runSlice file
    match replayParser (← readEvidence parserFile) with
    | .error cause => throw <| IO.userError s!"{parserFile}: {cause}"
    | .ok count => IO.println s!"Replayed {count} CLI parser cases"
  | [file, parserFile, dispatchFile] =>
    runSlice file
    match replayParser (← readEvidence parserFile) with
    | .error cause => throw <| IO.userError s!"{parserFile}: {cause}"
    | .ok count => IO.println s!"Replayed {count} CLI parser cases"
    match replayDispatch (← readEvidence dispatchFile) with
    | .error cause => throw <| IO.userError s!"{dispatchFile}: {cause}"
    | .ok count => IO.println s!"Replayed {count} CLI dispatch cases"
  | _ => throw <| IO.userError "usage: lean --run check/CLI.lean EVIDENCE [PARSER_EVIDENCE [DISPATCH_EVIDENCE]]"
  runCaptureWrites
