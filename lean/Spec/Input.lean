import Std
import Spec.Entries

namespace Input

inductive Kind where
  | prompt | exec
  deriving DecidableEq, Repr

-- One immutable identity indexes the whole trace, including the prospective
-- allocation before insertion. Different (run, key) pairs have separate traces.
structure Identity where
  run : Nat
  key : String
  inputId : Nat
  kind : Kind
  digest : String
  createdAt : Int
  target : Nat
  epoch : Nat
  deriving DecidableEq, Repr

inductive Disposition where
  | submitted | notSubmitted | abandonedUncertain
  deriving DecidableEq, Repr

inductive Row where
  | absent | ready | inProgress | accepted | uncertain
  | settled (result : Disposition)
  deriving DecidableEq, Repr

inductive Path where
  | immediate | deferred
  deriving DecidableEq, Repr

inductive QueuePosition where
  | front | back
  deriving DecidableEq, Repr

inductive DeferredAdmissionLookup where
  | unavailable | absent | conflict
  | ready (inputId : Nat)
  deriving DecidableEq, Repr

inductive DeferredAdmissionResolution where
  | retain | discard | fence
  | enqueue (inputId : Nat) (position : QueuePosition)
  deriving DecidableEq, Repr

def resolveDeferredAdmission (position : QueuePosition) :
    DeferredAdmissionLookup → DeferredAdmissionResolution
  | .unavailable => .retain
  | .absent => .discard
  | .conflict => .fence
  | .ready inputId => .enqueue inputId position

inductive Source where
  | ready | inProgress
  deriving DecidableEq, Repr

def Source.row : Source → Row
  | .ready => .ready
  | .inProgress => .inProgress

inductive Change where
  | beginAttempt | restore | settle (fromRow : Source)
  deriving DecidableEq, Repr

def Change.source : Change → Row
  | .beginAttempt => .ready
  | .restore => .inProgress
  | .settle src => src.row

def Change.destination : Change → Row
  | .beginAttempt => .inProgress
  | .restore => .ready
  | .settle _ => .settled .notSubmitted

inductive Progress where
  | zero | unknown | positive (bytes : Nat)

-- The FIFO is projected onto this one key. Only queued, pending begin/restore
-- and active writers retain a payload. A pending settlement retains metadata.
inductive Live where
  | empty | queued | fenced | cached
  | pending (change : Change) (deadline : Nat)
  | armed (path : Path) (deadline : Nat)
  | writing (deadline offset : Nat)
  | stopped (progress : Progress)

structure State where
  row : Row
  live : Live
  owner : Option Nat

def owned (i : Identity) (r : Row) (l : Live) : State := ⟨r, l, some i.epoch⟩

def initial (i : Identity) : State := owned i .absent .empty

-- Input settlement relies on runtime observations at each transition. The current target
-- and epoch are part of the identity revalidated after any storage wait.
structure Check where
  observed : Identity
  now : Nat
  exclusive : Bool
  zeroBytes : Bool
  fifoHead : Bool
  unsuspended : Bool
  eligible : Bool
  paneLocked : Bool
  synchronized : Bool

def Check.excludes (g : Check) (i : Identity) : Prop :=
  g.observed = i ∧ g.exclusive = true

def Check.zero (g : Check) (i : Identity) : Prop :=
  g.excludes i ∧ g.zeroBytes = true

def Check.writable (g : Check) (i : Identity) (deadline : Nat) : Prop :=
  g.excludes i ∧ g.now < deadline ∧ g.unsuspended = true ∧ g.eligible = true

def Check.locked (g : Check) (i : Identity) : Prop :=
  g.excludes i ∧ g.paneLocked = true ∧ g.synchronized = true

inductive BookkeepingFailure where
  | missing | conflicting | permanent

