import Spec.Cli.Parse
import Spec.Formatting

namespace Cli

def Command.summary : Command → String
  | .launch => "Run a command in an interactive PTY inside tmux or herdr."
  | .memberRun => "Run an allocated member."
  | .setup => "Initialize the version's database and install embedded coding-agent skills/presets."
  | .doctor => "Report independent environment, database and backend checks."
  | .fleetCreate => "Register the calling Director atomically."
  | .fleetList => "List non-deleted fleets."
  | .fleetShow => "Show one fleet."
  | .fleetDelete => "End a fleet's ordinary members, then deregister the fleet."
  | .memberCreate => "Register and spawn an independent agent."
  | .memberDelete => "Tear down a member's pane and deregister it."
  | .memberShow => "Show one member's detail."
  | .memberList => "List every active registry entry of the fleet."
  | .memberPrompt => "Submit a prompt through the member's runner."
  | .memberExec => "Submit a native shell command through the member's runner."
  | .memberPress => "Send an ordered vector of explicit native keys."
  | .memberCapture => "Read the tail of a member's pane."
  | .messageSend => "Queue a message for automatic delivery to one recipient."
  | .messageShow => "Read the original message body and PTY write state."
  | .eventShow => "Read a durable runtime event and its current state."
  | .inputShow => "Read a durable programmatic-input receipt."
  | .inputReconcile => "Record an evidence-based input disposition."
  | .permissionInspect => "Read the current native permission request and answer capability."
  | .permissionRespond => "Answer the inspected native permission request or question."

private def groupSummary (name : String) : String :=
  match name with
  | "fleet" => "Fleet lifecycle."
  | "member" => "Member lifecycle and pane interaction."
  | "message" => "Durable point-to-point messages."
  | "event" => "Read a durable runtime event and current state."
  | "input" => "Read or settle a durable input receipt."
  | "permission" => "Inspect or answer the current native permission request."
  | _ => ""

private def permissionHelp : String :=
  let clauses := Backend.registry.map fun agent =>
    s!"{agent.token}: {String.intercalate ", " ((Backend.choices agent).map Prod.fst)} (default {Backend.defaultMode agent})"
  "Launch-only native permission policy for the resolved backend — " ++ String.intercalate "; " clauses

private def optionMetavar (selected : Option Command) (name : String) : String :=
  match name with
  | "--database-url" => "<URL>"
  | "--descriptor" => "<ABSOLUTE_PATH>"
  | "--file" => "<PATH>"
  | "--fleet-id" => "<INT>"
  | "--permission-mode" => "<MODE>"
  | "--from-member-id" =>
    if selected == some .messageSend then "<FROM_MEMBER_ID>" else "<DIRECTOR_MEMBER_ID>"
  | "--coding-agent" =>
    if selected == some .setup then "<AGENT>..." else "<CODING_AGENT>"
  | name => "<" ++ (name.drop 2).toString.toUpper.replace "-" "_" ++ ">"

private def optionSpelling (selected : Option Command) (argument : Argument) : String :=
  if argument.kind == .flag then argument.name else argument.name ++ " " ++ optionMetavar selected argument.name

private def positionalSpelling (position : Positional) : String :=
  let name := position.argument.name
  let label := if position.argument.required then name else "[" ++ ((name.drop 1).dropEnd 1).toString ++ "]"
  if position.limit == 1 then label else label ++ "..."

