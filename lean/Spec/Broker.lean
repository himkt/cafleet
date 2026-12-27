import Spec.Queue

namespace Broker

open Storage (Rows Fleet FleetRow MemberRow Placement PlacementRow Message MessageRow RunIntent)

inductive Error where
  | storage (cause : Storage.Error)
  | queue (cause : Queue.Error)
  | application (message : String)
  deriving DecidableEq, Repr

private def read (result : Except Storage.Error α) : Except Error α :=
  result.mapError .storage

def requireFleet (db : Rows) (id : Int) : Except Error Fleet := do
  let some row := db.fleets.find? (·.id == id) | throw (.application s!"fleet '{id}' not found.")
  read (Storage.decodeFleet row)

def requireLiveFleet (db : Rows) (fleet : Int) : Except Error Fleet := do
  let row ← requireFleet db fleet
  if row.deletedAt.isSome then throw (.application s!"fleet {fleet} is deleted")
  let inactive := .application s!"fleet {fleet}'s root Director (member {row.director}) is not active."
  let some director := db.members.find? (fun m => m.id == row.director && m.fleet == fleet) |
    throw inactive
  if (← read (Storage.memberStatus director.status)) == .active then pure row else throw inactive

def directorPlacement (db : Rows) (fleet : Fleet) : Except Error Placement := do
  let some row := db.placements.find? (·.member == fleet.director) |
    throw (.application s!"fleet {fleet.id} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'.")
  read (Storage.decodePlacement row)

def showMessage (db : Rows) (id : Int) : Except Error Message := do
  let some row := db.messages.find? (·.id == id) | throw (.application s!"Message {id} not found")
  read (Storage.decode .message row.publicValues)

private def activeMemberRow (db : Rows) (id : Int) (missing : String) : Except Error MemberRow := do
  let some row := db.members.find? (·.id == id) | throw (.application missing)
  if (← read (Storage.memberStatus row.status)) == .active then pure row else throw (.application missing)

private def allocate (sequence : Int) (existing : List Int) : Except Error Int :=
  let next := max sequence (existing.foldl max 0) + 1
  if next > 9223372036854775807 then throw (.storage (.sqlite "database or disk is full"))
  else pure next

def send (db : Rows) (senderId recipientId : Int) (body stamp : String) : Except Error (Rows × Message) := do
  let sender ← activeMemberRow db senderId s!"Sender member not found or not active: {senderId}"
  let _ ← requireLiveFleet db sender.fleet
  let destination ← activeMemberRow db recipientId s!"Destination member not found: {recipientId}"
  if sender.fleet != destination.fleet then
    throw (.application s!"members {senderId} and {recipientId} are not in the same fleet.")
  let id ← allocate db.messageSequence (db.messages.map (·.id))
  let message : MessageRow := ⟨id, senderId, recipientId, stamp, "queued", stamp, body, 0, 0, none⟩
  let decoded ← read (Storage.decode .message message.publicValues)
  return ({ db with messages := db.messages ++ [message], messageSequence := id }, decoded)

inductive TransactionMode where
  | deferred | immediate
  deriving DecidableEq, Repr

inductive DurableBranch where
  | source | destination
  deriving DecidableEq, Repr

inductive CommitObservation where
  | confirmed
  | rolledBack (cause : Error)
  | lost (durable : DurableBranch) (cause : Error)
  deriving DecidableEq, Repr

structure TransactionResult (α : Type) where
  rows : Rows
  reply : Except Error α
  unconfirmed : Bool

def finish (before : Rows) (candidate : Except Error (Rows × α))
    (commit : CommitObservation) : TransactionResult α :=
  match candidate with
  | .error cause => ⟨before, .error cause, false⟩
  | .ok (after, reply) =>
    match commit with
    | .confirmed => ⟨after, .ok reply, false⟩
    | .rolledBack cause => ⟨before, .error cause, false⟩
    | .lost branch cause => ⟨if branch == .source then before else after, .error cause, true⟩