inductive Event where
  | immediateInsert | enqueue | lostInsert (path : Path) (committed : Bool)
  | existing (request : Identity) (result : Row) | conflict (request : Identity)
  | retain (change : Change) | commit (change : Change)
  | rollback (change : Change) | lostAck (change : Change) | lostSource (change : Change)
  | unavailable | fence (observed : Row)
  | confirmBegin | confirmRestore | publish | expire | suspend
  | zeroWrite | firstBytes (bytes : Nat) | unknownWrite | suffix (bytes : Nat)
  | stopImmediate | interrupt | bookkeepingFailed | accepted | uncertain
  | bookkeepingFence (failure : BookkeepingFailure)
  | requeueImmediate | lostRequeue (committed : Bool)
  | reconcile (result : Disposition) | retire | crash | takeover
  | releaseImmediate

def Event.attempts : Event → Nat
  | .firstBytes _ | .unknownWrite => 1
  | _ => 0

def Event.grantsOrWrites : Event → Bool
  | .immediateInsert | .confirmBegin
  | .zeroWrite | .firstBytes _ | .unknownWrite | .suffix _ => true
  | _ => false

def Live.permit : Live → Bool
  | .armed .. | .writing .. => true
  | _ => false

def Live.idle : Live → Bool
  | .pending .. => false
  | l => !l.permit

def Row.openForSettlement : Row → Prop
  | .absent | .settled _ => False
  | _ => True

def Change.due (c : Change) (g : Check) (d : Nat) : Prop :=
  match c with
  | .beginAttempt => g.now < d ∧ g.unsuspended = true
  | .restore => g.now < d
  | .settle _ => True

