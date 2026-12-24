import Spec.Cli.Syntax

namespace Cli

inductive Diagnostic where
  | help (path : List String) (requested : Bool)
  | version
  | unknownCommand (token : String)
  | missingCommand (path : List String)
  | unexpected (token : String)
  | missingValue (name : String)
  | invalidValue (name value : String) (choices : List String := [])
  | missing (arguments : List String)
  | conflict (first second : String)
  deriving DecidableEq, Repr

def Diagnostic.headline : Diagnostic → Option String
  | .help .. | .version => none
  | .unknownCommand token => some s!"unrecognized subcommand '{token}'"
  | .missingCommand path => some s!"'cafleet {String.intercalate " " path}' requires a subcommand"
  | .unexpected token => some s!"unexpected argument '{token}' found"
  | .missingValue name => some s!"a value is required for '{name}'"
  | .invalidValue name value [] => some s!"invalid value '{value}' for '{name}'"
  | .invalidValue name value choices =>
      some s!"invalid value '{value}' for '{name}' (possible values: {String.intercalate ", " choices})"
  | .missing args =>
      some s!"the following required arguments were not provided: {String.intercalate ", " args}"
  | .conflict first second =>
      if first == second then some s!"the argument '{first}' cannot be used multiple times"
      else some s!"the argument '{first}' cannot be used with '{second}'"

inductive ArgumentValue where
  | flag
  | text (value : String)
  | integer (value : Int)
  deriving DecidableEq, Repr

def blank (text : String) : Bool := text.toList.all Backend.whitespace

private def asciiDigit (c : Char) : Bool := '0' ≤ c && c ≤ '9'
private def asciiLower (c : Char) : Bool := 'a' ≤ c && c ≤ 'z'

private def decimal (text : String) : Option Int := do
  let (negative, digits) := match text.toList with
    | '+' :: rest => (false, rest)
    | '-' :: rest => (true, rest)
    | digits => (false, digits)
  if digits.isEmpty || !digits.all asciiDigit then none else
    let magnitude := digits.foldl (fun n c => n * 10 + (c.toNat - '0'.toNat)) 0
    let value := if negative then -(Int.ofNat magnitude) else Int.ofNat magnitude
    if -9223372036854775808 ≤ value && value ≤ 9223372036854775807 then some value else none

private def value (argument : Argument) (text : String) : Except Diagnostic ArgumentValue := do
  let invalid := fun choices => Diagnostic.invalidValue argument.name text choices
  match argument.kind with
  | .integer | .positive =>
      match decimal text with
      | some id =>
          if argument.kind == .positive && id ≤ 0 then throw (invalid []) else pure (.integer id)
      | none => throw (invalid [])
  | .flag => throw (invalid [])
  | .text => pure (.text text)
  | .nonblank => if blank text then throw (invalid []) else pure (.text text)
  | .choices choices =>
      if choices.contains text then pure (.text text) else throw (invalid choices)
  | .choiceId =>
      let parts := text.splitOn "-"
      let valid := text.utf8ByteSize ≤ 64 && parts.all
        (fun part => !part.isEmpty && part.toList.all (fun c => asciiLower c || asciiDigit c))
      if valid then pure (.text text) else throw (invalid [])
  | .requestToken =>
      let valid := text.utf8ByteSize == 64 &&
        text.toList.all (fun c => asciiDigit c || ('a' ≤ c && c ≤ 'f'))
      if valid then pure (.text text) else throw (invalid [])

structure Invocation where
  command : Command
  arguments : List (String × ArgumentValue)
  databaseUrl : Option String
  deriving DecidableEq, Repr

def Invocation.texts (inv : Invocation) (name : String) : List String :=
  inv.arguments.filterMap fun
    | (key, .text text) => if key == name then some text else none
    | _ => none

def Invocation.integer (inv : Invocation) (name : String) : Option Int :=
  inv.arguments.findSome? fun
    | (key, .integer n) => if key == name then some n else none
    | _ => none

def Invocation.flag (inv : Invocation) (name : String) : Bool :=
  inv.arguments.contains (name, .flag)

private def commandAt (path : List String) : Option Command :=
  Command.all.find? (fun command => command.path == path)

private def subcommandAt (path : List String) : Bool :=
  Command.all.any (fun command => command.path.take path.length == path)

private def displayArgument (command : Command) (argument : Argument) : String :=
  if !argument.name.startsWith "--" || argument.kind == .flag then argument.name else
    let token :=
      match command, argument.name with
      | .setup, "--coding-agent" => "AGENT"
      | _, "--file" => "PATH"
      | _, "--fleet-id" => "INT"
      | _, "--permission-mode" => "MODE"
      | _, "--descriptor" => "ABSOLUTE_PATH"
      | .memberPrompt, "--from-member-id"
      | .memberExec, "--from-member-id"
      | .memberPress, "--from-member-id"
      | .inputReconcile, "--from-member-id" => "DIRECTOR_MEMBER_ID"
      | _, name => String.ofList (name.toList.drop 2 |>.map fun c =>
          if c == '-' then '_' else c.toUpper)
    argument.name ++ " <" ++ token ++ ">"

private structure State where
  path : List String := []
  args : List (String × ArgumentValue) := []
  db : DatabaseOptions := {}
  separated : Bool := false

