import Spec.Runner.Types

namespace Runner

def notificationEnvelope (id sender : Int) : String :=
  s!"[cafleet #{id} from #{sender}] resume your work if something was running"

structure NotificationPlan where
  literal : String
  deriving DecidableEq, Repr

@[spec_entry] def verifiedAssociation (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (association : Option HeadAssociation) : Option (Option Events.Row) := do
  let lookup ← association
  guard (lookup.database == database && lookup.messageId == row.id)
  match ← lookup.result.toOption with
  | none => return none
  | some event =>
    guard (event.context.selectedDatabase == database && 0 < row.id && 0 < row.sender &&
      0 < row.recipient)
    let message : Events.Message := ⟨row.id.toNat, row.sender.toNat, row.recipient.toNat, row.text⟩
    return some (← (Events.validateMessageRead event.state event.context.readContext event.row message).toOption)

@[spec_entry] def notificationLiteral (row : Storage.MessageRow) (event : Option Events.Row)
    (fits : String → Bool) : String :=
  let lead := notificationEnvelope row.id row.sender ++ " | "
  let inline := lead ++ "body: " ++ row.text
  let safe := row.text.toList.all fun c =>
    c.toNat ≥ 32 && (c.toNat < 127 || c.toNat > 159) && ![8232, 8233].contains c.toNat
  if event.isNone && safe && row.text.toList.getLast?.any (fun c => !Backend.whitespace c) &&
      inline.length ≤ 512 && fits inline then inline else lead ++ "fetch"

def planNotification (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (selected preReserve : Option HeadAssociation) (fits : String → Bool) :
    Option NotificationPlan :=
  match verifiedAssociation database row selected with
  | none => none
  | some first =>
    let literal := notificationLiteral row first fits
    if literal.length ≤ 512 ∧ fits literal = true then
      if verifiedAssociation database row preReserve = some first then some ⟨literal⟩ else none
    else none

@[spec_entry] theorem planNotification_exact
    (database : Lifecycle.DatabaseIdentity) (row : Storage.MessageRow)
    (selected preReserve : Option HeadAssociation) (fits : String → Bool) (plan : NotificationPlan) :
    planNotification database row selected preReserve fits = some plan ↔
      ∃ association, verifiedAssociation database row selected = some association ∧
        verifiedAssociation database row preReserve = some association ∧
      plan.literal = notificationLiteral row association fits ∧
      plan.literal.length ≤ 512 ∧ fits plan.literal = true := by
  constructor
  · intro planned
    cases first : verifiedAssociation database row selected with
    | none => simp [planNotification, first] at planned
    | some association =>
      unfold planNotification at planned
      rw [first] at planned
      let literal := notificationLiteral row association fits
      change (if literal.length ≤ 512 ∧ fits literal = true then
        if verifiedAssociation database row preReserve = some association then some ⟨literal⟩ else none
        else none) = some plan at planned
      split at planned
      · rename_i admitted
        split at planned
        · rename_i second
          cases planned
          exact ⟨association, rfl, second, rfl, admitted⟩
        · contradiction
      · contradiction
  · rintro ⟨association, first, second, literal, length, fitsLiteral⟩
    cases plan with
    | mk text =>
      change text = _ at literal
      subst text
      unfold planNotification
      rw [first]
      dsimp only
      rw [ite_eq_left ⟨length, fitsLiteral⟩, ite_eq_left second]

attribute [spec_entry] notificationEnvelope NotificationPlan.literal planNotification

end Runner
