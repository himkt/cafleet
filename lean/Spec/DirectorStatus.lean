import Spec.Lifecycle
import Spec.Multiplexer.Reply
import Spec.Storage

namespace DirectorStatus

inductive DeliveryState where
  | ready | held | unavailable
  deriving BEq, DecidableEq, Repr

def DeliveryState.text : DeliveryState → String
  | .ready => "ready" | .held => "held" | .unavailable => "unavailable"

structure Delivery where
  state : DeliveryState
  reason : String
  message : Option Int
  deriving BEq, DecidableEq, Repr

def validateDelivery (delivery : Delivery) : Except String Delivery := do
  let exceptional := ["accounting_pending", "fenced"].contains delivery.reason
  let expected ← match delivery.reason with
    | "ready" => pure DeliveryState.ready
    | "fenced" | "storage_unavailable" => pure .unavailable
    | "accounting_pending" | "pane_busy" | "draining" | "composer_too_small" |
      "paste_disabled" | "waiting_for_clear" | "composer_busy" => pure .held
    | _ => throw "invalid Director delivery state and reason"
  unless delivery.state == expected do
    throw (if exceptional then "Director delivery state and reason disagree" else
      "invalid Director delivery state and reason")
  if exceptional && !(delivery.message.any (· > 0)) then
    throw "exceptional Director delivery requires a positive message ID"
  return delivery

structure Facts where
  pending : Option Int := none
  fenced : Option Int := none
  storageAvailable : Bool := true
  paneBusy : Bool := false
  draining : Bool := false
  eligibleChat : Bool := false
  occupied : Option Int := none
  nextFits : Bool := true
  pasteDisabled : Bool := false
  preview : Option Int := none

def determine (facts : Facts) : Except String Delivery :=
  validateDelivery <|
    if let some id := facts.pending then ⟨.held, "accounting_pending", some id⟩
    else if let some id := facts.fenced then ⟨.unavailable, "fenced", some id⟩
    else if !facts.storageAvailable then ⟨.unavailable, "storage_unavailable", facts.preview⟩
    else if facts.paneBusy then ⟨.held, "pane_busy", facts.preview⟩
    else if facts.draining then ⟨.held, "draining", facts.preview⟩
    else if facts.eligibleChat && facts.occupied.isNone then
      if facts.nextFits then ⟨.ready, "ready", facts.preview⟩
      else ⟨.held, "composer_too_small", facts.preview⟩
    else if facts.pasteDisabled then ⟨.held, "paste_disabled", facts.preview⟩
    else if facts.occupied.isSome then ⟨.held, "waiting_for_clear", facts.occupied⟩
    else ⟨.held, "composer_busy", facts.preview⟩

structure Identity where
  database : Lifecycle.DatabaseIdentity
  session : String
  runner : Lifecycle.ProcessIdentity
  native : Lifecycle.ProcessIdentity
  fleet : Int
  director : Int
  deriving DecidableEq, Repr

structure Size where
  rows : Nat
  columns : Nat
  deriving BEq, DecidableEq, Repr

structure Sample where
  observedAt : String
  size : Size
  minimum : Option Size
  delivery : Delivery
  lastUncertain : Option (Int × String)
  deriving BEq, DecidableEq, Repr

inductive Source where
  | live | sampled
  deriving BEq, Repr

structure Projection where
  delivery : Option (Source × Delivery)
  geometry : Option (Size × Size)
  lastUncertain : Option (Int × String)
  deriving BEq, Repr

def freshAt (nowNs : Int) (observedAt : String) : Except Storage.Error Bool := do
  let observed ← Storage.parseAgeTimestamp observedAt
  return observed ≤ nowNs && nowNs - observed ≤ 5000000000

def fresh (nowNs : Int) (sample : Sample) : Except Storage.Error Bool :=
  freshAt nowNs sample.observedAt

theorem freshAt_inclusive (now : Int) (stamp : String)
    (h : Storage.parseAgeTimestamp stamp = .ok (now - 5000000000)) :
    freshAt now stamp = .ok true := by
  unfold freshAt
  rw [h]
  change Except.ok (decide (now - 5000000000 ≤ now) &&
    decide (now - (now - 5000000000) ≤ 5000000000)) = Except.ok true
  have chronological : now - 5000000000 ≤ now := by omega
  have withinWindow : now - (now - 5000000000) ≤ 5000000000 := by omega
  simp [chronological, withinWindow]