inductive Step (i : Identity) : State → Event → State → Prop where
  | immediate {g : Check} {d : Nat} (guard : g.writable i d) :
      Step i (initial i) .immediateInsert (owned i .inProgress (.armed .immediate d))
  | enqueue {g : Check} (owner : g.observed = i) :
      Step i (initial i) .enqueue (owned i .ready .queued)
  | lostInsert {g : Check} (owner : g.observed = i) (path : Path) (committed : Bool) :
      Step i (initial i) (.lostInsert path committed)
        (owned i (if committed then match path with
          | .immediate => .inProgress
          | .deferred => .ready
        else .absent) (if committed && path == .deferred then .queued else .empty))
  | existing {s : State} {request : Identity} (same : request = i) (present : s.row ≠ .absent) :
      Step i s (.existing request s.row) s
  | conflict {s : State} {request : Identity} (mismatch : request ≠ i) (present : s.row ≠ .absent) :
      Step i s (.conflict request) s

  | beginAttempt {g : Check} {d : Nat} (head : g.fifoHead = true) (guard : g.writable i d) :
      Step i (owned i .ready .queued) (.retain .beginAttempt)
        (owned i .ready (.pending .beginAttempt d))
  | restore {g : Check} {d : Nat} (proof : g.zero i) (before : g.now < d) :
      Step i (owned i .inProgress (.armed .deferred d)) (.retain .restore)
        (owned i .inProgress (.pending .restore d))
  | requeueImmediate {g : Check} {d : Nat} (proof : g.zero i) :
      Step i (owned i .inProgress (.armed .immediate d)) .requeueImmediate (owned i .ready .queued)
  | lostRequeue {g : Check} {d : Nat} (proof : g.zero i) (committed : Bool) :
      Step i (owned i .inProgress (.armed .immediate d)) (.lostRequeue committed)
        (owned i (if committed then .ready else .inProgress) (if committed then .queued else .empty))
  | cancelQueued {g : Check} (proof : g.zero i) :
      Step i (owned i .ready .queued) (.retain (.settle .ready))
        (owned i .ready (.pending (.settle .ready) g.now))
  | cancelActive {g : Check} {d : Nat} (proof : g.zero i) :
      Step i (owned i .inProgress (.armed .deferred d)) (.retain (.settle .inProgress))
        (owned i .inProgress (.pending (.settle .inProgress) d))

  -- DeferredChange::apply atomically changes only the exact source. Both
  -- ambiguous outcomes retain the handoff until a matching observation.
  | commit {g : Check} {d : Nat} {c : Change} (proof : g.zero i) (due : c.due g d) :
      Step i (owned i c.source (.pending c d)) (.commit c)
        (owned i c.destination (.pending c d))
  | rollback {g : Check} {d : Nat} {c : Change} (proof : g.zero i) (due : c.due g d) :
      Step i (owned i c.source (.pending c d)) (.rollback c)
        (owned i c.source (.pending c d))
  | lostAck {g : Check} {d : Nat} {c : Change} (proof : g.zero i) (due : c.due g d) :
      Step i (owned i c.source (.pending c d)) (.lostAck c)
        (owned i c.destination (.pending c d))
  | lostSource {g : Check} {d : Nat} {c : Change} (proof : g.zero i) (due : c.due g d) :
      Step i (owned i c.source (.pending c d)) (.lostSource c)
        (owned i c.source (.pending c d))
  | unavailable {r : Row} {d : Nat} {c : Change} :
      Step i (owned i r (.pending c d)) .unavailable (owned i r (.pending c d))
  | fence {r : Row} {g : Check} {d : Nat} {c : Change} (observed : Row)
      (mismatch : g.observed ≠ i ∨ (observed ≠ c.source ∧ observed ≠ c.destination)) :
      Step i (owned i r (.pending c d)) (.fence observed) (owned i r .fenced)
  | confirmBegin {g : Check} {d : Nat} (guard : g.writable i d) :
      Step i (owned i .inProgress (.pending .beginAttempt d)) .confirmBegin
        (owned i .inProgress (.armed .deferred d))
  | suspendBegin {g : Check} {d : Nat} (proof : g.zero i) (before : g.now < d)
      (suspended : g.unsuspended = false) :
      Step i (owned i .inProgress (.pending .beginAttempt d)) .suspend
        (owned i .inProgress (.pending .restore d))
  | suspendQueued {g : Check} {d : Nat} (proof : g.zero i) (before : g.now < d)
      (suspended : g.unsuspended = false) :
      Step i (owned i .ready (.pending .beginAttempt d)) .suspend (owned i .ready .queued)
  | confirmRestore {g : Check} {d : Nat} (proof : g.zero i) (before : g.now < d) :
      Step i (owned i .ready (.pending .restore d)) .confirmRestore (owned i .ready .queued)
  | cancelPendingBegin {g : Check} {d : Nat} {src : Source} (proof : g.zero i)
      (exact : src.row = Change.beginAttempt.source ∨ src.row = Change.beginAttempt.destination) :
      Step i (owned i src.row (.pending .beginAttempt d)) (.retain (.settle src))
        (owned i src.row (.pending (.settle src) d))
  | expire {g : Check} {d : Nat} {c : Change} {src : Source}
      (proof : g.zero i) (expired : d ≤ g.now)
      (unresolved : c = .beginAttempt ∨ c = .restore)
      (exact : src.row = c.source ∨ src.row = c.destination) :
      Step i (owned i src.row (.pending c d)) .expire
        (owned i src.row (.pending (.settle src) d))
  | shutdownPending {g : Check} {d : Nat} {c : Change} {src : Source}
      (proof : g.zero i)
      (unresolved : c = .beginAttempt ∨ c = .restore)
      (exact : src.row = c.source ∨ src.row = c.destination) :
      Step i (owned i src.row (.pending c d)) (.retain (.settle src))
        (owned i src.row (.pending (.settle src) d))
  | publish {g : Check} {d : Nat} {src : Source} (owner : g.observed = i) :
      Step i (owned i (.settled .notSubmitted) (.pending (.settle src) d)) .publish
        (owned i (.settled .notSubmitted) .cached)

  | zeroWrite {g : Check} {d : Nat} {p : Path} (guard : g.writable i d)
      (proof : g.zeroBytes = true) :
      Step i (owned i .inProgress (.armed p d)) .zeroWrite (owned i .inProgress (.armed p d))
  | stopImmediate {g : Check} {d : Nat} (proof : g.zero i) :
      Step i (owned i .inProgress (.armed .immediate d)) .stopImmediate
        (owned i .inProgress (.stopped .zero))
  | releaseImmediate {g : Check} (proof : g.zero i) (locked : g.locked i) :
      Step i (owned i .inProgress (.stopped .zero)) .releaseImmediate
        (owned i .ready .empty)
  | firstBytes {g : Check} {d n : Nat} {p : Path} (guard : g.writable i d) (positive : 0 < n) :
      Step i (owned i .inProgress (.armed p d)) (.firstBytes n)
        (owned i .inProgress (.writing d n))
  | unknownWrite {g : Check} {d : Nat} {p : Path} (guard : g.writable i d) :
      Step i (owned i .inProgress (.armed p d)) .unknownWrite
        (owned i .inProgress (.stopped .unknown))
  | suffix {g : Check} {d n : Nat} (guard : g.writable i d) (offset : Nat) (positive : 0 < n) :
      Step i (owned i .inProgress (.writing d offset)) (.suffix n)
        (owned i .inProgress (.writing d (offset + n)))
  | interrupt {d n : Nat} :
      Step i (owned i .inProgress (.writing d n)) .interrupt
        (owned i .inProgress (.stopped (.positive n)))
  | bookkeepingFailed {b : Progress} :
      Step i (owned i .inProgress (.stopped b)) .bookkeepingFailed
        (owned i .inProgress (.stopped b))
  | bookkeepingFence {s : State} (failure : BookkeepingFailure) (inactive : s.live.permit = false) :
      Step i s (.bookkeepingFence failure) { s with live := .fenced }
  | accepted {g : Check} {d n : Nat} (owner : g.observed = i) :
      Step i (owned i .inProgress (.writing d n)) .accepted
        (owned i .accepted (.stopped (.positive n)))
  | uncertain {g : Check} {b : Progress} (owner : g.observed = i) :
      Step i (owned i .inProgress (.stopped b)) .uncertain (owned i .uncertain (.stopped b))

  -- Reconciliation records the durable decision even when the reply is lost.
  | reconcile {r : Row} {l : Live} {g : Check} {a : Disposition}
      (locked : g.locked i) (expected : Row) (matchesRow : r = expected)
      (openRow : expected.openForSettlement) (idle : l.idle = true)
      (queued : r = .ready → g.zeroBytes = true) :
      Step i (owned i r l) (.reconcile a) (owned i (.settled a) .cached)
  | repeatReconcile {s : State} {a : Disposition} (settled : s.row = .settled a) :
      Step i s (.reconcile a) s
  | retire {l : Live} {g : Check} {a : Disposition} (locked : g.locked i)
      (idle : l = .cached ∨ l = .empty) :
      Step i (owned i (.settled a) l) .retire (owned i (.settled a) .empty)
  | crash {s : State} :
      Step i s .crash ⟨s.row, .empty, none⟩
  | takeover {g : Check} (exclusive : g.excludes i) :
      Step i ⟨.ready, .empty, none⟩ .takeover ⟨.settled .notSubmitted, .empty, none⟩

