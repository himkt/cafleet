import Spec.Backend

namespace Cli

inductive Level where
  | root | group | leaf
  deriving DecidableEq, Repr

structure DatabaseOptions where
  root : Option String := none
  group : Option String := none
  leaf : Option String := none
  deriving DecidableEq, Repr

def DatabaseOptions.atLevel (options : DatabaseOptions) : Level → Option String
  | .root => options.root
  | .group => options.group
  | .leaf => options.leaf

def DatabaseOptions.select (options : DatabaseOptions) : Option String :=
  options.leaf.or (options.group.or options.root)

def DatabaseOptions.add (options : DatabaseOptions) (level : Level) (url : String) :
    Option DatabaseOptions :=
  if (options.atLevel level).isSome then none else
    some (match level with
      | .root => { options with root := some url }
      | .group => { options with group := some url }
      | .leaf => { options with leaf := some url })

theorem database_leaf_precedence (root group : Option String) (leaf : String) :
    DatabaseOptions.select ⟨root, group, some leaf⟩ = some leaf := rfl

theorem database_group_precedence (root : Option String) (group : String) :
    DatabaseOptions.select ⟨root, some group, none⟩ = some group := rfl

theorem database_root_precedence (root : Option String) :
    DatabaseOptions.select ⟨root, none, none⟩ = root := rfl

theorem database_duplicate_rejected (options : DatabaseOptions) (level : Level)
    (first second : String) (updated : DatabaseOptions)
    (accepted : options.add level first = some updated) :
    updated.add level second = none := by
  cases options with
  | mk root group leaf =>
    cases level <;> cases root <;> cases group <;> cases leaf <;>
      simp [DatabaseOptions.add, DatabaseOptions.atLevel] at accepted <;>
      cases accepted <;> rfl

inductive Command where
  | launch | memberRun | setup | doctor
  | fleetCreate | fleetList | fleetShow | fleetDelete
  | memberCreate | memberDelete | memberShow | memberList | memberPrompt | memberExec
  | memberPress | memberCapture
  | messageSend | messageShow | eventShow | inputShow | inputReconcile
  | permissionInspect | permissionRespond
  deriving DecidableEq, Repr

def Command.path : Command → List String
  | .launch => ["launch"]
  | .memberRun => ["__member-run"]
  | .setup => ["setup"]
  | .doctor => ["doctor"]
  | .fleetCreate => ["fleet", "create"]
  | .fleetList => ["fleet", "list"]
  | .fleetShow => ["fleet", "show"]
  | .fleetDelete => ["fleet", "delete"]
  | .memberCreate => ["member", "create"]
  | .memberDelete => ["member", "delete"]
  | .memberShow => ["member", "show"]
  | .memberList => ["member", "list"]
  | .memberPrompt => ["member", "prompt"]
  | .memberExec => ["member", "exec"]
  | .memberPress => ["member", "press"]
  | .memberCapture => ["member", "capture"]
  | .messageSend => ["message", "send"]
  | .messageShow => ["message", "show"]
  | .eventShow => ["event", "show"]
  | .inputShow => ["input", "show"]
  | .inputReconcile => ["input", "reconcile"]
  | .permissionInspect => ["permission", "inspect"]
  | .permissionRespond => ["permission", "respond"]

def Command.all : List Command :=
  [.launch, .memberRun, .setup, .doctor, .fleetCreate, .fleetList, .fleetShow, .fleetDelete,
   .memberCreate, .memberDelete, .memberShow, .memberList, .memberPrompt, .memberExec,
   .memberPress, .memberCapture, .messageSend, .messageShow, .eventShow, .inputShow,
   .inputReconcile, .permissionInspect, .permissionRespond]

theorem Command.all_exhaustive (command : Command) : command ∈ all := by
  cases command <;> decide

theorem Command.all_nodup : all.Nodup := by decide

theorem Command.path_injective {left right : Command} (same : left.path = right.path) :
    left = right := by
  cases left <;> cases right <;> simp_all [path]

inductive ArgumentKind where
  | flag | text | integer | positive | nonblank | choiceId | requestToken
  | choices (values : List String)
  deriving DecidableEq, Repr

structure Argument where
  name : String
  kind : ArgumentKind := .text
  required : Bool := false
  deriving DecidableEq, Repr

structure Positional where
  argument : Argument
  limit : Nat := 1
  afterSeparator : Bool := false
  deriving DecidableEq, Repr

structure Syntax where
  options : List Argument := []
  positions : List Positional := []
  exclusive : List (String × String) := []
  repeated : Option String := none
  deriving DecidableEq, Repr

private def required (name : String) (kind : ArgumentKind := .text) : Argument :=
  ⟨name, kind, true⟩

private def pos (name : String) (kind : ArgumentKind := .integer) : Positional :=
  ⟨required ("<" ++ name ++ ">") kind, 1, false⟩

private def body (name : String) : Positional :=
  ⟨⟨"<" ++ name ++ ">", .text, false⟩, 1, false⟩

private def json : Argument := ⟨"--json", .flag, false⟩
private def fileArg : Argument := ⟨"--file", .text, false⟩
private def director : Argument := required "--from-member-id" .positive
private def eventId : Argument := required "--event-id" .positive

