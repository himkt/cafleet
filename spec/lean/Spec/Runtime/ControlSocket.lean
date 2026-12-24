import Spec.ControlFrame

namespace Runtime.ControlSocket

local instance : Repr ByteArray where
  reprPrec bytes _ := repr bytes.data

inductive ConnectOutcome where
  | connected | inProgress | wouldBlock | refused | missing | wrongMode | wrongIdentity
  | failure (cause : String)
  deriving Repr, DecidableEq

inductive WriteOutcome where
  | accepted (count : Nat) | wouldBlock | interrupted
  | failure (cause : String)
  deriving Repr, DecidableEq

inductive ReadOutcome where
  | bytes (data : ByteArray) | eof | wouldBlock | interrupted
  | failure (cause : String)
  deriving Repr, DecidableEq

inductive ClientEvent where
  | connect (outcome : ConnectOutcome)
  | write (outcome : WriteOutcome)
  | read (outcome : ReadOutcome)
  deriving Repr, DecidableEq

structure ClientSample where
  atNs : Nat
  event : ClientEvent
  deriving Repr, DecidableEq

structure ClientReply where
  frame : ByteArray
  repliedAt : Nat
  deriving Repr, DecidableEq

structure AdmittedFrame where
  frame : ByteArray
  firstHeaderAt : Nat
  completedAt : Nat
  deriving Repr, DecidableEq

structure IncompleteFrame where
  bytes : ByteArray
  firstHeaderAt : Nat
  deriving Repr, DecidableEq

private def takeFrames (source : ByteArray) (readAt : Nat) :
    Nat → Nat → Nat → Except String (Option IncompleteFrame × List AdmittedFrame)
  | 0, _, _ => .error "control frame decoder exhausted its input"
  | fuel + 1, offset, firstHeaderAt => do
    if offset = source.size then return (none, [])
    let remaining := source.size - offset
    let pending := fun () => some ({ bytes := source.extract offset source.size, firstHeaderAt } : IncompleteFrame)
    if remaining < 4 then return (pending (), [])
    let header := source.extract offset (offset + 4)
    let size := header.data.foldl (fun count byte => count * 256 + byte.toNat) 0
    unless size ≤ ControlFrame.maxBody do throw "control frame exceeds size limit"
    let frameSize := size + 4
    if remaining < frameSize then return (pending (), [])
    let endOfFrame := offset + frameSize
    let (next, admitted) ← takeFrames source readAt fuel endOfFrame readAt
    return (next, ⟨source.extract offset endOfFrame, firstHeaderAt, readAt⟩ :: admitted)

private def readFrames (pending : Option IncompleteFrame) (bytes : ByteArray) (readAt : Nat) :
    Except String (Option IncompleteFrame × List AdmittedFrame) := do
  unless 0 < bytes.size && bytes.size ≤ 4096 do
    throw "control socket read byte count is outside its buffer"
  let source := (pending.map (·.bytes)).getD ByteArray.empty ++ bytes
  let firstHeaderAt := (pending.map (·.firstHeaderAt)).getD readAt
  takeFrames source readAt (source.size / 4 + 1) 0 firstHeaderAt

private def finishRead (pending : Option IncompleteFrame) : Except String Unit :=
  if pending.isNone then .ok () else .error "truncated control frame"

private def socketError (cause : String) : String := "member runtime: " ++ cause

private def connectReady (starting : Bool) : ConnectOutcome → Except String Bool
  | .connected | .inProgress => .ok true
  | .wouldBlock => .ok false
  | .missing =>
    if starting then .ok false else .error (socketError "No such file or directory (os error 2)")
  | .refused =>
    if starting then .ok false else .error (socketError "ECONNREFUSED: Connection refused")
  | .wrongMode => if starting then .ok false else .error "private control socket identity required"
  | .wrongIdentity => .error "private control socket identity required"
  | .failure cause => .error (socketError cause)

private inductive ClientPhase where
  | connecting
  | writing (offset : Nat)
  | reading (pending : Option IncompleteFrame)
  | complete (reply : ClientReply)

