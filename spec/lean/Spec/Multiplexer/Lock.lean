import Spec.Digest

namespace Multiplexer.Lock

inductive Scope where
  | pane (backend session paneId : String)
  | fleet (fleetId : Int)
  deriving BEq, Repr

def Scope.identity : Scope → ByteArray
  | .pane backend session paneId => (backend ++ "\x00" ++ session ++ "\x00" ++ paneId).toUTF8
  | .fleet fleetId => (toString fleetId).toUTF8

def Scope.label : Scope → String
  | .pane .. => "pane input"
  | .fleet .. => "pane layout"

structure Path where
  directory : String
  filename : String
  deriving BEq, Repr

def path (scope : Scope) (canonical : Except String String) : Except String Path := do
  let (suffix, purpose) := match scope with
    | .pane .. => (".pane-locks", "input")
    | .fleet .. => (".layout-locks", "layout")
  let database ← canonical.mapError fun cause => s!"cannot resolve database {purpose}-lock identity: {cause}"
  let directory := database ++ suffix
  let digest ← Digest.sha256 scope.identity
  return ⟨directory, directory ++ "/" ++ digest ++ ".lock"⟩

structure FileIdentity where
  device : Nat
  inode : Nat
  regular : Bool
  symlink : Bool
  deriving BEq, Repr

structure OpenFlags where
  read : Bool := true
  write : Bool := true
  create : Bool := true
  truncate : Bool := false
  mode : Nat := 0o600
  exclusive : Bool := true
  nonblocking : Bool := true
  deriving BEq, Repr

def openFlags : OpenFlags := {}

inductive Attempt where
  | directoryFailed (cause : String)
  | openFailed (cause : String)
  | flockFailed (cause : String)
  | busy
  | held (descriptor : Nat)
  deriving BEq, Repr

def checkAttempt (scope : Scope) (path : Path) (attempt : Attempt) : Except String (Option Nat) :=
  match attempt with
  | .directoryFailed cause => .error s!"cannot create {scope.label}-lock directory {path.directory}: {cause}"
  | .openFailed cause => .error s!"cannot open {scope.label} lock {path.filename}: {cause}"
  | .flockFailed cause => .error s!"cannot lock {scope.label} {path.filename}: {cause}"
  | .busy => .ok none
  | .held descriptor => .ok (some descriptor)

def checkBinding (held desired : Path) (descriptor named : Except String FileIdentity) :
    Except String Unit := do
  unless held == desired do throw "held pane lock binding mismatch"
  let descriptor ← descriptor
  let named ← named
  unless named.regular && !named.symlink && descriptor.device == named.device &&
      descriptor.inode == named.inode do
    throw "held pane lock pathname identity mismatch"

def releaseFailure (path : Path) (cause : String) : String :=
  s!"cannot release pane input {path.filename}: {cause}"

def memberError (member : Int) (cause : String) : String :=
  s!"member {member} pane input: {cause}"

inductive Holder where
  | deletion | wrappedClient | explicitKey | activeRunner | queuedRunner | notification | layout
  deriving BEq, Repr

inductive BusyDecision where
  | deferWrite
  | retryAt (monotonicMs : Nat)
  | retryNextTurn
  | failWriter
  deriving BEq, Repr

def waitBound (holder : Holder) (now deadline : Nat) : Nat :=
  match holder with
  | .explicitKey => deadline - 1000
  | .layout => now + 60000
  | _ => deadline

def onBusy (holder : Holder) (now bound : Nat) : BusyDecision :=
  if holder == .notification then .deferWrite
  else if now ≥ bound then .failWriter
  else match holder with
    | .activeRunner => .retryNextTurn
    | .queuedRunner => .retryAt (min bound (now + 100))
    | _ => .retryAt (min bound (now + 50))

structure DeleteLock where
  path : Path
  memberId : Int
  scope : Scope
  deriving BEq, Repr

def deletionLockOrder (candidates : List DeleteLock) : List DeleteLock :=
  let ordered := candidates.mergeSort fun a b =>
    a.path.filename < b.path.filename || (a.path.filename == b.path.filename && a.memberId ≤ b.memberId)
  (ordered.foldl (fun selected next =>
    if selected.head?.any (fun previous => previous.path.filename == next.path.filename)
    then selected else next :: selected) []).reverse

def deletionDeadline (original start finish : Nat) : Nat := original + (finish - start)

inductive Signal where
  | int | term | hup | kill
  deriving BEq, Repr

structure SignalMask where
  depth : Nat
  pending : List Signal
  deriving BEq, Repr

def enterSpan (mask : SignalMask) (host : Except String Unit) : Except String SignalMask :=
  host.map (fun _ => { mask with depth := mask.depth + 1 }) |>.mapError
    (fun cause => s!"cannot defer termination signals: {cause}")

def deliverSignal (mask : SignalMask) (signal : Signal) : SignalMask × List Signal :=
  if mask.depth == 0 || signal == .kill then (mask, [signal])
  else ({ mask with pending := (mask.pending ++ [signal]).eraseDups }, [])

def leaveSpan (mask : SignalMask) : Except String (SignalMask × List Signal) :=
  match mask.depth with
  | 0 => .error "termination span underflow"
  | 1 => .ok (⟨0, []⟩, mask.pending)
  | depth + 2 => .ok ({ mask with depth := depth + 1 }, [])

attribute [spec_entry] path openFlags checkAttempt checkBinding releaseFailure memberError
  waitBound onBusy deletionLockOrder deletionDeadline enterSpan deliverSignal leaveSpan

end Multiplexer.Lock

attribute [guide_entry] Multiplexer.Lock.path Multiplexer.Lock.openFlags
  Multiplexer.Lock.checkAttempt Multiplexer.Lock.checkBinding Multiplexer.Lock.releaseFailure
  Multiplexer.Lock.memberError Multiplexer.Lock.waitBound Multiplexer.Lock.enterSpan
  Multiplexer.Lock.deliverSignal Multiplexer.Lock.leaveSpan
