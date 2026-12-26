import Std
import Spec.Config
import Spec.Guide
import Spec.Timestamp

namespace Storage

inductive Value where
  | null
  | integer (value : Int)
  | real (value : Float)
  | text (value : String)
  | textBytes (value : ByteArray)
  | blob (value : ByteArray)

inductive Error where
  | sqlite (cause : String)
  | wrongType (field : String)
  | invalidUtf8 (field : String)
  | invalidValue (field value : String)
  | arity (projection : String)
  | missingDatabase
  | incompatible (path : String)
  deriving DecidableEq, Repr

inductive Status where
  | queued | sent | uncertain
  deriving DecidableEq, Repr

def Status.asText : Status → String
  | .queued => "queued"
  | .sent => "sent"
  | .uncertain => "uncertain"

inductive MemberStatus where
  | active | deregistered
  deriving DecidableEq, Repr

inductive MemberKind where
  | director | member
  deriving DecidableEq, Repr

structure Message where
  id : Int
  sender : Int
  recipient : Int
  createdAt : String
  status : Status
  statusTimestamp : String
  text : String
  deriving DecidableEq, Repr

structure MessageRow where
  id : Int
  sender : Int
  recipient : Int
  createdAt : String
  status : String
  statusTimestamp : String
  text : String
  previewTotal : Int := 0
  previewWritten : Int := 0
  previewReservedAt : Option String := none
  deriving DecidableEq, Repr

structure Fleet where
  id : Int
  name : String
  createdAt : String
  deletedAt : Option String
  director : Int
  deriving DecidableEq, Repr

structure FleetRow where
  id : Int
  name : String
  createdAt : String
  deletedAt : Option String := none
  director : Option Int := none
  lastWindowOrdinal : Int := 0
  deriving DecidableEq, Repr

structure MemberRow where
  id : Int
  fleet : Int
  name : String
  description : String
  registeredAt : String
  status : String := "active"
  deriving DecidableEq, Repr

inductive ColumnSide where
  | left | right
  deriving DecidableEq, Repr

structure Pane where
  windowId : String
  windowName : String
  paneId : String
  deriving DecidableEq, Repr

structure Placement where
  member : Int
  session : String
  server : String
  backend : String
  agent : String
  createdAt : String
  ordinal : Int
  side : ColumnSide
  pane : Option Pane
  deriving DecidableEq, Repr

structure PlacementRow where
  member : Int
  session : String
  server : String
  backend : String
  agent : String
  createdAt : String
  ordinal : Int
  side : String
  windowId : Option String := none
  windowName : Option String := none
  paneId : Option String := none
  deriving DecidableEq, Repr

structure DirectorSession where
  generation : String
  database : String
  pane : String
  nativeGeneration : Option String := none
  fleet : Option Int := none
  sample : Option (List Value) := none

structure RunIntent where
  member : Int
  generation : String
  owner : String
  payload : List Value

structure Rows where
  fleets : List FleetRow := []
  members : List MemberRow := []
  placements : List PlacementRow := []
  messages : List MessageRow := []
  sessions : List DirectorSession := []
  runs : List RunIntent := []
  fleetSequence : Int := 0
  memberSequence : Int := 0
  messageSequence : Int := 0

def Rows.latestRunIntent (rows : Rows) (member : Int) : Option RunIntent :=
  rows.runs.reverse.find? (·.member == member)

inductive ObjectKind where
  | table | view | trigger | index
  deriving DecidableEq, Repr

structure SchemaObject where
  kind : ObjectKind
  name : String
  deriving DecidableEq, Repr

inductive Readability where
  | readable
  | notDatabase
  | failure (cause : String)
  deriving DecidableEq, Repr

structure SchemaObservation where
  readability : Readability
  applicationId : Except Error Int
  objects : Except Error (List SchemaObject)
  versionRow : Except Error (Option Value)

inductive FileObservation where
  | absent
  | failure (cause : Error)
  | existing (schema : SchemaObservation)

inductive Classification where
  | absent | empty | current | incompatible
  deriving DecidableEq, Repr

def applicationId : Int := 1128351299

private def text (field : String) : Value → Except Error String
  | .text value => .ok value
  | .textBytes bytes =>
    match String.fromUTF8? bytes with
    | some value => .ok value
    | none => .error (.invalidUtf8 field)
  | _ => .error (.wrongType field)

def isUserTable (object : SchemaObject) : Bool :=
  object.kind == .table && !object.name.toLower.startsWith "sqlite_"

def classify (release : String) : FileObservation → Except Error Classification
  | .absent => .ok .absent
  | .failure cause => .error cause
  | .existing schema => do
    match schema.readability with
    | .notDatabase => return .incompatible
    | .failure cause => throw (.sqlite cause)
    | .readable =>
      let identity ← schema.applicationId
      let objects ← schema.objects
      if identity == 0 && !objects.any isUserTable then
        return .empty
      if identity != applicationId || !objects.any (fun o => o.kind == .table && o.name == "cafleet_database") then
        return .incompatible
      match ← schema.versionRow with
      | none => return .incompatible
      | some raw =>
        let version ← text "cafleet_database.cafleet_version" raw
        return if version == release then .current else .incompatible

def requireCurrent (path release : String) (file : FileObservation) : Except Error Unit := do
  match ← classify release file with
  | .current => pure ()
  | .absent | .empty => throw .missingDatabase
  | .incompatible => throw (.incompatible path)