def selectEvidence (nowNs : Int) (verified : Bool) (live : Except String Delivery)
    (sample : Option Sample) : Except Storage.Error Projection := do
  if !verified then return ⟨none, none, none⟩ else
    let recent ← match sample with
      | none => pure none
      | some value => if ← fresh nowNs value then pure (some value) else pure none
    let current := match live.bind validateDelivery with
      | .ok delivery => some (Source.live, delivery)
      | .error _ => recent.bind fun value =>
        (validateDelivery value.delivery).toOption.map (Source.sampled, ·)
    return ⟨current, recent.bind (fun value => value.minimum.map (value.size, ·)),
      recent.bind (·.lastUncertain)⟩

private def integer (n : Int) : Wire.Value := .num ⟨n, 0⟩

private def identityValue (identity : Identity) : Wire.Value :=
  let db := identity.database
  .obj [("database_identity", .obj [("canonical_path", .str db.canonicalPath),
      ("instance_id", .str db.instanceId), ("device", integer db.file.device.toNat),
      ("inode", integer db.file.inode.toNat)]),
    ("session_id", .str identity.session), ("runner_pid", integer identity.runner.pid),
    ("runner_start_identity", .str identity.runner.started), ("native_pid", integer identity.native.pid),
    ("native_start_identity", .str identity.native.started), ("fleet_id", integer identity.fleet),
    ("director_id", integer identity.director)]

private def requestFields (identity : Identity) : List (String × Wire.Value) :=
  [("op", .str "message_delivery_status"), ("identity", identityValue identity)]

private def header (length : Nat) : ByteArray :=
  ⟨((List.range 4).reverse.map fun index => (length / 256 ^ index % 256).toUInt8).toArray⟩

def frame (value : Wire.Value) : Except String ByteArray := do
  let body := (← Wire.encode value).toUTF8
  unless 1 ≤ body.size && body.size ≤ 8192 do throw "Director status frame length is invalid"
  return header body.size ++ body

def request (identity : Identity) : Except String ByteArray := frame (.obj (requestFields identity))

def reply (identity : Identity) (delivery : Delivery) : Except String ByteArray := do
  let delivery ← validateDelivery delivery
  frame (.obj (requestFields identity ++ [
    ("delivery_state", .str delivery.state.text), ("reason", .str delivery.reason),
    ("message_id", delivery.message.map integer |>.getD .null)]))

inductive Framing where
  | incomplete | complete (value : Wire.Value)
  deriving Repr

private def checkWireNumbers (raw : String) : Except String Unit := do
  let some value := Multiplexer.Reply.parse raw | throw "invalid Director status JSON"
  for key in ["runner_pid", "native_pid", "fleet_id", "director_id"] do
    if let some field := value.path ["identity", key] then
      unless field.int64.isSome do throw s!"invalid Director status identity {key}"
  for key in ["device", "inode"] do
    if let some field := value.path ["identity", "database_identity", key] then
      match field with
      | .number lexeme =>
        unless lexeme.toNat?.any (· < 2 ^ 64) do throw s!"invalid Director database identity {key}"
      | _ => throw s!"invalid Director database identity {key}"
  if let some field := value.field "message_id" then
    match field with
    | .null => pure ()
    | _ => unless field.int64.isSome do throw "invalid Director delivery message ID"

def decodeFrame (bytes : ByteArray) : Except String Framing := do
  if bytes.size < 4 then return .incomplete
  let length := (bytes.data.toList.take 4).foldl (fun n byte => n * 256 + byte.toNat) 0
  unless 1 ≤ length && length ≤ 8192 do throw "Director status frame length is invalid"
  if bytes.size < 4 + length then return .incomplete
  if bytes.size > 4 + length then throw "unexpected multiple Director status frames"
  let text ← Wire.decodeUtf8 (bytes.extract 4 bytes.size)
  let stored ← Wire.parseOrdered text
  checkWireNumbers text
  return .complete stored