private def agents : ArgumentKind := .choices (Backend.registry.map Backend.Agent.token)

def Command.syntax : Command → Syntax
  | .launch => { positions := [⟨required "<COMMAND>", 1, true⟩,
                               ⟨⟨"<ARG>", .text, false⟩, 0, true⟩] }
  | .memberRun => { options := [required "--descriptor"] }
  | .setup => { options := [⟨"--coding-agent", agents, false⟩], repeated := some "--coding-agent" }
  | .doctor | .fleetList => { options := [json] }
  | .fleetCreate => { options := [required "--name", required "--coding-agent" agents, json] }
  | .fleetShow | .fleetDelete | .memberList => { options := [json], positions := [pos "FLEET_ID"] }
  | .memberCreate =>
      { options := [required "--fleet-id" .integer, required "--name", required "--description",
                    ⟨"--coding-agent", agents, false⟩, ⟨"--model", .text, false⟩,
                    ⟨"--effort", .text, false⟩, ⟨"--permission-mode", .text, false⟩, fileArg, json]
        positions := [body "PROMPT"], exclusive := [("<PROMPT>", "--file")] }
  | .memberDelete | .memberShow => { options := [json], positions := [pos "MEMBER_ID"] }
  | .memberPrompt => { options := [director, json], positions := [pos "MEMBER_ID", pos "TEXT" .text] }
  | .memberExec =>
      { options := [director, fileArg, json], positions := [pos "MEMBER_ID", body "COMMAND"]
        exclusive := [("<COMMAND>", "--file")] }
  | .memberPress =>
      { options := [director, json]
        positions := [pos "MEMBER_ID" .positive, ⟨required "<KEY>", 64, false⟩] }
  | .memberCapture =>
      { options := [⟨"--lines", .integer, false⟩, ⟨"--ansi", .flag, false⟩, json]
        positions := [pos "MEMBER_ID"] }
  | .messageSend =>
      { options := [required "--from-member-id" .integer, required "--to-member-id" .integer,
                    fileArg, json]
        positions := [body "TEXT"], exclusive := [("<TEXT>", "--file")] }
  | .messageShow => { options := [json], positions := [pos "MESSAGE_ID"] }
  | .eventShow => { options := [json], positions := [pos "EVENT_ID" .positive] }
  | .inputShow => { options := [json], positions := [pos "INPUT_ID" .positive] }
  | .inputReconcile =>
      { options := [director, required "--disposition"
          (.choices ["submitted", "not-submitted", "abandoned-uncertain"]),
          required "--evidence-ref" .nonblank, json]
        positions := [pos "INPUT_ID" .positive] }
  | .permissionInspect =>
      { options := [eventId, director, json], positions := [pos "INTERACTION_ID" .positive] }
  | .permissionRespond =>
      { options := [eventId, director, required "--expected-run-id" .positive,
                    required "--expected-owner-epoch" .positive, required "--request-token" .requestToken,
                    ⟨"--decision", .choices ["allow", "deny"], false⟩,
                    ⟨"--choice", .choiceId, false⟩, json]
        positions := [pos "INTERACTION_ID" .positive], exclusive := [("--decision", "--choice")] }

def optionMetavar (command : Option Command) (name : String) : String :=
  match name with
  | "--database-url" => "<URL>"
  | "--descriptor" => "<ABSOLUTE_PATH>"
  | "--file" => "<PATH>"
  | "--fleet-id" => "<INT>"
  | "--permission-mode" => "<MODE>"
  | "--from-member-id" => if command == some .messageSend then "<FROM_MEMBER_ID>" else "<DIRECTOR_MEMBER_ID>"
  | "--coding-agent" => if command == some .setup then "<AGENT>" else "<CODING_AGENT>"
  | name => "<" ++ (name.drop 2).toString.toUpper.replace "-" "_" ++ ">"

def optionValueSpelling (command : Option Command) (argument : Argument) : String :=
  optionMetavar command argument.name ++
    (if command.any (·.syntax.repeated == some argument.name) then "..." else "")

def optionSpelling (command : Option Command) (argument : Argument) : String :=
  if argument.kind == .flag then argument.name else argument.name ++ " " ++ optionValueSpelling command argument

def positionalSpelling (position : Positional) : String :=
  let name := position.argument.name
  let label := if position.argument.required then name else "[" ++ ((name.drop 1).dropEnd 1).toString ++ "]"
  if position.limit == 1 && !position.afterSeparator then label else label ++ "..."

def alternativeSpelling (command : Command) (pair : String × String) : String :=
  let part (name : String) := if name.startsWith "--" then name ++ " " ++ optionMetavar (some command) name
    else ((name.drop 1).dropEnd 1).toString
  s!"<{part pair.1}|{part pair.2}>"

attribute [spec_entry] DatabaseOptions.select DatabaseOptions.add
  database_leaf_precedence database_group_precedence database_root_precedence
  database_duplicate_rejected Command.syntax Command.path

end Cli

attribute [guide_entry] Cli.Command.path Cli.Command.syntax Cli.DatabaseOptions.select
  Cli.DatabaseOptions.add Cli.database_leaf_precedence Cli.database_group_precedence
  Cli.database_root_precedence Cli.database_duplicate_rejected
