import Std
import Spec.Guide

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
  let chars := object.name.toList
  object.kind == .table && !((chars.take 6).map Char.toLower == "sqlite".toList && chars.length ≥ 7)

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

def databasePath (url : String) : Except String String := do
  let some path := url.dropPrefix? "sqlite:///" |
    throw s!"database URL must use the sqlite scheme (sqlite:///<path>); got '{url}'"
  let path := path.toString
  if path == "" || path == ":memory:" then throw "database URL has no file path" else pure path

def plainFilename (path : String) : String :=
  if path.startsWith "file:" then "./" ++ path else path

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

private def asciiDigit (c : Char) : Bool := '0' ≤ c && c ≤ '9'

private def digits (chars : List Char) : Option Nat :=
  if chars.isEmpty || !chars.all asciiDigit then none
  else some (chars.foldl (fun n c => n * 10 + c.toNat - '0'.toNat) 0)

private def number (width : Nat) (chars : List Char) : Option Nat := do
  let taken := chars.take width
  if taken.length == width then digits taken else none

private def offsetMinutes : List Char → Option Int
  | ['Z'] | ['z'] => some 0
  | [sign, a, b, ':', c, d] => do
    if !(sign == '+' || sign == '-' || sign == '−') then none else
      let h ← digits [a, b]
      let m ← digits [c, d]
      if h > 23 || m > 59 then none
      else some (if sign == '+' then Int.ofNat (60 * h + m) else -(Int.ofNat (60 * h + m)))
  | _ => none

private def fraction : List Char → Option (Nat × List Char)
  | '.' :: rest => do
    let fractionalDigits := rest.takeWhile asciiDigit
    let ns ← digits (fractionalDigits.take 9)
    return (ns * 10 ^ (9 - fractionalDigits.length), rest.drop fractionalDigits.length)
  | rest => some (0, rest)

private def leap (year : Nat) : Bool := year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)

private def monthLength (year month : Nat) : Nat :=
  if month == 2 then if leap year then 29 else 28
  else if [4, 6, 9, 11].contains month then 30 else 31

private def epochDays (year month day : Nat) : Int :=
  let year : Int := year
  let y := year - 1
  let daysOfYears := 365 * y + y / 4 - y / 100 + y / 400
  let priorMonths := (List.range (month - 1)).foldl (fun sum m => sum + monthLength year.toNat (m + 1)) 0
  daysOfYears + priorMonths + day - 1 - 719162

private def parseTime (chars : List Char) : Option Int := do
  let year ← number 4 chars
  let '-' :: mo₁ :: mo₂ :: '-' :: d₁ :: d₂ :: sep :: h₁ :: h₂ :: ':' :: m₁ :: m₂ :: ':' :: s₁ :: s₂ :: rest := chars.drop 4 | none
  if !['T', 't', ' '].contains sep then none else
    let month ← digits [mo₁, mo₂]
    let day ← digits [d₁, d₂]
    let hour ← digits [h₁, h₂]
    let minute ← digits [m₁, m₂]
    let second ← digits [s₁, s₂]
    if month == 0 || month > 12 || day == 0 || day > monthLength year month ||
        hour > 23 || minute > 59 || second > 60 then none else
      let (ns, zone) ← fraction rest
      let offset ← offsetMinutes zone
      let seconds := epochDays year month day * 86400 + hour * 3600 + minute * 60 + min second 59 - offset * 60
      return seconds * 1000000000 + ns

def parseAgeTimestamp (timestamp : String) : Except Error Int :=
  match parseTime timestamp.toList with
  | some ns => .ok ns
  | none => .error (.invalidValue "messages.created_at" timestamp)

attribute [spec_entry] classify requireCurrent initializeSchema databasePath plainFilename busyTimeoutMs
  decode decodeFleet decodePlacement previewConstraint memberStatus memberKind WallTime.stamp parseAgeTimestamp

end Storage