private def fields (value : Wire.Value) (required : List String) :
    Except String (List (String × Wire.Value)) :=
  match value with
  | .obj fields =>
    if fields.length == required.length && required.all (fun key => (fields.lookup key).isSome)
    then .ok fields else .error "unexpected Director status object fields"
  | _ => .error "Director status object required"

private def field (key : String) (all : List (String × Wire.Value)) : Except String Wire.Value :=
  match all.lookup key with
  | some value => .ok value
  | none => .error s!"Director status field {key} is absent"

private def verifyEnvelope (identity : Identity) (all : List (String × Wire.Value)) :
    Except String Unit := do
  let .str "message_delivery_status" ← field "op" all | throw "unsupported Director status operation"
  let actual ← Wire.canonical (← field "identity" all)
  let expected ← Wire.canonical (identityValue identity)
  unless actual == expected do throw "Director status identity mismatch"

def decodeReply (identity : Identity) (value : Wire.Value) : Except String Delivery := do
  let all ← fields value ["op", "identity", "delivery_state", "reason", "message_id"]
  verifyEnvelope identity all
  let .str state ← field "delivery_state" all | throw "invalid Director delivery state"
  let state ← match state with
    | "ready" => pure DeliveryState.ready
    | "held" => pure .held
    | "unavailable" => pure .unavailable
    | _ => throw "invalid Director delivery state"
  let .str reason ← field "reason" all | throw "invalid Director delivery reason"
  let id ← match ← field "message_id" all with
    | .null => pure none
    | .num ⟨mantissa, 0⟩ =>
      if -(2 ^ 63 : Int) ≤ mantissa && mantissa < 2 ^ 63 then pure (some mantissa)
      else throw "invalid Director delivery message ID"
    | _ => throw "invalid Director delivery message ID"
  validateDelivery ⟨state, reason, id⟩

structure Metadata where
  kind : String
  symlink : Bool
  owner : Nat
  mode : Nat
  file : Lifecycle.FileIdentity
  deriving DecidableEq, Repr

private def privateFile (kind : String) (owner mode : Nat) (metadata : Metadata) : Bool :=
  !metadata.symlink && metadata.kind == kind && metadata.owner == owner && metadata.mode == mode

structure NamespaceEvidence where
  base : Metadata
  directory : Metadata
  manifest : Metadata
  manifestBytes : ByteArray

def namespacePath (platform : Lifecycle.HostPlatform) (binding : Identity) : Except String String := do
  if binding.fleet ≤ 0 then throw "Director status fleet ID must be positive"
  let paths ← Lifecycle.runtimePaths binding.database 1
  let path := paths.namespaceDir ++ s!"/d-{binding.fleet}.sock"
  Lifecycle.validateSocketPath platform path
  return path

def validateNamespace (uid : Nat) (binding : Identity) (evidence : NamespaceEvidence) :
    Except String Unit := do
  unless privateFile "directory" uid 0o700 evidence.base &&
      privateFile "directory" uid 0o700 evidence.directory &&
      privateFile "regular" uid 0o600 evidence.manifest do
    throw "private Director status namespace required"
  let actual ← Wire.canonical (← Wire.parseOrdered (← Wire.decodeUtf8 evidence.manifestBytes))
  let expected ← Lifecycle.databaseIdentityPreimage binding.database
  unless actual == expected do throw "runtime namespace identity collision"

def validateSocket (uid : Nat) (created observed : Metadata) : Except String Unit := do
  unless privateFile "socket" uid 0o600 observed && !created.symlink && created.kind == "socket" &&
      created.owner == uid && observed.file == created.file do
    throw "Director status socket changed during bind"

def mayUnlink (uid : Nat) (owned : Lifecycle.FileIdentity) (observed : Option Metadata) : Bool :=
  observed.any fun value =>
    !value.symlink && value.kind == "socket" && value.owner == uid && value.file == owned

structure Packet where
  atMs : Nat
  bytes : ByteArray