inductive Trace (i : Identity) : State → List Event → State → Prop where
  | nil {s : State} : Trace i s [] s
  | cons {s t u : State} {e : Event} {es : List Event} :
      Step i s e t → Trace i t es u → Trace i s (e :: es) u

variable {i : Identity} {s t u : State} {e : Event} {es : List Event} {a : Disposition}

theorem Trace.append (first : Trace i s left t) (second : Trace i t right u) :
    Trace i s (left ++ right) u := by
  induction first with
  | nil => exact second
  | cons step _ ih => exact .cons step (ih second)

def attempts (events : List Event) := (events.map Event.attempts).sum

theorem attempts_append (left right : List Event) :
    attempts (left ++ right) = attempts left + attempts right := by
  simp [attempts]

-- Possible progress rules out both a fresh insertion and every retained
-- zero-byte route. A writer may still finish its suffix at the saved offset.
def State.spent (s : State) : Prop :=
  s.row ≠ .absent ∧ s.row ≠ .ready ∧
    match s.live with
    | .queued | .pending .. | .armed .. | .stopped .zero => False
    | _ => True

private theorem spentStep (step : Step i s e t) (spent : s.spent) :
    e.attempts = 0 ∧ t.spent := by
  cases step <;> simp_all [State.spent, owned, initial, Event.attempts]