def sendTransaction (db : Rows) (senderId recipientId : Int) (body stamp : String)
    (beginResult : Except Error Unit) (commit : CommitObservation) : TransactionMode × TransactionResult Message :=
  (.immediate, finish db (beginResult >>= fun () => send db senderId recipientId body stamp) commit)

theorem rollback_preserves_rows (before : Rows) (candidate : Except Error (Rows × α)) (cause : Error) :
    (finish before candidate (.rolledBack cause)).rows = before := by
  cases candidate with
  | error _ => rfl
  | ok result => cases result; rfl

theorem committed_lost_reply_preserves_update (before after : Rows) (reply : α) (cause : Error) :
    finish before (.ok (after, reply)) (.lost .destination cause) = ⟨after, .error cause, true⟩ := rfl

structure FleetBootstrap where
  id : Int
  name : String
  stamp : String
  deriving DecidableEq, Repr

def FleetBootstrap.windowName (boot : FleetBootstrap) : String := s!"cafleet-{boot.id}-0"

def allocateFleet (db : Rows) (name stamp : String) : Except Error FleetBootstrap := do
  let id ← allocate db.fleetSequence (db.fleets.map (·.id))
  return ⟨id, name, stamp⟩

structure LaunchIdentity where
  generation : String
  database : String
  nativeGeneration : String
  session : String
  server : String
  backend : String
  agent : String
  windowId : String
  paneId : String
  deriving DecidableEq, Repr

private def launchBindingChanged : Error :=
  .application "cafleet launch binding changed during registration"

def directorSession (db : Rows) (generation : String) : Except Error (Option Storage.DirectorSession) :=
  match db.sessions.filter (·.generation == generation) with
  | [] => .ok none
  | [session] => .ok (some session)
  | _ => .error launchBindingChanged

def verifyUnbound (db : Rows) (launch : LaunchIdentity) : Except Error Unit := do
  let some session ← directorSession db launch.generation | throw launchBindingChanged
  unless session.database == launch.database && session.pane == launch.paneId &&
      session.nativeGeneration == some launch.nativeGeneration && session.fleet.isNone do
    throw launchBindingChanged

structure NamingResult where
  windowName : String
  context : Option (String × String × String)
  deriving DecidableEq, Repr

inductive RegistrationError where
  | broker (cause : Error)
  | windowName (expected found : String)
  | paneContext (expected : String × String × String) (found : Option (String × String × String))
  deriving DecidableEq, Repr

structure CreatedFleet where
  fleet : Fleet
  director : MemberRow
  placement : Placement
  deriving DecidableEq, Repr

def registerFleet (db : Rows) (boot : FleetBootstrap) (launch : LaunchIdentity)
    (naming : NamingResult) : Except RegistrationError (Rows × CreatedFleet) := do
  if naming.windowName != boot.windowName then
    throw (.windowName boot.windowName naming.windowName)
  let context := (launch.session, launch.windowId, launch.paneId)
  if naming.context != some context then throw (.paneContext context naming.context)
  (verifyUnbound db launch).mapError .broker
  let expectId ← (allocate db.fleetSequence (db.fleets.map (·.id))).mapError .broker
  if boot.id != expectId then
    throw (.broker (.application "fleet allocation changed during registration"))
  let memberId ← (allocate db.memberSequence (db.members.map (·.id))).mapError .broker
  let director : MemberRow := ⟨memberId, boot.id, "Director", "Root Director for this fleet", boot.stamp, "active"⟩
  let raw : PlacementRow := ⟨memberId, launch.session, launch.server, launch.backend, launch.agent, boot.stamp,
    0, "left", some launch.windowId, some boot.windowName, some launch.paneId⟩
  let fleet : FleetRow := ⟨boot.id, boot.name, boot.stamp, none, some memberId, 0⟩
  let placement ← (read (Storage.decodePlacement raw)).mapError .broker
  let created ← (read (Storage.decodeFleet fleet)).mapError .broker
  let sessions := db.sessions.map fun s => if s.generation == launch.generation then { s with fleet := some boot.id } else s
  let after := { db with
    fleetSequence := boot.id
    memberSequence := memberId
    fleets := db.fleets ++ [fleet]
    members := db.members ++ [director]
    placements := db.placements ++ [raw]
    sessions := sessions }
  return (after, ⟨created, director, placement⟩)