def probe (platform : Lifecycle.HostPlatform) (uid started : Nat) (identity : Identity)
    (namespaceEvidence : NamespaceEvidence) (connect : Except String Nat) (packets : List Packet) :
    Except String Delivery := do
  validateNamespace uid identity namespaceEvidence
  let _ ← namespacePath platform identity
  let connected ← connect
  unless started ≤ connected && connected < started + 150 do throw "Director status client deadline expired"
  let mut body := ByteArray.empty
  let mut previous := connected
  for (packet, index) in packets.zipIdx do
    unless previous ≤ packet.atMs && packet.atMs < started + 150 do
      throw "Director status client deadline expired"
    previous := packet.atMs
    body := body ++ packet.bytes
    if let .complete value ← decodeFrame body then
      unless index + 1 == packets.length do throw "unexpected multiple Director status frames"
      return ← decodeReply identity value
  throw "incomplete Director status reply"

structure Publication where
  database : Except String Lifecycle.DatabaseIdentity
  session : String
  fleet : Int
  changed : Except String Nat
  finishedAt : Nat

structure Publisher where
  next : Nat := 0
  durable : Option Sample := none
  pendingUncertainty : Option Int := none

local instance : Repr ByteArray where
  reprPrec bytes precedence := reprPrec bytes.data precedence

inductive Effect where
  | readBinding (deadline : Nat)
  | finishBindingRead
  | disarmEnter (message : Int)
  | updateSample (session : String) (fleet : Int) (deadline : Nat) (sample : Sample)
  | commitSample
  | initializeNamespace (path : String)
  | publishManifest (path : String) (bytes : ByteArray)
  | tryListen (path : String)
  | closeListener (path : String)
  | unlinkListener (path : String)
  | accept
  | configure (client : Nat)
  | read (client limit : Nat)
  | write (client : Nat) (bytes : ByteArray)
  | close (client : Nat)
  deriving BEq, DecidableEq, Repr

def publish (publisher : Publisher) (binding : Option Identity) (verified : Bool)
    (now : Nat) (wallTime : String) (size : Size) (minimum : Option Size) (delivery : Delivery)
    (uncertain : Option Int) (host : Option Publication) : Except String (Publisher × List Effect) := do
  let pending := uncertain.orElse fun _ => publisher.pendingUncertainty
  let publisher := { publisher with pendingUncertainty := pending }
  let some binding := binding | return (publisher, [])
  if !verified || now < publisher.next then return (publisher, [])
  let some host := host | throw "missing due Director sample publication observation"
  let publisher := { publisher with next := now + 1000 }
  let last := (pending.map (·, wallTime)).orElse fun _ => publisher.durable.bind (·.lastUncertain)
  let sample : Sample := ⟨wallTime, size, minimum, delivery, last⟩
  let deadline := now + 200
  let attempt := Effect.updateSample binding.session binding.fleet deadline sample
  if size.rows == 0 || size.columns == 0 ||
      minimum.any (fun value => value.rows == 0 || value.columns == 0) then
    return (publisher, [attempt])
  if host.database.toOption != some binding.database || host.session != binding.session ||
      host.fleet != binding.fleet || host.changed.toOption != some 1 ||
      host.finishedAt < now || host.finishedAt ≥ deadline then return (publisher, [attempt])
  return ({ publisher with durable := some sample, pendingUncertainty := none }, [attempt, .commitSample])

inductive Phase where
  | reading (bytes : ByteArray)
  | writing (bytes : ByteArray) (offset : Nat)

structure Client where
  id : Nat
  deadline : Nat
  phase : Phase

inductive Io where
  | bytes (bytes : ByteArray)
  | written (count : Nat)
  | eof | wouldBlock | interrupted | failed

inductive Accept where
  | idle | error
  | peer (id : Nat) (nonblocking : Bool)

structure Listener where
  binding : Identity
  path : String
  file : Lifecycle.FileIdentity
  clients : List Client