private theorem spentTrace (trace : Trace i s es t) (spent : s.spent) :
    attempts es = 0 := by
  induction trace with
  | nil => rfl
  | cons step _ ih =>
    obtain ⟨zero, next⟩ := spentStep step spent
    change Event.attempts _ + attempts _ = 0
    rw [zero, ih next]

private theorem startStep (step : Step i s e t) :
    e.attempts = 0 ∨ (e.attempts = 1 ∧ t.spent) := by
  cases step <;> simp [Event.attempts, State.spent, owned]

theorem atMostOneAttempt (trace : Trace i (initial i) es t) : attempts es ≤ 1 := by
  generalize initial i = s at trace
  induction trace with
  | nil => exact Nat.zero_le _
  | cons step tail ih =>
    change Event.attempts _ + attempts _ ≤ 1
    rcases startStep step with zero | ⟨one, spent⟩
    · simpa [zero] using ih
    · simp [one, spentTrace tail spent]

private theorem permitStep (step : Step i s e t)
    (safe : s.row = .settled a → s.live.permit = false) :
    t.row = .settled a → t.live.permit = false := by
  cases step <;> simp_all [owned, Live.permit]
  case lostInsert _ _ path committed =>
    cases committed <;> cases path <;> simp
  case lostRequeue _ _ _ committed =>
    cases committed <;> simp

private theorem permitTrace (trace : Trace i s es t)
    (safe : s.row = .settled a → s.live.permit = false) :
    t.row = .settled a → t.live.permit = false := by
  induction trace with
  | nil => exact safe
  | cons step _ ih => exact ih (permitStep step safe)

private theorem sourceOpen (c : Change) : c.source ≠ .settled a := by
  cases c with
  | settle src => cases src <;> intro h <;> cases h
  | _ => intro h; cases h

private theorem settledStep (step : Step i s e t) (settled : s.row = .settled a) :
    t.row = .settled a ∧ e.grantsOrWrites = false := by
  cases step <;> simp_all [owned, initial, sourceOpen, Event.grantsOrWrites, Row.openForSettlement]

theorem settledContinuation {history : List Event} (before : Trace i (initial i) history s)
    (settled : s.row = .settled a) (after : Trace i s es t) :
    t.row = .settled a ∧ t.live.permit = false ∧
      ∀ event ∈ es, event.grantsOrWrites = false := by
  have idle := permitTrace (a := a) before (fun _ => rfl)
  clear before
  induction after with
  | nil => exact ⟨settled, idle settled, by simp⟩
  | cons step _ ih =>
    obtain ⟨next, silent⟩ := settledStep step settled
    obtain ⟨same, free, tail⟩ := ih next (permitStep step idle)
    exact ⟨same, free, List.forall_mem_cons.mpr ⟨silent, tail⟩⟩

private def observation (i : Identity) (now : Nat) (zeroBytes := true) : Check where
  observed := i
  now := now
  exclusive := true
  zeroBytes := zeroBytes
  fifoHead := true
  unsuspended := true
  eligible := true
  paneLocked := true
  synchronized := true

private theorem zero (i : Identity) (now : Nat) : (observation i now).zero i :=
  ⟨⟨rfl, rfl⟩, rfl⟩

private theorem writable (i : Identity) (now : Nat) (before : now < 5) (zeroBytes := true) :
    (observation i now zeroBytes).writable i 5 :=
  ⟨⟨rfl, rfl⟩, before, rfl, rfl⟩