structure PendingPlacement where
  session : String
  backend : String
  agent : String
  ordinal : Int
  side : Storage.ColumnSide
  deriving DecidableEq, Repr

private def columnSideName : Storage.ColumnSide → String
  | .left => "left"
  | .right => "right"

inductive WindowAllocation where
  | existing
  | new (prior : Int)
  deriving DecidableEq, Repr

structure MemberRegistration where
  name : String
  description : String
  stamp : String
  target : PendingPlacement
  allocation : WindowAllocation
  generation : String
  owner : String
  intent : List Storage.Value

def registerMember (db : Rows) (fleetId : Int) (registration : MemberRegistration) :
    Except Error (Rows × MemberRow) := do
  let fleet ← requireLiveFleet db fleetId
  let director ← directorPlacement db fleet
  let target := registration.target
  let fleets ← match registration.allocation with
    | .existing => pure db.fleets
    | .new prior =>
      let priorOrdinal := fun (f : FleetRow) => f.id == fleetId && f.lastWindowOrdinal == prior
      if (db.fleets.countP priorOrdinal != 1) || target.ordinal != prior + 1 then
        throw (.application s!"fleet {fleetId} window ordinal changed under the layout lock")
      else pure (db.fleets.map fun f => if priorOrdinal f then { f with lastWindowOrdinal := target.ordinal } else f)
  let id ← allocate db.memberSequence (db.members.map (·.id))
  let member : MemberRow := ⟨id, fleetId, registration.name, registration.description, registration.stamp, "active"⟩
  let placement : PlacementRow := ⟨id, target.session, director.server, target.backend, target.agent,
    registration.stamp, target.ordinal, columnSideName target.side, none, none, none⟩
  let run : RunIntent := ⟨id, registration.generation, registration.owner, registration.intent⟩
  let next := { db with
    fleets := fleets
    members := db.members ++ [member]
    memberSequence := id
    placements := db.placements ++ [placement]
    runs := db.runs ++ [run] }
  return (next, member)

def publishPlacement (db : Rows) (id : Int) (pane : Storage.Pane) : Except Error Rows :=
  if db.placements.countP (·.member == id) == 1 then
    .ok { db with placements := db.placements.map fun p => if p.member == id then
      { p with windowId := some pane.windowId, windowName := some pane.windowName, paneId := some pane.paneId }
      else p }
  else .error (.application s!"Member {id} not found")

def deregisterMember (db : Rows) (id : Int) : Except Error (Rows × Bool) := do
  if db.fleets.any (fun f => f.director == some id && f.deletedAt.isNone) then
    throw (.application "cannot deregister the root Director; use 'cafleet fleet delete' instead")
  let active := fun (m : MemberRow) => m.id == id && m.status == "active"
  if !db.members.any active then return (db, false)
  let members := db.members.map fun m => if active m then { m with status := "deregistered" } else m
  let placements := db.placements.filter (·.member != id)
  return ({ db with members, placements }, true)

def deleteFleet (db : Rows) (id : Int) (stamp : String) : Except Error (Rows × (Nat × Option Int)) := do
  let fleet ← requireFleet db id
  let bound := fun (session : Storage.DirectorSession) => session.fleet == some id
  let (messages, retired) ← if db.sessions.countP bound == 1 then
    (Queue.retire db.messages fleet.director none).mapError .queue
    else pure (db.messages, none)
  let sessions := db.sessions.map fun session => if bound session then
    { session with fleet := none, sample := none } else session
  let fleets := db.fleets.map fun f => if f.id == id && f.deletedAt.isNone then
    { f with deletedAt := some stamp } else f
  let inFleet := fun (m : MemberRow) => m.fleet == id
  let active := fun m => inFleet m && m.status == "active"
  let deregistered := db.members.countP active
  let members := db.members.map fun m => if active m then { m with status := "deregistered" } else m
  let placements := db.placements.filter fun p => !(db.members.any fun m => inFleet m && m.id == p.member)
  return ({ db with fleets, members, placements, sessions, messages }, (deregistered, retired))