def service (listener : Listener) (now : Nat) (delivery : Delivery) (accepted : Accept)
    (io : List (Nat × Io)) : Except String (Listener × List Effect) := do
  let (expired, live) := listener.clients.partition (fun client => client.deadline ≤ now)
  let mut effects := (expired.map fun client => Effect.close client.id) ++ [.accept]
  let mut clients := live
  if let .peer id nonblocking := accepted then
    if clients.any (·.id == id) then throw "duplicate live Director client ID"
    if clients.length ≥ 4 then
      effects := effects ++ [.close id]
    else
      effects := effects ++ [.configure id]
      if nonblocking then clients := clients ++ [⟨id, now + 100, .reading ByteArray.empty⟩]
      else effects := effects ++ [.close id]
  let mut advancing := []
  unless io.map Prod.fst == clients.map (·.id) do throw "Director client observations do not match scheduled clients"
  for (client, (_, progress)) in clients.zip io do
    let (next, requested) ← match client.phase with
    | .reading previous => do
      let next ← match progress with
        | .wouldBlock | .interrupted => pure (some client)
        | .eof | .failed => pure none
        | .bytes bytes =>
          if bytes.isEmpty || bytes.size > 4096 then throw "invalid Director read observation"
          let buffer := previous ++ bytes
          match decodeFrame buffer with
          | .ok .incomplete => pure (some { client with phase := .reading buffer })
          | .ok (.complete value) =>
            match (fields value ["op", "identity"]).bind (verifyEnvelope listener.binding) with
            | .error _ => pure none
            | .ok () => pure (some { client with phase := .writing (← reply listener.binding delivery) 0 })
          | .error _ => pure none
        | .written _ => throw "write observation for a reading Director client"
      pure (next, Effect.read client.id 4096)
    | .writing bytes offset => do
      let requested := Effect.write client.id (bytes.extract offset bytes.size)
      let next ← match progress with
        | .wouldBlock | .interrupted => pure (some client)
        | .eof | .failed | .written 0 => pure none
        | .bytes _ => throw "read observation for a writing Director client"
        | .written count =>
          if offset + count > bytes.size then throw "Director write count exceeds remaining frame"
          else if offset + count == bytes.size then pure none
          else pure (some { client with phase := .writing bytes (offset + count) })
      pure (next, requested)
    effects := effects ++ [requested]
    if let some client := next then advancing := client :: advancing
    else effects := effects ++ [.close client.id]
  return ({ listener with clients := advancing.reverse }, effects)

inductive BindingObservation where
  | unavailable
  | verified (binding : Option Identity)

structure BindObservation where
  namespaceEvidence : NamespaceEvidence
  manifestAlreadyPresent : Bool
  publisherWon : Bool
  socket : Except String (Metadata × Metadata)

structure State where
  now : Nat := 0
  nextBinding : Nat := 0
  binding : Option Identity := none
  verified : Bool := false
  publisher : Publisher := {}
  listener : Option Listener := none
  stopped : Bool := false

structure Turn where
  now : Nat
  wallTime : String
  facts : Facts
  size : Size
  minimum : Option Size := none
  uncertainty : Option Int := none
  bindingObservation : Option (Nat × BindingObservation) := none
  publication : Option Publication := none
  bind : Option BindObservation := none
  socketAtClose : Option Metadata := none
  accept : Accept := .idle
  clients : List (Nat × Io) := []
  stopping : Bool := false

private def closeListener (uid : Nat) (listener : Listener) (current : Option Metadata) :
    List Effect :=
  (listener.clients.map (fun client => Effect.close client.id)) ++
    [.closeListener listener.path] ++
    (if mayUnlink uid listener.file current then [.unlinkListener listener.path] else [])

