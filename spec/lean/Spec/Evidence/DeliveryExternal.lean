import Spec.Evidence.Delivery
import Spec.Screens.Raw
import Spec.DirectorStatus

namespace Evidence.DeliveryExternal

open Lean (Json)
open Screens (allowed atField closed nullable)

abbrev Coverage := DeliveryComparison × List ComparedObservation

private def array (decode : Json → Except String α) (value : Json) : Except String (List α) := do
  (← value.getArr?).toList.mapM decode

private def nibble (c : Char) : Option Nat :=
  if '0' ≤ c && c ≤ '9' then some (c.toNat - '0'.toNat)
  else if 'a' ≤ c && c ≤ 'f' then some (c.toNat - 'a'.toNat + 10)
  else none

def bytes (value : Json) : Except String (List UInt8) := do
  let text ← value.getStr?
  let mut remaining := text.toList
  let mut decoded := #[]
  for _ in [:text.length / 2] do
    let high :: low :: rest := remaining | throw "incomplete hexadecimal byte"
    let some upper := nibble high | throw "expected lowercase hexadecimal"
    let some lower := nibble low | throw "expected lowercase hexadecimal"
    decoded := decoded.push (UInt8.ofNat (upper * 16 + lower))
    remaining := rest
  unless remaining.isEmpty do throw "incomplete hexadecimal byte"
  return decoded.toList

private def digest (value : Json) : Except String String := do
  let text ← value.getStr?
  unless text.length == 64 && text.toList.all (fun ch => (nibble ch).isSome) do
    throw "expected a lowercase SHA-256 digest"
  return text

private def platform (value : Json) : Except String String := do
  closed value ["os", "arch"]
  let os ← atField value "os" (allowed ["darwin"])
  let arch ← atField value "arch" (allowed ["arm64", "x86_64"])
  return s!"{os}/{arch}"

private def version (value : Json) : Except String String := do
  let text ← value.getStr?
  unless Screens.canonicalVersion text do throw "expected a canonical release version"
  return text

private def binary (value : Json) : Except String (String × String) := do
  closed value ["version", "sha256"]
  return (← atField value "version" version, ← atField value "sha256" digest)

private def priorBinary (target : String) (value : Json) : Except String (String × String) := do
  closed value ["tag", "target", "archive_sha256", "version", "sha256"]
  let earlier ← atField value "version" version
  let tag ← atField value "tag" Json.getStr?
  let actualTarget ← atField value "target" Json.getStr?
  unless (tag == earlier || tag == s!"v{earlier}") && actualTarget == target do
    throw "prior release tag or target differs from the selected binary"
  let _ ← atField value "archive_sha256" digest
  return (earlier, ← atField value "sha256" digest)

private structure Database where
  applicationId : Nat
  version : String
  schemaDigest : String
  rowsDigest : String
  deriving DecidableEq

private def database (value : Json) : Except String Database := do
  closed value ["application_id", "version", "schema_sha256", "rows_sha256"]
  let applicationId ← atField value "application_id" Json.getNat?
  unless applicationId == 1128351299 do throw "database application identity differs"
  return ⟨applicationId, ← atField value "version" version,
    ← atField value "schema_sha256" digest, ← atField value "rows_sha256" digest⟩

private def word (value : Json) : Except String UInt64 := do
  return (← Screens.within 0 18446744073709551615 value).toUInt64

private def process (value : Json) (pid started : String) :
    Except String Lifecycle.ProcessIdentity := do
  return ⟨← atField value pid Json.getNat?, ← atField value started Screens.nonblank⟩

