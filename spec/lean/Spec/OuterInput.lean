import Spec.Guide

namespace OuterInput

private def esc : UInt8 := 0x1b
private def bel : UInt8 := 7
private def pasteStart : List UInt8 := [esc, 91, 50, 48, 48, 126]
private def pasteEnd : List UInt8 := [esc, 91, 50, 48, 49, 126]

inductive Kind where
  | manual
  | paste
  | pointer (motionOnly : Bool)
  | reply
  deriving Repr, DecidableEq

inductive PasteBoundary where
  | start
  | end
  deriving Repr, DecidableEq

structure Resolution where
  kind : Kind
  bytes : List UInt8
  deriving Repr, DecidableEq

private inductive Protocol where
  | ground
  | escape
  | csi (intermediate : Bool)
  | x10
  | stringBody (bellTerminated : Bool)
  | stringEscape
  deriving Inhabited

private inductive Paste where
  | outside
  | opening (matched : Nat)
  | active (closingMatched : Nat)
  deriving Inhabited

private structure Classifier where
  phase : Protocol := .ground
  packet : Array UInt8 := #[]
  paste : Paste := .outside

private def delimiterMatch (delimiter : List UInt8) (matched : Nat) (byte : UInt8) : Nat :=
  if delimiter[matched]? == some byte then matched + 1
  else if byte == esc then 1 else 0

private def Paste.openingStep (matched : Nat) (byte : UInt8) : Paste × Option PasteBoundary :=
  let next := delimiterMatch pasteStart matched byte
  if next == pasteStart.length then (.active 0, some .start)
  else if next == 0 then (.outside, none)
  else (.opening next, none)

private def Paste.step (paste : Paste) (byte : UInt8) : Paste × Option PasteBoundary :=
  match paste with
  | .active matched =>
    let next := delimiterMatch pasteEnd matched byte
    if next == pasteEnd.length then (.outside, some .end) else (.active next, none)
  | .outside => Paste.openingStep 0 byte
  | .opening matched => Paste.openingStep matched byte

private def inRange (byte low high : UInt8) : Bool := low ≤ byte && byte ≤ high

private def decimal (byte : UInt8) : Bool := inRange byte 48 57

private def parameters (bytes : List UInt8) : Option (List Nat) := Id.run do
  let mut groups := []
  let mut value := 0
  let mut present := false
  for byte in bytes do
    if decimal byte then
      value := value * 10 + (byte.toNat - 48)
      present := true
    else if byte == 59 && present then
      groups := value :: groups
      value := 0
      present := false
    else return none
  return if present then some (value :: groups).reverse else none

private def replyCsi (raw : List UInt8) (finalByte : UInt8) : Bool :=
  let (mark, raw) := match raw with
    | 63 :: tail => (some 63, tail)
    | 62 :: tail => (some 62, tail)
    | _ => (none, raw)
  let list := raw.takeWhile (fun byte => !inRange byte 0x20 0x2f)
  let intermediates := raw.drop list.length
  let arity := fun low high =>
    (parameters list).any fun parts => low ≤ parts.length && parts.length ≤ high
  match mark, intermediates, finalByte with
  | none, [], 82 => arity 2 2
  | some 63, [], 82 => arity 2 3
  | none, [], 110 => list == [48] || list == [51]
  | some 63, [], 110 => arity 1 4
  | some 63, [], 99 => arity 1 32
  | some 62, [], 99 => arity 1 4
  | none, [36], 121 | some 63, [36], 121 => arity 2 2
  | none, [], 116 => arity 1 3
  | some 63, [], 117 => arity 1 1
  | none, [], 73 | none, [], 79 => list.isEmpty
  | _, _, _ => false

private inductive Transition where
  | pending (phase : Protocol)
  | complete (kind : Kind)
  | invalid

private def buttonlessMotion (code : UInt8) : Bool := (code &&& (~~~(28 : UInt8))) == 35