private def optionSummary (selected : Option Command) (argument : Argument) : String :=
  let description := match argument.name with
    | "--database-url" => "Select the SQLite database."
    | "--json" => "Output in JSON format."
    | "--coding-agent" => "Select the coding-agent backend."
    | "--descriptor" => "Read the runner's allocation descriptor."
    | "--file" => "Read the body from a UTF-8 file or stdin (-)."
    | "--fleet-id" => "Select the member's fleet."
    | "--from-member-id" => "Identify the sending member."
    | "--to-member-id" => "Identify the recipient member."
    | "--name" => "Set the display name."
    | "--description" => "Set the member's purpose."
    | "--model" => "Set the native model."
    | "--effort" => "Set the native reasoning effort."
    | "--permission-mode" => permissionHelp
    | "--lines" => "Set the number of trailing lines (default 20)."
    | "--ansi" => "Preserve ANSI escapes."
    | "--disposition" => "Select the observed input disposition."
    | "--evidence-ref" => "Reference the recorded evidence."
    | "--event-id" => "Identify the durable event."
    | "--expected-run-id" => "Identify the inspected run."
    | "--expected-owner-epoch" => "Identify the inspected owner epoch."
    | "--request-token" => "Supply the inspection's request token."
    | "--decision" => "Select a permission decision."
    | "--choice" => "Select a tested answer choice."
    | _ => ""
  let choices := match argument.kind with
    | .choices choices => " [possible values: " ++ String.intercalate ", " choices ++ "]"
    | _ => ""
  let spelling := optionSpelling selected argument
  s!"  {spelling}  {description}{choices}"

private def visibleChildren (path : List String) : List String :=
  (Command.all.filterMap fun cmd =>
    let p := cmd.path
    if cmd == .memberRun || p.take path.length != path then none else p[path.length]?).eraseDups

private def launchExample : String :=
  "Example\n  cafleet launch -- codex resume\n  cafleet launch -- codex --no-daemon --model MODEL\n\nDirector delivery can insert a message into a verified chat draft. Automatic Enter submits the whole editor."

private def generatedHelpSummary : String :=
  "Print this message or the help of the given subcommand(s)"

private def usageLine (path : List String) (selected : Option Command) : String :=
  let commandLine := String.intercalate " " ("cafleet" :: path)
  match selected with
  | some .launch => "cafleet launch [--database-url URL] -- COMMAND [ARG...]"
  | some .memberExec => "cafleet member exec [OPTIONS] <MEMBER_ID> <COMMAND|--file <PATH>>"
  | some cmd =>
    let required := cmd.syntax.options.filterMap fun argument =>
      if argument.required then some (optionSpelling selected argument) else none
    let positions := cmd.syntax.positions.filterMap fun position =>
      if position.argument.required then some (positionalSpelling position) else none
    let choice (name : String) :=
      if name.startsWith "--" then name ++ " " ++ optionMetavar selected name
      else ((name.drop 1).dropEnd 1).toString
    let alternative := cmd.syntax.exclusive.map fun (first, second) => s!"<{choice first}|{choice second}>"
    String.intercalate " " ([commandLine, "[OPTIONS]"] ++ required ++ alternative ++ positions)
  | none => s!"{commandLine} [OPTIONS] <COMMAND>"

def help (path : List String) : String := Id.run do
  if path.getLast? == some "help" then
    return s!"{generatedHelpSummary}\n\nUsage: {String.intercalate " " ("cafleet" :: path)} [COMMAND]...\n\nArguments:\n  [COMMAND]...  Print help for the subcommand(s)\n"
  let selected := Command.all.find? (fun cmd => cmd.path == path)
  let summary := selected.map Command.summary |>.getD
    (if path.isEmpty then "CAFleet — CLI for the message broker and member registry."
     else groupSummary (path.getLastD ""))
  let options := (selected.map (fun cmd => cmd.syntax.options)).getD []
  let usage := usageLine path selected
  let mut result := s!"{summary}\n\nUsage: {usage}\n"
  if selected.isNone then
    let rows := (visibleChildren path).map fun name =>
      let about := (Command.all.find? (fun cmd => cmd.path == path ++ [name])).map Command.summary
      s!"  {name}  {about.getD (groupSummary name)}"
    result := result ++ "\nCommands:\n" ++ String.intercalate "\n" rows ++ "\n"
  if let some cmd := selected then
    unless cmd.syntax.positions.isEmpty do
      let rows := if cmd == .launch then ["  <COMMAND>..."] else
        cmd.syntax.positions.map fun position => "  " ++ positionalSpelling position
      result := result ++ "\nArguments:\n" ++ String.intercalate "\n" rows ++ "\n"
  let opts := (⟨"--database-url", .text, false⟩ :: options).map (optionSummary selected)
  let opts := opts ++ ["  -h, --help  Print help."]
  let opts := if path.isEmpty then opts ++ ["  -V, --version  Print version."] else opts
  result := result ++ "\nOptions:\n" ++ String.intercalate "\n" opts ++ "\n"
  if selected == some .launch then
    result := result ++ "\n" ++ launchExample ++ "\n"
  return result

