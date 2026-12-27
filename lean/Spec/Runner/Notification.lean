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
  literal : String
  deriving DecidableEq, Repr

private def scalarLimit : Nat := 512

private def withinInputBudget (text : String) (budget : Nat) : Bool := Id.run do
  let mut cursor : String.Pos.Raw := ⟨0⟩
  for _ in [0:budget] do
    if cursor.byteIdx == text.utf8ByteSize then return true
    cursor := cursor.next text
  return cursor.byteIdx == text.utf8ByteSize

private def fitLiteral (literal : String) (fits : String → Bool) : Option NotificationPlan :=
  if literal.length ≤ scalarLimit && fits literal then some ⟨literal⟩ else none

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

def planNotification (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (association : Option HeadAssociation) (fits : String → Bool) :
    Option NotificationPlan := do
  let envelope := notificationEnvelope row.id row.sender
  let bodyPrefix := envelope ++ " | body: "
  match ← notificationBody database row association with
  | .eventReference text => fitLiteral (bodyPrefix ++ text) fits
  | .ordinary text =>
    -- CRLF is the only fold that consumes two scalars and emits one.
    let bodyBudget := scalarLimit - bodyPrefix.length
    let inline :=
      if withinInputBudget text (2 * bodyBudget) then
        fitLiteral (bodyPrefix ++ foldNotification text) fits
      else none
    inline.orElse fun _ => fitLiteral (envelope ++ " | fetch") fits

attribute [spec_entry] foldNotification notificationEnvelope NotificationPlan.literal planNotification

end Runner

attribute [guide_entry] Runner.planNotification