private def State.level (state : State) : Level :=
  if state.path.isEmpty then .root else
  if (commandAt state.path).isSome then .leaf else .group

private def State.seen (state : State) (name : String) : Bool :=
  state.args.any (fun arg => arg.1 == name)

private def State.push (state : State) (name : String) (arg : ArgumentValue) : State :=
  { state with args := (name, arg) :: state.args }

private def looksLikeOption (arg : String) : Bool :=
  arg != "-" && arg.startsWith "-"

private def splitOption (arg : String) : String × Option String :=
  match arg.splitOn "=" with
  | name :: first :: rest => (name, some (String.intercalate "=" (first :: rest)))
  | _ => (arg, none)

private def optionValue (name : String) (attached : Option String) (tail : List String) :
    Except Diagnostic (String × List String) :=
  match attached, tail with
  | some text, _ => .ok (text, tail)
  | none, next :: rest =>
      if looksLikeOption next then .error (.missingValue name) else .ok (next, rest)
  | none, [] => .error (.missingValue name)

private def consumeOption (state : State) (token : String) (tail : List String) :
    Except Diagnostic (State × List String) := do
  let (name, attached) := splitOption token
  if name == "--database-url" then
    let label := "--database-url <URL>"
    let (url, rest) ← optionValue label attached tail
    match state.db.add state.level url with
    | some db => return ({ state with db }, rest)
    | none => throw (.conflict label label)
  else
    let some command := commandAt state.path | throw (.unexpected token)
    let some argument := command.syntax.options.find? (fun arg => arg.name == name)
      | throw (.unexpected token)
    let repeated := command.syntax.repeated == some name
    let label := displayArgument command argument
    let displayed := { argument with name := label }
    if !repeated && state.seen name then throw (.conflict label label)
    if argument.kind == .flag then
      match attached with
      | some text => throw (.invalidValue name text)
      | none => return (state.push name .flag, tail)
    else
      let (first, rest) ← optionValue label attached tail
      let first ← value displayed first
      let state := state.push name first
      if repeated then
        let values := rest.takeWhile (fun input => !looksLikeOption input)
        let state ← values.foldlM (fun current input => do
          let parsed ← value displayed input
          pure (current.push name parsed)) state
        return (state, rest.drop values.length)
      else
        return (state, rest)

private def consumePositional (state : State) (token : String) (command : Command) :
    Except Diagnostic State := do
  let some position := command.syntax.positions.find? (fun p =>
    let used := (state.args.filter (fun arg => arg.1 == p.argument.name)).length
    (!p.afterSeparator || state.separated) && (p.limit == 0 || used < p.limit))
    | throw (.unexpected token)
  let parsed ← value position.argument token
  return state.push position.argument.name parsed

private def finish (state : State) : Except Diagnostic Invocation := do
  let some command := commandAt state.path | throw (.missingCommand state.path)
  let display (name : String) := match command.syntax.options.find? (·.name == name) with
    | none => name
    | some argument => displayArgument command argument
  for (first, second) in command.syntax.exclusive do
    if state.seen first && state.seen second then throw (.conflict (display first) (display second))
  let required := command.syntax.positions.map (·.argument) ++ command.syntax.options
  let missing := required.filter (fun arg => arg.required && !state.seen arg.name)
  let sources := command.syntax.exclusive.filterMap (fun (first, second) =>
    if !state.seen first && !state.seen second then
      some (display first ++ "|" ++ display second)
    else none)
  let names := missing.map (displayArgument command) ++ sources
  if !names.isEmpty then throw (.missing names)
  let args := state.args.reverse
  let args := if command == .memberCapture && !state.seen "--lines" then
    args ++ [("--lines", .integer 20)] else args
  return ⟨command, args, state.db.select⟩

private def helpPath : List String → List String → Except Diagnostic Invocation
  | path, [] => .error (.help path true)
  | path, token :: tail =>
      let next := path ++ [token]
      if subcommandAt next then helpPath next tail else .error (.unknownCommand token)

private def scan : Nat → State → List String → Except Diagnostic Invocation
  | 0, state, _ => finish state
  | _ + 1, state, [] => finish state
  | fuel + 1, state, token :: tail => do
      if !state.separated then
        if token == "--help" || token == "-h" then throw (.help state.path true)
        if state.path.isEmpty && (token == "--version" || token == "-V") then throw .version
        if token == "--" then
          if (commandAt state.path).isSome then
            return ← scan fuel { state with separated := true } tail
          else
            throw (.unexpected token)
        if looksLikeOption token then
          let (state, rest) ← consumeOption state token tail
          return ← scan fuel state rest
      if let some command := commandAt state.path then
        let state ← consumePositional state token command
        scan fuel state tail
      else if token == "help" then
        helpPath state.path tail
      else
        let path := state.path ++ [token]
        if !subcommandAt path then throw (.unknownCommand token)
        if tail.isEmpty && (commandAt path).isNone then throw (.help path false)
        scan fuel { state with path } tail

def parse (args : List String) : Except Diagnostic Invocation :=
  if args.isEmpty then .error (.help [] false) else scan (args.length + 1) {} args

attribute [spec_entry] parse Diagnostic.headline blank

end Cli