private def includes (haystack needle : String) : Bool :=
  1 < (haystack.splitOn needle).length

private def optionLine (line : String) : Bool :=
  ((Backend.words line).headD "").startsWith "-"

private def describes (name : String) (line : String) : Bool :=
  match Backend.words line with
  | first :: tail =>
    if name.startsWith "--" then
      first == name || (first.endsWith "," && tail.head? == some name)
    else first == name && !tail.isEmpty
  | [] => false

private def optionsBlock (lines : List String) (name : String) : String :=
  match lines.dropWhile (fun line => !describes name line) with
  | [] => ""
  | first :: rest => String.intercalate " "
      (Backend.words (String.intercalate "\n" (first :: rest.takeWhile (fun line => !optionLine line))))

private def sectionLines (heading : String) (lines : List String) : List String :=
  ((lines.dropWhile (fun line => Backend.trim line != heading)).drop 1).takeWhile fun line =>
    line.isEmpty || line.startsWith " "

private def hasOptionValue (name : String) (expected : Option String) (lines : List String) : Bool :=
  match lines.filter (describes name) with
  | [line] =>
    let value := ((Backend.words line).dropWhile (· != name)).drop 1 |>.head?
    value.filter (·.startsWith "<") == expected
  | _ => false

private def childRows (lines : List String) : List String :=
  lines.filterMap fun line =>
    if line.startsWith "  " && !line.startsWith "   " then (Backend.words line).head?
    else none

private def argumentRows (lines : List String) : List String :=
  (sectionLines "Arguments:" lines).filterMap fun line =>
    (Backend.words line).head?.filter fun name => name.startsWith "<" || name.startsWith "["

private def matchesUsage (lines : List String) (expected : String) : Bool :=
  let startsUsage (line : String) := (Backend.words line).head? == some "Usage:"
  match lines.dropWhile (!startsUsage ·) with
  | usage :: rest =>
    let continuation := rest.takeWhile fun line => line.startsWith " " && !((Backend.words line).isEmpty)
    !(rest.any startsUsage) &&
      (usage :: continuation).flatMap Backend.words == ("Usage:" :: Backend.words expected)
  | [] => false

def validHelpRendering (path : List String) (rendered : String) : Bool :=
  let selected := Command.all.find? (fun cmd => cmd.path == path)
  let plain := Formatting.stripAnsi rendered
  let lines := plain.splitOn "\n"
  if path.getLast? == some "help" then
    rendered.endsWith "\n" && lines.any (fun line => Backend.trim line == generatedHelpSummary) &&
      matchesUsage lines (String.intercalate " " ("cafleet" :: path ++ ["[COMMAND]..."])) &&
      argumentRows lines == ["[COMMAND]..."]
  else
  let options := sectionLines "Options:" lines
  let arguments := match selected with
    | some .launch => ["<COMMAND>..."]
    | some cmd => cmd.syntax.positions.map positionalSpelling
    | none => []
  let children := childRows (sectionLines "Commands:" lines)
  let requiredOptions := (selected.map (fun cmd => cmd.syntax.options)).getD []
  let allowedOptions := ["--database-url", "--help"] ++
    (if path.isEmpty then ["--version"] else []) ++ requiredOptions.map (·.name)
  let documented := (options.filter optionLine).filterMap fun line =>
    (Backend.words line).find? (·.startsWith "--")
  let validOption (argument : Argument) :=
    let block := optionsBlock options argument.name
    !block.isEmpty &&
      hasOptionValue argument.name
        (if argument.kind == .flag then none else some (optionMetavar selected argument.name)) options &&
      (match argument.kind with
       | .choices choices => includes block ("[possible values: " ++ String.intercalate ", " choices ++ "]")
       | _ => true) &&
      (argument.name != "--permission-mode" || includes block permissionHelp)
  rendered.endsWith "\n" &&
    matchesUsage lines (usageLine path selected) &&
    (visibleChildren path).all children.contains &&
    children.all (fun child => (visibleChildren path).contains child || (selected.isNone && child == "help")) &&
    documented.all allowedOptions.contains &&
    hasOptionValue "--help" none options &&
    hasOptionValue "--database-url" (some (optionMetavar selected "--database-url")) options &&
    (!path.isEmpty || (hasOptionValue "--version" none options && !includes plain "__member-run")) &&
    requiredOptions.all validOption &&
    argumentRows lines == arguments &&
    (selected != some .launch || includes plain launchExample)