def decodeDirectorIdentity (value : Json) : Except String DirectorStatus.Identity := do
  closed value ["database_identity", "session_id", "runner_pid", "runner_start_identity",
    "native_pid", "native_start_identity", "fleet_id", "director_id"]
  let db ← value.getObjVal? "database_identity"
  closed db ["canonical_path", "instance_id", "device", "inode"]
  let binding : Lifecycle.DatabaseIdentity :=
    ⟨← atField db "canonical_path" Json.getStr?, ← atField db "instance_id" Screens.nonblank,
      ⟨← atField db "device" word, ← atField db "inode" word⟩⟩
  let result : DirectorStatus.Identity :=
    ⟨binding, ← atField value "session_id" Screens.nonblank,
      ← process value "runner_pid" "runner_start_identity",
      ← process value "native_pid" "native_start_identity",
      ← atField value "fleet_id" Json.getInt?, ← atField value "director_id" Json.getInt?⟩
  unless result.runner.pid > 0 && result.native.pid > 0 && result.fleet > 0 && result.director > 0 do
    throw "invalid process, fleet or Director identity in status probe"
  return result

private def probe (value : Json) : Except String (DirectorStatus.Identity × DirectorStatus.Delivery) := do
  closed value ["request_hex", "reply_hex"]
  let request ← atField value "request_hex" bytes
  let reply ← atField value "reply_hex" bytes
  let .complete envelope ← DirectorStatus.decodeFrame ⟨request.toArray⟩ |
    throw "incomplete live Director request frame"
  let decoded ← Wire.parse (← Wire.canonical envelope)
  closed decoded ["op", "identity"]
  let _ ← atField decoded "op" (allowed ["message_delivery_status"])
  let binding ← atField decoded "identity" decodeDirectorIdentity
  let .complete response ← DirectorStatus.decodeFrame ⟨reply.toArray⟩ |
    throw "incomplete live Director reply frame"
  return (binding, ← DirectorStatus.decodeReply binding response)

private structure Reply where
  status : Nat
  stdout : String
  stderr : String

private def textBytes (value : Json) : Except String String := do
  Wire.decodeUtf8 ⟨(← bytes value).toArray⟩

private def reply (value : Json) : Except String Reply := do
  closed value ["status", "stdout_hex", "stderr_hex"]
  return ⟨← atField value "status" Json.getNat?, ← atField value "stdout_hex" textBytes,
    ← atField value "stderr_hex" textBytes⟩

private structure Phase where
  kind : String
  ordinal : Nat
  autocommit : Bool
  sqliteCode : Nat
  rows : Nat
  deriving DecidableEq

private def phase (value : Json) : Except String Phase := do
  closed value ["kind", "ordinal", "autocommit", "sqlite_code", "rows"]
  return ⟨← atField value "kind" Json.getStr?, ← atField value "ordinal" Json.getNat?,
    ← atField value "autocommit" Json.getBool?, ← atField value "sqlite_code" Json.getNat?,
    ← atField value "rows" Json.getNat?⟩

private def expectedContention : List Phase := [
  ⟨"reader_locked", 0, false, 0, 0⟩, ⟨"writer_begin", 1, false, 0, 0⟩,
  ⟨"writer_update", 2, false, 0, 1⟩, ⟨"commit_busy", 3, false, 5, 0⟩,
  ⟨"rollback", 4, true, 0, 0⟩, ⟨"reader_unlocked", 5, true, 0, 0⟩,
  ⟨"retry_begin", 6, false, 0, 0⟩, ⟨"retry_update", 7, false, 0, 1⟩,
  ⟨"committed", 8, true, 0, 0⟩]

private def doctor (output : Reply) : Except String (List Json) := do
  let checks ← array pure (← Wire.parse output.stdout)
  let failures ← checks.mapM fun check => do
    closed check ["name", "status", "detail"]
    return (← atField check "status" (allowed ["error", "warn", "info", "ok"])) == "error"
  let fails := failures.contains true
  unless output.status == (if fails then 1 else 0) &&
      output.stderr == (if fails then "Error: doctor found errors\n" else "") do
    throw "doctor exit status or diagnostic differs from its reported checks"
  return checks

private def checkRow (checks : List Json) (name status : String) : Except String String := do
  let [check] := checks.filter (fun row => (row.getObjVal? "name").toOption == some (.str name)) |
    throw s!"expected one doctor check {name}"
  unless (← atField check "status" Json.getStr?) == status do
    throw s!"unexpected status for doctor check {name}"
  atField check "detail" Json.getStr?