private def finishCsi (raw : List UInt8) (finalByte : UInt8) : Transition :=
  if raw.isEmpty && finalByte == 77 then .pending .x10
  else if finalByte == 77 || finalByte == 109 then
    match raw with
    | 60 :: data =>
      match parameters data with
      | some [button, _, _] =>
        .complete (.pointer (finalByte == 77 && button < 256 &&
          buttonlessMotion (UInt8.ofNat button)))
      | _ => .complete .manual
    | _ => .complete .manual
  else .complete (if replyCsi raw finalByte then .reply else .manual)

private def Classifier.transition (c : Classifier) (byte : UInt8) : Transition :=
  match c.phase with
  | .ground => if byte == esc then .pending .escape else .complete .manual
  | .escape =>
    match byte with
    | 91 => .pending (.csi false)
    | 93 | 80 | 95 => .pending (.stringBody (byte == 93))
    | _ => .invalid
  | .csi intermediate =>
    if inRange byte 0x40 0x7e then finishCsi (c.packet.toList.drop 2) byte
    else if c.packet.size >= 66 then .invalid
    else if inRange byte 0x30 0x3f && !intermediate then .pending (.csi false)
    else if inRange byte 0x20 0x2f then .pending (.csi true)
    else .invalid
  | .x10 =>
    if byte < 0x20 then .invalid
    else if size : c.packet.size = 5 then
      .complete (.pointer (buttonlessMotion (c.packet[3]'(by omega) - 0x20)))
    else .pending .x10
  | .stringBody bellTerminated =>
    if inRange byte 0x20 0x7e || 0x80 ≤ byte then
      if c.packet.size < 4098 then .pending (.stringBody bellTerminated) else .invalid
    else if byte == bel && bellTerminated then .complete .reply
    else if byte == esc then .pending .stringEscape
    else .invalid
  | .stringEscape => if byte == 92 then .complete .reply else .invalid

private def Classifier.push (c : Classifier) (byte : UInt8) :
    Classifier × Option Resolution × Option PasteBoundary :=
  let (paste, boundary) := c.paste.step byte
  let packet := c.packet.push byte
  let next := match c.paste with
    | .active _ => Transition.complete .paste
    | _ => c.transition byte
  match next with
  | .pending phase => (⟨phase, packet, paste⟩, none, boundary)
  | .complete kind => (⟨.ground, #[], paste⟩, some ⟨kind, packet.toList⟩, boundary)
  | .invalid =>
    if byte == esc then
      (⟨.escape, #[esc], paste⟩, some ⟨.manual, c.packet.toList⟩, boundary)
    else
      (⟨.ground, #[], paste⟩, some ⟨.manual, packet.toList⟩, boundary)

structure State where
  private classifier : Classifier := {}
  private lastPrefixMs : Option Nat := none
  retained : List UInt8 := []
  outerEof : Bool := false
  humanGeneration : Nat := 0
  pointerGeneration : Nat := 0
  editorGeneration : Nat := 0
  submitKey : List UInt8 := []
  submitPrefix : List UInt8 := []
  submitGeneration : Nat := 0
  pendingSubmits : List (Nat × Nat) := []
  forwardedBytes : Nat := 0
  escapeBoundary : Option Nat := none
  manualOutputBoundary : Option Nat := none
  manualQueued : Bool := false
  verifiedSubmit : Option (Nat × Nat) := none

inductive Event where
  | tick
  | read (bytes : List UInt8)
  | eof
  deriving Repr

structure Observation where
  retained : List UInt8 := []
  resolved : List Resolution := []
  boundaries : List PasteBoundary := []
  pacedBytes : Nat := 0
  eof : Bool := false
  deriving Repr

def hasPendingPrefix (state : State) : Bool := !state.classifier.packet.isEmpty

def pendingBlocker (state : State) : Option String :=
  if hasPendingPrefix state then some "terminal reply pending" else none

def validateQuiescence (state : State) : Except String Unit :=
  if hasPendingPrefix state || state.outerEof || !state.retained.isEmpty then
    .error "input transport is no longer quiescent"
  else .ok ()

private def longestPrefixSuffix (keys : List (List UInt8)) (candidate : List UInt8) : List UInt8 :=
  if keys.any (candidate.isPrefixOf ·) then candidate
  else match candidate with
    | [] => []
    | _ :: tail => longestPrefixSuffix keys tail

private def submitKeys (key : List UInt8) : List (List UInt8) :=
  if key == [13] then
    [key, [esc, 91, 49, 51, 117], [esc, 91, 49, 51, 59, 49, 117],
      [esc, 91, 50, 55, 59, 49, 59, 49, 51, 126]]
  else [key]

private def observeSubmit (state : State) (bytes : List UInt8) : State := Id.run do
  if state.submitKey.isEmpty then return state
  let keys := submitKeys state.submitKey
  let mut keyPrefix := state.submitPrefix
  let mut generation := state.submitGeneration
  for byte in bytes do
    keyPrefix := longestPrefixSuffix keys (keyPrefix ++ [byte])
    if keys.contains keyPrefix then
      generation := generation + 1
      keyPrefix := []
  return { state with submitPrefix := keyPrefix, submitGeneration := generation }

private structure Counts where
  human : Nat := 0
  pointer : Nat := 0
  pointerAction : Bool := false

private def Counts.add (counts : Counts) (resolution : Resolution) : Counts :=
  match resolution.kind with
  | .manual | .paste => { counts with human := counts.human + resolution.bytes.length }
  | .pointer motionOnly => { counts with
      pointer := counts.pointer + resolution.bytes.length
      pointerAction := counts.pointerAction || !motionOnly }
  | .reply => counts

private def Counts.affectsEditor (counts : Counts) : Bool :=
  counts.human > 0 || counts.pointerAction

private def updateGenerations (state : State) (counts : Counts) (screenSeq : Nat) : State :=
  { state with
    humanGeneration := state.humanGeneration + counts.human
    pointerGeneration := state.pointerGeneration + counts.pointer
    editorGeneration := state.editorGeneration + (if counts.affectsEditor then 1 else 0)
    manualOutputBoundary := if counts.affectsEditor then some screenSeq else state.manualOutputBoundary }

private def flush (state : State) (screenSeq : Nat) : State × List Resolution :=
  let bytes := state.classifier.packet.toList
  let state := { state with
    classifier := { state.classifier with phase := .ground, packet := #[] }
    lastPrefixMs := none }
  if bytes.isEmpty then (state, [])
  else
    let state := observeSubmit state bytes
    let state := updateGenerations state { human := bytes.length } screenSeq
    let state := if bytes == [esc] then
      if state.retained.isEmpty then { state with manualOutputBoundary := state.escapeBoundary }
      else { state with manualQueued := true }
    else state
    (state, [⟨.manual, bytes⟩])

def prefixTimeoutMs : Nat := 100

private def expire (state : State) (nowMs screenSeq : Nat) : State × List Resolution :=
  if state.lastPrefixMs.any (fun last => last + prefixTimeoutMs ≤ nowMs) then flush state screenSeq
  else (state, [])

private def retain (initial : State) (bytes : List UInt8) (nowMs screenSeq : Nat) :
    State × Observation := Id.run do
  if bytes.isEmpty then return (initial, {})
  let mut state := initial
  let mut counts : Counts := {}
  let mut reversed : List Resolution := []
  let mut boundaries : List PasteBoundary := []
  let mut submits : List (Nat × Nat) := []
  let mut endOffset := initial.forwardedBytes + initial.retained.length
  for byte in bytes do
    endOffset := endOffset + 1
    let (classifier, resolution, boundary) := state.classifier.push byte
    state := { state with classifier }
    if let some boundary := boundary then boundaries := boundary :: boundaries
    let pasteStarted := boundary == some .start
    if pasteStarted then state := { state with submitPrefix := [] }
    if let some resolution := resolution then
      counts := counts.add resolution
      reversed := resolution :: reversed
      if resolution.kind == .manual && !pasteStarted then
        let previous := state.submitGeneration
        state := observeSubmit state resolution.bytes
        if previous != state.submitGeneration then
          submits := (endOffset, state.submitGeneration) :: submits
  state := updateGenerations state counts screenSeq
  state := { state with
    lastPrefixMs := if hasPendingPrefix state then some nowMs else none
    retained := initial.retained ++ bytes
    pendingSubmits := initial.pendingSubmits ++ submits.reverse
    manualQueued := initial.manualQueued || counts.affectsEditor }
  return (state, ⟨bytes, reversed.reverse, boundaries.reverse, bytes.length, false⟩)

def step (state : State) (nowMs : Nat) (event : Event) (screenSeq : Nat) :
    State × Observation :=
  match event with
  | .eof =>
    let (state, resolved) := flush state screenSeq
    ({ state with outerEof := true }, { resolved, eof := true })
  | .tick =>
    let (state, resolved) := expire state nowMs screenSeq
    (state, { resolved })
  | .read bytes =>
    let (state, expired) := expire state nowMs screenSeq
    let (state, observed) := retain state bytes nowMs screenSeq
    (state, { observed with resolved := expired ++ observed.resolved })

def forward (state : State) (written screenSeq : Nat) (verifiedChat : Bool) :
    Except String State := do
  if written > state.retained.length then throw "outer input write exceeds retained bytes"
  let remaining := state.retained.drop written
  let forwardedBytes := state.forwardedBytes + written
  let (sent, pending) := state.pendingSubmits.span (fun entry => entry.1 ≤ forwardedBytes)
  let verifiedSubmit := if verifiedChat then
    match sent.getLast? with
    | some (_, submit) => some (submit, screenSeq)
    | none => state.verifiedSubmit
  else state.verifiedSubmit
  let escapeBoundary := if written == 0 then state.escapeBoundary
    else if remaining.isEmpty && state.retained.getLast? == some esc then some screenSeq
    else none
  let manualDrained := state.manualQueued && remaining.isEmpty
  return { state with
    retained := remaining
    forwardedBytes
    pendingSubmits := pending
    verifiedSubmit
    escapeBoundary
    manualQueued := state.manualQueued && !manualDrained
    manualOutputBoundary := if manualDrained then some screenSeq else state.manualOutputBoundary }

def manualPending (state : State) (childOutputSeq : Nat) : Bool :=
  let escapeResolved := (state.submitPrefix == [] || state.submitPrefix == [esc]) &&
    state.escapeBoundary.any (fun boundary => boundary < childOutputSeq)
  let pasteBlocks := match state.classifier.paste with
    | .active _ => true
    | .opening 1 => !escapeResolved
    | .opening _ => true
    | .outside => !state.submitPrefix.isEmpty
  state.outerEof || !state.retained.isEmpty || hasPendingPrefix state || pasteBlocks

def configureSubmit (state : State) (key : List UInt8) : Except String State :=
  if key.isEmpty then .error "preview submit key must be nonempty"
  else if !state.submitKey.isEmpty then .error "preview submit key is already configured"
  else .ok { state with submitKey := key }

inductive Consumer where
  | ordinary
  | verified
  | permission
  | press
  deriving DecidableEq

def generationsMatch (consumer : Consumer) (proof current : State) : Bool :=
  proof.humanGeneration == current.humanGeneration &&
    (match consumer with
     | .verified | .permission => proof.pointerGeneration == current.pointerGeneration
     | .ordinary | .press => true)

def writeGenerationsMatch (consumer : Consumer) (positiveWrite : Bool) (proof current : State) : Bool :=
  if consumer == .ordinary && positiveWrite then true else generationsMatch consumer proof current

attribute [spec_entry] step hasPendingPrefix prefixTimeoutMs pendingBlocker validateQuiescence
  forward manualPending configureSubmit generationsMatch writeGenerationsMatch

end OuterInput

attribute [guide_entry] OuterInput.step OuterInput.hasPendingPrefix OuterInput.prefixTimeoutMs
  OuterInput.pendingBlocker OuterInput.validateQuiescence OuterInput.forward