def Diagnostic.acceptsRendering (diagnostic : Diagnostic) (rendered : String) : Bool :=
  let lines := (Formatting.stripAnsi rendered).splitOn "\n"
  let headline := (lines.headD "").trimAscii.toString
  rendered.endsWith "\n" &&
    match diagnostic with
    | .invalidUtf8 => headline == "error: invalid UTF-8 in command-line argument" ||
        headline == "error: invalid UTF-8 was detected in one or more arguments"
    | .unexpectedValue name value =>
      headline == s!"error: unexpected value '{value}' for '{name}' found; no more were expected"
    | .unknownCommand token => headline.startsWith s!"error: unrecognized subcommand '{token}'"
    | .unexpected token => headline == s!"error: unexpected argument '{token}' found"
    | .missingValue name => headline.startsWith s!"error: a value is required for '{name}'"
    | .invalidValue name value choices =>
      headline.startsWith s!"error: invalid value '{value}' for '{name}'" &&
        (choices.isEmpty || includes (String.intercalate " " (Backend.words (String.intercalate " " lines)))
          ("[possible values: " ++ String.intercalate ", " choices ++ "]") ||
          includes headline ("(possible values: " ++ String.intercalate ", " choices ++ ")"))
    | .conflict first second =>
      let conflicts (a b : String) := headline.startsWith s!"error: the argument '{a}' cannot be used with" &&
        (includes headline s!"'{b}'" || headline.endsWith (": " ++ b))
      conflicts first second || conflicts second first ||
        (first == second && headline == s!"error: the argument '{first}' cannot be used multiple times")
    | .missing arguments =>
      let header := "error: the following required arguments were not provided:"
      if headline == header then
        let fields := (lines.drop 1).takeWhile fun line =>
          line.startsWith " " && !(Backend.trim line).isEmpty
        fields.map Backend.trim == arguments
      else
        diagnostic.headline.any fun expected => headline == "error: " ++ expected
    | .missingCommand path =>
      let command := String.intercalate " " ("cafleet" :: path)
      headline.startsWith s!"error: '{command}' requires a subcommand"
    | .help .. | .version => false

def Diagnostic.validUsage (diagnostic : Diagnostic) (path : List String) (rendered : String) : Bool :=
  if diagnostic.headline.any (fun text => rendered == Formatting.parseError text) then true
  else
    let lines := (Formatting.stripAnsi rendered).splitOn "\n"
    let commandPrefix := ["Usage:", "cafleet"] ++ path
    let check (line : String) :=
      let words := Backend.words line
      words.take commandPrefix.length == commandPrefix &&
        ((words.drop commandPrefix.length).head?.all fun word =>
          word.startsWith "[" || word.startsWith "<" || word.startsWith "-") &&
        (match diagnostic with
         | .missing arguments => arguments.all fun name => includes line name
         | _ => true)
    if lines.any (fun line => (Backend.words line).head? == some "Usage:") then
      lines.any check
    else
      match diagnostic with
      | .invalidValue .. | .missingValue .. => true
      | _ => false

structure Context where
  runId : Option Int := none
  interactionId : Option Int := none
  inputId : Option Int := none
  operationKey : Option String := none

def Context.line (context : Context) : String :=
  let fields := [
    context.runId.map (fun n => s!"run_id={n}"),
    context.interactionId.map (fun n => s!"interaction_id={n}"),
    context.inputId.map (fun n => s!"input_id={n}"),
    context.operationKey.map (fun value => "operation_key=" ++ Wire.quote value)]
  let line := String.intercalate " " fields.reduceOption
  if line.isEmpty then "" else line.push '\n'

attribute [spec_entry] help Context.line

end Cli

attribute [guide_entry] Cli.help Cli.Context.line