private def scenario (id : String) : Except String DiagnosticScenario :=
  match id with
  | "defaultMacOSContendedDatabase" => .ok .defaultMacOSContendedDatabase
  | "priorReleaseGuard" => .ok .priorReleaseGuard
  | "priorReleaseDoctor" => .ok .priorReleaseDoctor
  | "priorReleaseSetup" => .ok .priorReleaseSetup
  | "newReleaseAcceptsAccountingPending" => .ok (.newReleaseAccepts .accountingPending)
  | "newReleaseAcceptsFenced" => .ok (.newReleaseAccepts .fenced)
  | _ => .error s!"unknown external delivery comparison {repr id}"

private structure Checked where
  coverage : Coverage
  path : String
  before : Database

private def verify (expected record : Json) : Except String Checked := do
  closed record ["id", "platform", "candidate", "prior", "db_path", "argv", "reply", "before",
    "after", "probe", "phases"]
  let id ← atField record "id" Json.getStr?
  let comparison ← scenario id
  let host ← atField record "platform" platform
  let hostExpected ← atField expected "platform" platform
  let candidate ← atField record "candidate" binary
  let candidateExpected ← atField expected "candidate" binary
  unless host == hostExpected && candidate == candidateExpected do
    throw "external trace used a different host or candidate binary"
  let earlierEvidence ← record.getObjVal? "prior"
  let earlierExpected ← expected.getObjVal? "prior"
  let target := if host == "darwin/arm64" then "aarch64-apple-darwin" else "x86_64-apple-darwin"
  let earlier ← priorBinary target earlierExpected
  let some currentVersion := Backend.parseVersion candidate.1 | throw "invalid candidate version"
  let some earlierVersion := Backend.parseVersion earlier.1 | throw "invalid prior version"
  unless earlierVersion.precedence currentVersion == .lt && earlier.2 != candidate.2 do
    throw "the selected prior release must precede the candidate and use different bytes"
  let path ← atField record "db_path" Json.getStr?
  unless path.startsWith "/" do throw "database evidence requires its absolute resolved path"
  let argv ← atField record "argv" (array Json.getStr?)
  let original ← atField record "before" database
  let final ← atField record "after" database
  let output ← atField record "reply" reply
  let statusProbe ← atField record "probe" (nullable probe)
  let phases ← atField record "phases" (array phase)
  let selection := ["--database-url", s!"sqlite:///{path}"]
  let prior := [DiagnosticScenario.priorReleaseGuard, .priorReleaseDoctor, .priorReleaseSetup].contains comparison
  if prior then
    unless earlierEvidence == earlierExpected && original.version == earlier.1 && original == final &&
        statusProbe.isNone && phases.isEmpty do
      throw "prior-release identity, unchanged durable state or observation boundary differs"
    let message := s!"database format is incompatible at '{path}'; choose an empty database path and run 'cafleet setup'."
    if comparison == .priorReleaseDoctor then
      unless argv == selection ++ ["doctor", "--json"] && output.status == 1 do
        throw "prior-release doctor invocation or exit code differs"
      let detail ← checkRow (← doctor output) "database" "error"
      unless detail == message do throw "prior database diagnostic differs"
    else
      let command := if comparison == .priorReleaseGuard then ["fleet", "list", "--json"]
        else ["setup", "--coding-agent", "codex"]
      unless argv == selection ++ command && output.status == 1 &&
          output.stdout.isEmpty && output.stderr == s!"Error: {message}\n" do
        throw "prior-release guard or setup invocation, status or streams differ"
  else
    let native := comparison == .defaultMacOSContendedDatabase
    let selected := if native then [] else selection
    unless argv == selected ++ ["doctor", "--json"] && earlierEvidence == .null &&
        original.version == candidate.1 do
      throw "candidate database version or selection differs"
    if native then
      unless path.endsWith s!"/.local/share/cafleet/cafleet_{candidate.1}.db" &&
          phases == expectedContention && original.rowsDigest != final.rowsDigest &&
          { final with rowsDigest := original.rowsDigest } == original do
        throw "native default path, busy rollback, committed retry or durable state differs"
    else unless original == final && phases.isEmpty do
      throw "candidate doctor changed stored state"
    let some (binding, delivery) := statusProbe | throw "actual live native probe is missing"
    let reason := if comparison == .newReleaseAccepts .fenced then "fenced" else "accounting_pending"
    let state := if reason == "fenced" then DirectorStatus.DeliveryState.unavailable else .held
    unless binding.database.canonicalPath == path && delivery.reason == reason &&
        delivery.state == state do throw "live probe binding or delivery state differs"
    let checks ← doctor output
    let dbDetail ← checkRow checks "database" "ok"
    unless dbDetail == s!"cafleet {candidate.1} at {path}" do
      throw "doctor selected a different database"
    let detail ← checkRow checks s!"fleet.{binding.fleet}.director.delivery" "warn"
    unless detail.startsWith s!"director={binding.director} reason={reason} " &&
        (detail.splitOn " ").contains "source=live." do
      throw "doctor did not report the captured live Director state"
  let comparison := DeliveryComparison.diagnosticExchange comparison
  return ⟨(comparison, comparison.observables), path, original⟩

