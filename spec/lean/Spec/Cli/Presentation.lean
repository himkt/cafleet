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

private def optionSummary (argument : Argument) : String :=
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
  s!"  {argument.name}  {description}{choices}"

private def visibleChildren (path : List String) : List String :=
  (Command.all.filterMap fun cmd =>
    let p := cmd.path
    if cmd == .memberRun || p.take path.length != path then none else p[path.length]?).eraseDups

private def launchExample : String :=
  "Example\n  cafleet launch -- codex resume\n  cafleet launch -- codex --no-daemon --model MODEL\n\nDirector delivery can insert a message into a verified chat draft. Automatic Enter submits the whole editor."

private def usageLine (path : List String) (selected : Option Command) : String :=
  let commandLine := String.intercalate " " ("cafleet" :: path)
  match selected with
  | some .launch => "cafleet launch [--database-url URL] -- COMMAND [ARG...]"
  | some .memberExec => "cafleet member exec [OPTIONS] <MEMBER_ID> <COMMAND|--file <PATH>>"
  | some cmd =>
    let positions := cmd.syntax.positions.map (fun (p : Positional) => p.argument.name)
    String.intercalate " " ([commandLine, "[OPTIONS]"] ++ positions)
  | none => s!"{commandLine} [OPTIONS] <COMMAND>"

def help (path : List String) : String := Id.run do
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
  let opts := (⟨"--database-url", .text, false⟩ :: options).map optionSummary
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
      first.startsWith "-" && (first == name || tail.contains name) && !tail.isEmpty
    else first == name && !tail.isEmpty
  | [] => false

private def optionsBlock (lines : List String) (name : String) : String :=
  match lines.dropWhile (fun line => !describes name line) with
  | [] => ""
  | first :: rest => String.intercalate " "
      (Backend.words (String.intercalate "\n" (first :: rest.takeWhile (fun line => !optionLine line))))

def validHelpRendering (path : List String) (rendered : String) : Bool :=
  let selected := Command.all.find? (fun cmd => cmd.path == path)
  let plain := Formatting.stripAnsi rendered
  let lines := plain.splitOn "\n"
  let described (name : String) := lines.any (describes name)
  let requiredOptions := (selected.map (fun cmd => cmd.syntax.options)).getD []
  let allowedOptions := ["--database-url", "--help"] ++
    (if path.isEmpty then ["--version"] else []) ++ requiredOptions.map (·.name)
  let documented := (lines.filter optionLine).filterMap fun line =>
    (Backend.words line).find? (·.startsWith "--")
  let validOption (argument : Argument) :=
    let block := optionsBlock lines argument.name
    !block.isEmpty &&
      (match argument.kind with
       | .choices choices => includes block ("[possible values: " ++ String.intercalate ", " choices ++ "]")
       | _ => true) &&
      (argument.name != "--permission-mode" || includes block permissionHelp)
  let requiredUsage :=
    if selected == some .launch || selected == some .memberExec then usageLine path selected
    else String.intercalate " " ("cafleet" :: path)
  rendered.endsWith "\n" &&
    lines.any (fun line => (Backend.trim line).toLower.startsWith "usage:" && includes line requiredUsage) &&
    (visibleChildren path).all described &&
    documented.all allowedOptions.contains &&
    described "--help" && described "--database-url" &&
    (!path.isEmpty || (described "--version" && !includes plain "__member-run")) &&
    requiredOptions.all validOption &&
    (selected != some .launch || includes plain launchExample)

private def names (diagnostic : Diagnostic) : List String :=
  let name (label : String) :=
    if label.startsWith "--" then (Backend.words label).headD label else label
  match diagnostic with
  | .help .. | .version => []
  | .unknownCommand token | .unexpected token => [token]
  | .missingCommand path => [String.intercalate " " ("cafleet" :: path)]
  | .missingValue argument => [name argument]
  | .invalidValue argument value choices => name argument :: value :: choices
  | .missing arguments => arguments.flatMap fun argument =>
    if argument.contains '|' then
      (argument.splitOn "|").map fun part =>
        if part.startsWith "--" then name part
        else String.ofList (part.toList.filter (fun c => c != '<' && c != '>'))
    else [argument]
  | .conflict first second => [name first, name second]

def Diagnostic.acceptsRendering (diagnostic : Diagnostic) (rendered : String) : Bool :=
  let headline := (rendered.splitOn "\n").headD ""
  rendered.endsWith "\n" && headline.startsWith "error: " &&
    (names diagnostic).all (fun field => field.isEmpty || includes headline field)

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