theorem lostImmediateAck (i : Identity) :
    let events : List Event := [.lostInsert .immediate true, .existing i .inProgress]
    Trace i (initial i) events (owned i .inProgress .empty) ∧ attempts events = 0 := by
  refine ⟨.cons (.lostInsert (g := observation i 0) rfl .immediate true) ?_, rfl⟩
  exact .cons (.existing rfl (by intro h; cases h)) .nil

def beginLost : List Event :=
  [.enqueue, .retain .beginAttempt, .lostAck .beginAttempt, .unavailable]

private theorem afterBeginLost (i : Identity) {rest : List Event}
    (tail : Trace i (owned i .inProgress (.pending .beginAttempt 5)) rest t) :
    Trace i (initial i) (beginLost ++ rest) t := by
  refine .cons (.enqueue (g := observation i 0) rfl) ?_
  refine .cons (.beginAttempt rfl (writable i 0 (by decide))) ?_
  refine .cons (.lostAck (c := .beginAttempt) (zero i 1) ?_) (.cons .unavailable tail)
  exact ⟨show 1 < 5 by decide, rfl⟩

theorem lostBeginBeforeExpiry (i : Identity) :
    Trace i (initial i) (beginLost ++ [.confirmBegin, .firstBytes 1])
      (owned i .inProgress (.writing 5 1)) := by
  apply afterBeginLost
  refine .cons (.confirmBegin (writable i 3 (by decide))) ?_
  exact .cons (.firstBytes (writable i 4 (by decide)) (by decide)) .nil

theorem lostBeginAtExpiry (i : Identity) :
    Trace i (initial i) (beginLost ++ [.expire, .lostAck (.settle .inProgress), .publish])
      (owned i (.settled .notSubmitted) .cached) := by
  apply afterBeginLost
  refine .cons (.expire (src := .inProgress) (zero i 5) (Nat.le_refl 5) (.inl rfl) (.inr rfl)) ?_
  refine .cons (.lostAck (c := .settle .inProgress) (zero i 5) trivial) ?_
  exact .cons (.publish (g := observation i 6) rfl) .nil

def beginLostSource : List Event :=
  [.enqueue, .retain .beginAttempt, .lostSource .beginAttempt, .unavailable]

private theorem afterBeginLostSource (i : Identity) {rest : List Event}
    (tail : Trace i (owned i .ready (.pending .beginAttempt 5)) rest t) :
    Trace i (initial i) (beginLostSource ++ rest) t := by
  refine .cons (.enqueue (g := observation i 0) rfl) ?_
  refine .cons (.beginAttempt rfl (writable i 0 (by decide))) ?_
  refine .cons (.lostSource (c := .beginAttempt) (zero i 1) ?_) (.cons .unavailable tail)
  exact ⟨show 1 < 5 by decide, rfl⟩

theorem lostSourceBeforeExpiry (i : Identity) :
    Trace i (initial i) (beginLostSource ++ [.commit .beginAttempt, .confirmBegin, .firstBytes 1])
      (owned i .inProgress (.writing 5 1)) := by
  apply afterBeginLostSource
  refine .cons (.commit (c := .beginAttempt) (zero i 2) ⟨show 2 < 5 by decide, rfl⟩) ?_
  refine .cons (.confirmBegin (writable i 3 (by decide))) ?_
  exact .cons (.firstBytes (writable i 4 (by decide)) (by decide)) .nil

theorem lostSourceAtExpiry (i : Identity) :
    Trace i (initial i) (beginLostSource ++ [.expire, .commit (.settle .ready), .publish])
      (owned i (.settled .notSubmitted) .cached) := by
  apply afterBeginLostSource
  refine .cons (.expire (src := .ready) (zero i 5) (Nat.le_refl 5) (.inl rfl) (.inl rfl)) ?_
  refine .cons (.commit (c := .settle .ready) (zero i 5) trivial) ?_
  exact .cons (.publish (g := observation i 6) rfl) .nil