inductive Initialization where
  | applySchema (version : String)
  | alreadyCurrent
  deriving DecidableEq, Repr

def initializeSchema (path release : String) (schema : SchemaObservation) : Except Error Initialization := do
  match ← classify release (.existing schema) with
  | .empty => return .applySchema release
  | .current => return .alreadyCurrent
  | .absent | .incompatible => throw (.incompatible path)

def databasePath (url : String) : Except String String :=
  Config.databasePath url

def plainFilename (path : String) : String :=
  Config.sqliteFilename path

def busyTimeoutMs (remaining : Option Nat) : Nat :=
  match remaining with
  | none => 5000
  | some ms => min 5000 ms

def status (raw : String) : Except Error Status :=
  if raw = "queued" then .ok .queued
  else if raw = "sent" then .ok .sent
  else if raw = "uncertain" then .ok .uncertain
  else .error (.invalidValue "messages.status_state" raw)

def memberStatus (raw : String) : Except Error MemberStatus :=
  match raw with
  | "active" => .ok .active
  | "deregistered" => .ok .deregistered
  | _ => .error (.invalidValue "members.status" raw)

def memberKind (director member : Int) : MemberKind :=
  if director == member then .director else .member

private def integer (field : String) : Value → Except Error Int
  | .integer value => .ok value
  | _ => .error (.wrongType field)

inductive Projection : Type → Type where
  | message : Projection Message

def decode : Projection α → List Value → Except Error α
  | .message, [id, sender, recipient, createdAt, state, stateAt, body] => do
    let id ← integer "messages.message_id" id
    let sender ← integer "messages.from_member_id" sender
    let recipient ← integer "messages.to_member_id" recipient
    let createdAt ← text "messages.created_at" createdAt
    let state ← text "messages.status_state" state >>= status
    let stateAt ← text "messages.status_timestamp" stateAt
    let body ← text "messages.text" body
    return ⟨id, sender, recipient, createdAt, state, stateAt, body⟩
  | .message, _ => .error (.arity "messages")

def MessageRow.publicValues (row : MessageRow) : List Value :=
  [.integer row.id, .integer row.sender, .integer row.recipient, .text row.createdAt,
    .text row.status, .text row.statusTimestamp, .text row.text]

@[spec_entry] def decodeMessageRead (requestedId : Int) (columns : List Value) : Except Error Message := do
  let message ← decode .message columns
  unless message.id == requestedId do
    throw (.invalidValue "messages.message_id" s!"expected {requestedId}, received {message.id}")
  return message

def previewConstraint (row : MessageRow) : Bool :=
  decide (0 ≤ row.previewWritten ∧ row.previewWritten ≤ row.previewTotal) &&
    (decide (0 < row.previewTotal) == row.previewReservedAt.isSome) &&
    (row.previewTotal == 0 || row.status == "queued")

def decodeFleet (row : FleetRow) : Except Error Fleet := do
  let some director := row.director | throw (.wrongType "fleets.director_member_id")
  return ⟨row.id, row.name, row.createdAt, row.deletedAt, director⟩

def decodePlacement (row : PlacementRow) : Except Error Placement := do
  let side ← match row.side with
    | "left" => pure ColumnSide.left
    | "right" => pure ColumnSide.right
    | other => throw (.invalidValue "member_placements.column_side" other)
  let pane ← match row.windowId, row.windowName, row.paneId with
    | none, none, none => pure none
    | some id, some name, some pane => pure (some (Pane.mk id name pane))
    | _, _, _ => throw (.wrongType "member_placements.pane")
  if row.backend != "tmux" && row.backend != "herdr" then
    throw (.invalidValue "member_placements.backend" row.backend)
  if row.agent != "claude" && row.agent != "codex" && row.agent != "opencode" then
    throw (.invalidValue "member_placements.coding_agent" row.agent)
  return ⟨row.member, row.session, row.server, row.backend, row.agent, row.createdAt, row.ordinal, side, pane⟩

structure WallTime where
  year : Nat
  month : Nat
  day : Nat
  hour : Nat
  minute : Nat
  second : Nat
  nanosecond : Nat
  deriving DecidableEq, Repr

def WallTime.stamp (utc : WallTime) : String :=
  let pad (width n : Nat) := String.ofList (List.replicate (width - (toString n).length) '0') ++ toString n
  s!"{pad 4 utc.year}-{pad 2 utc.month}-{pad 2 utc.day}T{pad 2 utc.hour}:{pad 2 utc.minute}:{pad 2 utc.second}.{pad 6 (utc.nanosecond / 1000)}+00:00"

def parseAgeTimestamp (timestamp : String) : Except Error Int :=
  match Timestamp.parse timestamp with
  | some ns => .ok ns
  | none => .error (.invalidValue "messages.created_at" timestamp)

attribute [spec_entry] classify requireCurrent initializeSchema databasePath plainFilename busyTimeoutMs
  decode decodeFleet decodePlacement previewConstraint memberStatus memberKind WallTime.stamp parseAgeTimestamp

end Storage

attribute [guide_entry] Storage.WallTime.stamp Storage.parseAgeTimestamp Storage.memberStatus
  Storage.memberKind Storage.decodePlacement Storage.decode Storage.decodeMessageRead
  Storage.decodeFleet Storage.databasePath Storage.plainFilename Storage.busyTimeoutMs
  Storage.requireCurrent Storage.classify Storage.initializeSchema Storage.previewConstraint