private def clientStep (starting : Bool) (requestSize : Nat) (phase : ClientPhase)
    (sample : ClientSample) : Except String ClientPhase := do
  match phase, sample.event with
  | .connecting, .connect outcome =>
    if !(← connectReady starting outcome) then return .connecting
    return if requestSize = 0 then .reading none else .writing 0
  | .writing offset, .write outcome =>
    match outcome with
    | .accepted 0 => throw "control endpoint disconnected during write"
    | .accepted count =>
      let next := offset + count
      unless next ≤ requestSize do throw "control socket accepted more bytes than requested"
      return if next = requestSize then .reading none else .writing next
    | .wouldBlock | .interrupted => return phase
    | .failure cause => throw (socketError cause)
  | .reading pending, .read outcome =>
    match outcome with
    | .eof =>
      finishRead pending
      throw "control endpoint disconnected before reply"
    | .wouldBlock | .interrupted => return phase
    | .failure cause => throw (socketError cause)
    | .bytes bytes =>
      let (partialFrame, frames) ← readFrames pending bytes sample.atNs
      match frames with
      | [] => return .reading partialFrame
      | [reply] =>
        finishRead partialFrame
        return .complete ⟨reply.frame, reply.completedAt⟩
      | _ => throw "unexpected multiple control replies"
  | .complete _, _ => throw "control socket observation follows the complete reply"
  | _, _ => throw "control socket observation is out of phase"

@[spec_entry] def clientExchange (starting : Bool) (request : ByteArray) (deadlineNs : Nat)
    (samples : List ClientSample) : Except String (Option ClientReply) := do
  let mut phase := ClientPhase.connecting
  let mut last := 0
  for sample in samples do
    unless last ≤ sample.atNs do throw "control socket clock moved backwards"
    unless sample.atNs < deadlineNs do throw "operation exceeded its deadline"
    phase ← clientStep starting request.size phase sample
    last := sample.atNs
  match phase with
  | .complete reply => return some reply
  | _ => return none

structure ServerState where
  now : Nat := 0
  pending : Option IncompleteFrame := none
  output : ByteArray := ByteArray.empty
  closed : Bool := false
  deriving Repr, DecidableEq

inductive ServerEvent where
  | poll (atNs : Nat) (read : ReadOutcome) (flush : WriteOutcome)
  | queueReply (frame : ByteArray) (flush : WriteOutcome)
  deriving Repr, DecidableEq

structure ServerOutcome where
  state : ServerState
  admitted : List AdmittedFrame
  diagnostic : Option String
  deriving Repr, DecidableEq

private def flushServer (state : ServerState) (outcome : WriteOutcome) : Except String ServerState := do
  if state.output.isEmpty then return state
  match outcome with
  | .accepted 0 => return { state with closed := true }
  | .accepted count =>
    unless count ≤ state.output.size do throw "control socket accepted more bytes than queued"
    return { state with output := state.output.extract count state.output.size }
  | .wouldBlock | .interrupted => return state
  | .failure cause => throw (socketError cause)

private def readServer (state : ServerState) (read : ReadOutcome) :
    Except String (ServerState × List AdmittedFrame) := do
  match read with
  | .eof =>
    finishRead state.pending
    return ({ state with closed := true }, [])
  | .wouldBlock | .interrupted => return (state, [])
  | .failure cause => throw (socketError cause)
  | .bytes bytes =>
    let (pending, frames) ← readFrames state.pending bytes state.now
    unless frames.length ≤ 16 do throw "too many control requests per tick"
    return ({ state with pending }, frames)

private def serverFailure (state : ServerState) (cause : String) : ServerOutcome :=
  ⟨{ state with closed := true }, [], some cause⟩

@[spec_entry] def serverStep (state : ServerState) (event : ServerEvent) : ServerOutcome :=
  if state.closed then serverFailure state "control client is closed"
  else
    match event with
    | .poll atNs read flush =>
      if atNs < state.now then serverFailure state "control socket clock moved backwards"
      else
        let observed := { state with now := atNs }
        match readServer observed read with
        | .error cause => serverFailure observed cause
        | .ok (next, frames) =>
          match flushServer next flush with
          | .error cause => serverFailure next cause
          | .ok final => ⟨final, frames, none⟩
    | .queueReply frame flush =>
      match ControlFrame.splitFrame frame with
      | .error cause => serverFailure state cause
      | .ok (_, rest) =>
        if !rest.isEmpty then serverFailure state "control reply queue requires exactly one frame"
        else if state.output.size + frame.size > ControlFrame.maxBody + 4 then
          serverFailure state "control reply buffer is full"
        else
          let queued := { state with output := state.output ++ frame }
          match flushServer queued flush with
          | .error cause => serverFailure queued cause
          | .ok final => ⟨final, [], none⟩

end Runtime.ControlSocket