theorem zeroByteRetry (i : Identity) :
    let events : List Event :=
      [.enqueue, .retain .beginAttempt, .commit .beginAttempt, .confirmBegin, .zeroWrite,
       .retain .restore, .lostAck .restore, .confirmRestore, .retain .beginAttempt,
       .rollback .beginAttempt, .commit .beginAttempt, .confirmBegin,
       .firstBytes 2, .suffix 1, .accepted]
    Trace i (initial i) events (owned i .accepted (.stopped (.positive 3))) ∧
      attempts events = 1 := by
  refine ⟨.cons (.enqueue (g := observation i 0) rfl) ?_, rfl⟩
  refine .cons (.beginAttempt rfl (writable i 0 (by decide))) ?_
  refine .cons (.commit (c := .beginAttempt) (zero i 0) ⟨show 0 < 5 by decide, rfl⟩) ?_
  refine .cons (.confirmBegin (writable i 0 (by decide))) ?_
  refine .cons (.zeroWrite (writable i 1 (by decide)) rfl) ?_
  refine .cons (.restore (zero i 1) (show 1 < 5 by decide)) ?_
  refine .cons (.lostAck (c := .restore) (zero i 1) (show 1 < 5 by decide)) ?_
  refine .cons (.confirmRestore (zero i 2) (show 2 < 5 by decide)) ?_
  refine .cons (.beginAttempt rfl (writable i 2 (by decide))) ?_
  refine .cons (.rollback (c := .beginAttempt) (zero i 2) ⟨show 2 < 5 by decide, rfl⟩) ?_
  refine .cons (.commit (c := .beginAttempt) (zero i 3) ⟨show 3 < 5 by decide, rfl⟩) ?_
  refine .cons (.confirmBegin (writable i 3 (by decide))) ?_
  refine .cons (.firstBytes (writable i 3 (by decide)) (by decide)) ?_
  refine .cons (.suffix (writable i 4 (by decide) false) 2 (by decide)) ?_
  exact .cons (.accepted (g := observation i 4 false) rfl) .nil

theorem interruptedWrite (i : Identity) :
    let stopped := owned i .inProgress (.stopped (.positive 1))
    Trace i (initial i) [.immediateInsert, .firstBytes 1, .interrupt, .bookkeepingFailed] stopped ∧
    Trace i stopped [.reconcile .abandonedUncertain, .retire, .reconcile .abandonedUncertain]
      (owned i (.settled .abandonedUncertain) .empty) ∧
    Trace i stopped [.crash, .existing i .inProgress] ⟨.inProgress, .empty, none⟩ := by
  have locked : (observation i 4 false).locked i := ⟨⟨rfl, rfl⟩, rfl, rfl⟩
  refine ⟨.cons (.immediate (writable i 0 (by decide))) ?_, ?_, ?_⟩
  · refine .cons (.firstBytes (writable i 1 (by decide)) (by decide)) ?_
    exact .cons .interrupt (.cons .bookkeepingFailed .nil)
  · refine .cons (.reconcile locked .inProgress rfl trivial rfl (by intro h; cases h)) ?_
    exact .cons (.retire locked (.inl rfl)) (.cons (.repeatReconcile rfl) .nil)
  · exact .cons .crash (.cons (.existing rfl (by intro h; cases h)) .nil)

attribute [spec_entry] resolveDeferredAdmission Trace atMostOneAttempt settledContinuation lostImmediateAck
  lostBeginBeforeExpiry lostBeginAtExpiry lostSourceBeforeExpiry lostSourceAtExpiry
  zeroByteRetry interruptedWrite Step.cancelPendingBegin Step.releaseImmediate

#print axioms atMostOneAttempt
#print axioms settledContinuation
#print axioms lostImmediateAck
#print axioms lostBeginBeforeExpiry
#print axioms lostBeginAtExpiry
#print axioms lostSourceBeforeExpiry
#print axioms lostSourceAtExpiry
#print axioms zeroByteRetry
#print axioms interruptedWrite

end Input