private def checkInventory (records : List Checked) : Except String Unit := do
  let comparison := fun record : Checked => record.coverage.1
  let expectedCases := requiredDeliveryComparisons.filter (·.requiresExternal)
  for item in expectedCases do
    unless (records.filter (fun record => comparison record == item)).length == 1 do
      throw s!"expected exactly one external record for {repr item}"
  let prior := records.filter fun record =>
    [.diagnosticExchange .priorReleaseGuard, .diagnosticExchange .priorReleaseDoctor,
      .diagnosticExchange .priorReleaseSetup].contains (comparison record)
  let nativeOrCurrent := records.filter fun record => !(prior.any (comparison · == comparison record))
  let first :: rest := prior | throw "missing prior-release database observations"
  unless records.length == expectedCases.length &&
      rest.all (fun record => record.path == first.path && record.before == first.before) &&
      nativeOrCurrent.all (fun record => record.path != first.path) do
    throw "external comparison inventory or prior database continuity differs"

private def expectError (result : Except String α) (reason : String) : Except String Unit :=
  match result with
  | .error cause => unless cause == reason do throw s!"expected {reason}, got {cause}"
  | .ok _ => throw s!"accepted external evidence mutation: {reason}"

private def checkMutations (expected : Json) (values : List Json) (records : List Checked) :
    Except String Unit := do
  let first :: rest := records | throw "missing external comparison for mutation checks"
  let some original := values.head? | throw "missing external observation for mutation checks"
  let inventoryError := s!"expected exactly one external record for {repr first.coverage.1}"
  expectError (checkInventory rest) inventoryError
  expectError (checkInventory (first :: records)) inventoryError
  let candidate ← original.getObjVal? "candidate"
  let prior ← expected.getObjVal? "prior"
  let priorDigest ← prior.getObjVal? "sha256"
  let substituted := original.setObjVal! "candidate" (candidate.setObjVal! "sha256" priorDigest)
  expectError (verify expected substituted) "external trace used a different host or candidate binary"

private def evaluate (expected : Json) (lines : List String) : Except String (List Coverage) := do
  closed expected ["platform", "candidate", "prior"]
  let values ← lines.mapM Wire.parse
  let records ← values.mapM fun value => do
    let id ← atField value "id" Json.getStr?
    (verify expected value).mapError fun cause => s!"{id}: {cause}"
  checkInventory records
  checkMutations expected values records
  return records.map (·.coverage)

def load (records expected : System.FilePath) : IO (List Coverage) := do
  let raw ← IO.FS.readFile records
  let input ← IO.FS.readFile expected
  let result : Except String (List Coverage) := do
    unless raw.endsWith "\n" do throw "external evidence must end on a complete JSONL line"
    evaluate (← Wire.parse input) ((raw.splitOn "\n").dropLast)
  match result with
  | .ok verified => pure verified
  | .error reason => throw <| IO.userError reason

end Evidence.DeliveryExternal
