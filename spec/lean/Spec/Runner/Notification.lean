import Spec.Runner.Types

namespace Runner

private def hexDigit (digit : Nat) : Char :=
  Char.ofNat (if digit < 10 then digit + 48 else digit + 87)

private def hexDigits (fuel value : Nat) : List Char :=
  match fuel with
  | 0 => []
  | fuel + 1 =>
    if value < 16 then [hexDigit value]
    else hexDigits fuel (value / 16) ++ [hexDigit (value % 16)]

private def rustWhitespace (c : Char) : Bool :=
  let n := c.toNat
  (9 ≤ n && n ≤ 13) || n == 32 || n == 133 || n == 160 || n == 5760 ||
    (8192 ≤ n && n ≤ 8202) || [8232, 8233, 8239, 8287, 12288].contains n

private def foldChar (trailing : Bool) (c : Char) : String :=
  let n := c.toNat
  if c == '\r' || c == '\n' then "⏎"
  else if c == '\t' then "␉"
  else if n < 32 || n == 127 then String.ofList ['\\', 'x', hexDigit (n / 16), hexDigit (n % 16)]
  else if trailing && c == ' ' then "␠"
  else if trailing || (128 ≤ n && n ≤ 159) then
    "\\u{" ++ String.ofList (hexDigits 6 n) ++ "}"
  else String.singleton c

private def foldChars (remaining : List Char) (ordinary : Nat) : String :=
  match remaining with
  | '\r' :: '\n' :: rest => "⏎" ++ foldChars rest (ordinary - 2)
  | c :: rest => foldChar (ordinary == 0) c ++ foldChars rest (ordinary - 1)
  | [] => ""

def foldNotification (body : String) : String :=
  let chars := body.toList
  let ordinary := chars.reverse.dropWhile rustWhitespace |>.length
  foldChars chars ordinary

def notificationEnvelope (id sender : Int) : String :=
  s!"[cafleet #{id} from #{sender}] resume your work if something was running"

structure NotificationPlan where
  envelope : String
  parts : List String
  deriving DecidableEq, Repr

def NotificationPlan.literal (plan : NotificationPlan) (index : Nat) : Option String := do
  let body ← plan.parts[index]?
  if plan.parts.length == 1 then return plan.envelope ++ " | body: " ++ body
  return s!"{plan.envelope} | part: {body} [{index + 1}/{plan.parts.length}]"

private def syntheticPart (envelope : String) (width index : Nat) (body : List Char) : String :=
  let total := String.ofList (List.replicate width '9')
  s!"{envelope} | part: {String.ofList body} [{index}/{total}]"

private def longest (fits : String → Bool) (envelope : String) (width index count : Nat)
    (chars : List Char) : Option (List Char) :=
  match count with
  | 0 => none
  | count + 1 =>
    let part := chars.take (count + 1)
    if fits (syntheticPart envelope width index part) then some part
    else longest fits envelope width index count chars

private inductive Split where
  | parts (parts : List String) | widen | tooSmall

private def split (first later : String → Bool) (envelope : String) (width : Nat) :
    Nat → Nat → List Char → List String → Split
  | _, _, [], result => .parts result.reverse
  | 0, _, _ :: _, _ => .tooSmall
  | fuel + 1, index, chars@(_ :: _), result =>
    let digits := (toString index).length
    if width < digits then .widen
    else
      let overhead := envelope.length + " | part: ".length + 4 + digits + width
      let fits := if index == 1 then first else later
      match longest fits envelope width index (min chars.length (512 - overhead)) chars with
      | none => .tooSmall
      | some part => split first later envelope width fuel (index + 1) (chars.drop part.length)
          (String.ofList part :: result)

private def tryWidths (first later : String → Bool) (envelope : String) (chars : List Char) :
    Nat → Nat → Option NotificationPlan
  | 0, _ => none
  | fuel + 1, width =>
    match split first later envelope width chars.length 1 chars [] with
    | .tooSmall => none
    | .widen => tryWidths first later envelope chars fuel (width + 1)
    | .parts parts => do
      let plan : NotificationPlan := ⟨envelope, parts⟩
      if parts.length < 2 then none
      else if (List.range parts.length).all (fun index => (plan.literal index).any
          (if index == 0 then first else later)) then some plan
      else none

inductive NotificationBody where
  | ordinary (text : String)
  | eventReference (text : String)

@[spec_entry] def notificationBody (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (association : Option HeadAssociation) : Option NotificationBody := do
  let lookup ← association
  guard (lookup.database == database && lookup.messageId == row.id)
  match ← lookup.result.toOption with
  | none => return .ordinary row.text
  | some event =>
    let run := event.state.run
    guard (event.context.selectedDatabase == database && run.owner.database == database &&
      event.row.notification == .inbox row.id.toNat && 0 < row.id &&
      (Int.ofNat run.memberId) == row.sender && (Int.ofNat run.directorId) == row.recipient &&
      event.state.events.filter (·.notification == event.row.notification) == [event.row])
    let verified ← (Events.validateRead event.state event.context event.row).toOption
    let payload ← (Wire.parseOrdered verified.payload).toOption
    let stored ← (Wire.encode payload).toOption
    guard (stored == row.text)
    let reference ← (Events.Reference.ofPayload payload >>= Events.Reference.encode).toOption
    return .eventReference reference

def singleNotificationPlan (envelope body : String) (fits : String → Bool) :
    Option NotificationPlan :=
  if body.length ≤ 512 && fits (envelope ++ " | body: " ++ body) then some ⟨envelope, [body]⟩
  else none

def planNotification (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (association : Option HeadAssociation) (first later : String → Bool) :
    Option NotificationPlan :=
  let envelope := notificationEnvelope row.id row.sender
  match notificationBody database row association with
  | none => none
  | some (.eventReference text) => singleNotificationPlan envelope text first
  | some (.ordinary text) =>
    let body := foldNotification text
    (singleNotificationPlan envelope body first).orElse fun _ =>
      tryWidths first later envelope body.toList (toString body.length).length 1

attribute [spec_entry] foldNotification notificationEnvelope NotificationPlan.literal planNotification

end Runner

attribute [guide_entry] Runner.planNotification