def beginTurn (platform : Lifecycle.HostPlatform) (uid : Nat) (state : State) (turn : Turn) :
    Except String (State × List Effect) := do
  if state.stopped || turn.now < state.now then throw "invalid Director status turn time"
  let mut next := { state with now := turn.now }
  let mut effects := []
  if turn.stopping then
    if let some listener := state.listener then
      effects := closeListener uid listener turn.socketAtClose
    return ({ next with listener := none, stopped := true }, effects)
  let regular := turn.now ≥ state.nextBinding
  if regular then
    let some (finished, bindingObservation) := turn.bindingObservation |
      throw "missing due Director binding observation"
    let deadline := turn.now + 200
    unless turn.now ≤ finished do throw "Director binding response preceded its request"
    next := { next with nextBinding := turn.now + 250 }
    effects := effects ++ [.readBinding deadline]
    match bindingObservation with
    | .unavailable => next := { next with verified := false }
    | .verified binding =>
      unless finished < deadline do throw "Director binding response exceeded its deadline"
      effects := effects ++ [.finishBindingRead]
      if binding != state.binding then
        if let some id := turn.facts.occupied then
          effects := effects ++ [.disarmEnter id]
        if let some listener := state.listener then
          effects := effects ++ closeListener uid listener turn.socketAtClose
        let publisher := { state.publisher with durable := none, pendingUncertainty := none }
        next := { next with listener := none, publisher }
      next := { next with binding, verified := true }
  else if turn.bindingObservation.isSome then
    throw "unexpected Director binding observation before its deadline"
  if regular && next.verified && next.listener.isNone then
    if let some binding := next.binding then
      match namespacePath platform binding with
      | .error _ => pure ()
      | .ok path =>
        let some observed := turn.bind | throw "missing due Director status listener observation"
        if observed.manifestAlreadyPresent && observed.publisherWon then
          throw "an existing Director status manifest cannot be newly published"
        let paths ← Lifecycle.runtimePaths binding.database 1
        effects := effects ++ [.initializeNamespace paths.namespaceDir]
        if (validateNamespace uid binding observed.namespaceEvidence).isOk then
          if !observed.manifestAlreadyPresent && observed.publisherWon then
            let manifest ← Lifecycle.databaseIdentityPreimage binding.database
            effects := effects ++ [.publishManifest paths.manifest manifest.toUTF8]
          effects := effects ++ [.tryListen path]
          if let .ok (created, confirmed) := observed.socket then
            if (validateSocket uid created confirmed).isOk then
              next := { next with listener := some ⟨binding, path, created.file, []⟩ }
  return (next, effects)

def finishTurn (state : State) (turn : Turn) : Except String (State × List Effect) := do
  unless state.now == turn.now && state.stopped == turn.stopping do
    throw "Director status finish does not match its begun turn"
  if state.stopped then return (state, [])
  let delivery ← determine { turn.facts with storageAvailable :=
    turn.facts.storageAvailable && state.verified }
  let dueSample := state.binding.isSome && state.verified && turn.now ≥ state.publisher.next
  unless dueSample == turn.publication.isSome do
    throw "Director sample observation does not match the publication deadline"
  let (publisher, effects) ← publish state.publisher state.binding state.verified turn.now
    turn.wallTime turn.size turn.minimum delivery turn.uncertainty turn.publication
  let next := { state with publisher }
  if let some listener := next.listener then
    let (listener, serviced) ← service listener turn.now delivery turn.accept turn.clients
    return ({ next with listener := some listener }, effects ++ serviced)
  unless turn.clients.isEmpty do
    throw "Director status client observations require a live listener"
  match turn.accept with
  | .idle => pure ()
  | _ => throw "Director status accept observation requires a live listener"
  return (next, effects)

def step (platform : Lifecycle.HostPlatform) (uid : Nat) (state : State) (turn : Turn) :
    Except String (State × List Effect) := do
  let (begun, opening) ← beginTurn platform uid state turn
  let (finished, closing) ← finishTurn begun turn
  return (finished, opening ++ closing)

def verifyTrace (platform : Lifecycle.HostPlatform) (uid : Nat) (initial : State)
    (turns : List Turn) (observed : List Effect) : Except String State := do
  let mut state := initial
  let mut remaining := observed
  for (turn, index) in turns.zipIdx do
    let (next, effects) ← (step platform uid state turn).mapError
      (fun cause => s!"Director status turn {index + 1}: {cause}")
    unless remaining.take effects.length == effects do
      throw s!"Director status turn {index + 1}: missing, unexpected or reordered effect"
    remaining := remaining.drop effects.length
    state := next
  unless remaining.isEmpty do throw "unexpected effects after final Director status turn"
  return state

attribute [spec_entry] validateDelivery determine freshAt freshAt_inclusive fresh selectEvidence frame request reply decodeFrame
  decodeReply namespacePath validateNamespace validateSocket mayUnlink probe publish service beginTurn
  finishTurn step verifyTrace

end DirectorStatus

attribute [guide_entry] DirectorStatus.freshAt DirectorStatus.freshAt_inclusive DirectorStatus.fresh
  DirectorStatus.selectEvidence DirectorStatus.determine
  DirectorStatus.publish DirectorStatus.validateDelivery DirectorStatus.decodeFrame
  DirectorStatus.decodeReply DirectorStatus.validateNamespace DirectorStatus.validateSocket
  DirectorStatus.step