structure FleetSummary where
  fleet : Fleet
  memberCount : Nat
  deriving DecidableEq, Repr

def listFleets (db : Rows) : Except Error (List FleetSummary) := do
  let live := db.fleets.filter (·.deletedAt.isNone)
  let ordered := live.mergeSort fun a b => b.createdAt < a.createdAt || (b.createdAt == a.createdAt && b.id ≤ a.id)
  ordered.mapM fun row => do
    let fleet ← read (Storage.decodeFleet row)
    let count := db.members.countP (fun m => m.fleet == fleet.id && m.status == "active")
    return ⟨fleet, count⟩

structure MemberRecord where
  member : MemberRow
  status : Storage.MemberStatus
  kind : Storage.MemberKind
  placement : Placement
  deriving DecidableEq, Repr

private def memberRecord (fleet : Fleet) (row : MemberRow) (placement : PlacementRow) : Except Error MemberRecord := do
  let status ← read (Storage.memberStatus row.status)
  let placement ← read (Storage.decodePlacement placement)
  return ⟨row, status, Storage.memberKind fleet.director row.id, placement⟩

def getMember (db : Rows) (id fleetId : Int) : Except Error (Option MemberRecord) := do
  let fleet ← requireLiveFleet db fleetId
  let some member := db.members.find? (fun m => m.id == id && m.fleet == fleetId && m.status == "active") |
    return none
  let some placement := db.placements.find? (·.member == id) | return none
  return some (← memberRecord fleet member placement)

structure MemberActivity where
  member : MemberRecord
  lastSent : Option String
  lastReceived : Option String
  idleSeconds : Option Int
  deriving DecidableEq, Repr

private def maxText (a b : Option String) : Option String :=
  match a, b with
  | none, b => b
  | a, none => a
  | some a, some b => some (if a < b then b else a)

def memberActivity (messages : List MessageRow) (member : MemberRecord) (nowNs : Int) : Except Error MemberActivity := do
  let maximum := fun predicate => (messages.filter predicate).foldl
    (fun latest row => maxText latest (some row.createdAt)) none
  let sent := maximum (·.sender == member.member.id)
  let received := maximum (·.recipient == member.member.id)
  let idle ← match maxText sent received with
    | none => pure none
    | some latest => do
      let timestamp ← read (Storage.parseAgeTimestamp latest)
      pure (some (max 0 (nowNs - timestamp) / 1000000000))
  return ⟨member, sent, received, idle⟩

def listMembers (db : Rows) (id nowNs : Int) : Except Error (List MemberActivity) := do
  let fleet ← requireLiveFleet db id
  let members := (db.members.filter fun m => m.fleet == id && m.status == "active").mergeSort (fun a b => a.id ≤ b.id)
  let joined := members.filterMap fun m => (db.placements.find? (·.member == m.id)).map (m, ·)
  joined.mapM fun (member, placement) => do
    let record ← memberRecord fleet member placement
    memberActivity db.messages record nowNs

attribute [spec_entry] requireFleet requireLiveFleet directorPlacement showMessage send finish
  sendTransaction allocateFleet verifyUnbound registerFleet registerMember publishPlacement deregisterMember
  deleteFleet listFleets getMember memberActivity listMembers rollback_preserves_rows committed_lost_reply_preserves_update

#print axioms rollback_preserves_rows
#print axioms committed_lost_reply_preserves_update

end Broker

attribute [guide_entry] Broker.requireFleet Broker.requireLiveFleet Broker.directorPlacement
  Broker.allocateFleet Broker.verifyUnbound Broker.registerFleet Broker.deleteFleet
  Broker.registerMember Broker.publishPlacement Broker.deregisterMember Broker.getMember
  Broker.memberActivity Broker.listMembers Broker.showMessage Broker.sendTransaction Broker.finish
  Broker.rollback_preserves_rows Broker.committed_lost_reply_preserves_update
